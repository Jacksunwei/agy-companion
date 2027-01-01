export type HostPlatform = "macos" | "linux" | "windows";
export type HostSurface = "desktop_sidecar" | "hub_sidecar" | "standalone_browser";
export type ActiveTab = "monitor" | "usage" | "settings";
export type UsageRange = "1d" | "7d" | "30d";
export type UsageUnit = "usd" | "tok";
export type UsageGroup = "provider" | "project" | "model";
export type StatusTone = "ok" | "warn" | "err" | "info";
export type SidecarConnectionStatus = "connected" | "session_expired" | "disconnected";

export type AccountPlanMode = "auto" | "personal" | "organization" | "custom";
export type ResolvedAccountPlan = "personal" | "organization";
export type AccountPlanChoice = "auto" | "personal" | "organization";

export type IntegrationState =
  | "active"
  | "enabled"
  | "manual_required"
  | "disabled"
  | "unsupported";

export type InstallChannel = "npx" | "uvx" | "direct" | "local";

export type UpdateLifecycleState =
  | "up_to_date"
  | "available"
  | "upgrading"
  | "upgraded"
  | "failed"
  | "disabled";

export interface UpdateStatusSnapshot {
  state: UpdateLifecycleState;
  channel: InstallChannel;
  current_version: string;
  latest_version: string | null;
  can_one_click_upgrade: boolean;
  fallback_command: string;
  checked_at_ms: number | null;
  error: string | null;
  checking?: boolean;
  check_error?: string | null;
  last_attempt_at_ms?: number | null;
  manual_cooldown_remaining_secs?: number | null;
  auto_check_enabled?: boolean;
  auto_check_disabled_by_env?: boolean;
}

export interface AccountPlanStatus {
  mode: AccountPlanMode;
  resolved: ResolvedAccountPlan | null;
}

export interface ProxyConfig {
  host: string;
  port: number;
}

export interface RedactedGeminiConfig {
  base_url: string;
  default_model: string;
  enabled_models: string[];
  timeout_secs: number;
  api_key_configured: boolean;
  api_key_hint: string | null;
}

export interface RedactedCodexConfig {
  base_url: string;
  default_model: string;
  enabled_models: string[];
  timeout_secs: number;
  authenticated: boolean;
  account_hint: string | null;
  plan_type: string | null;
  expires_at_ms: number | null;
  compaction_window?: number;
}

export interface RedactedOllamaConfig {
  base_url: string;
  default_model: string;
  enabled_models: string[];
  timeout_secs: number;
  api_key_configured: boolean;
  api_key_hint: string | null;
}

export interface RedactedOpenRouterConfig {
  base_url: string;
  api_key_configured: boolean;
  api_key_hint: string | null;
  enabled_models: string[];
  timeout_secs: number;
  zdr_only: boolean;
}

export interface RedactedOpenCodeGoConfig {
  base_url: string;
  enabled_models: string[];
  timeout_secs: number;
}

export interface RedactedOllamaLocalConfig {
  enabled: boolean;
  base_url: string;
  enabled_models: string[];
  timeout_secs: number;
  num_ctx: number | null;
}

export interface LocalOllamaModelInfo {
  id: string;
  display_name: string;
  context_window: number | null;
  size_bytes: number | null;
  parameter_size: string | null;
  quantization_level: string | null;
  family: string | null;
  supports_tools: boolean;
  supports_vision: boolean;
  supports_thinking: boolean;
  thinking_levels: string[];
  thinking_default: string | null;
  thinking_allow_disable: boolean;
}

export interface GetOllamaLocalModelsResult {
  reachable: boolean;
  models: LocalOllamaModelInfo[];
  cached: boolean;
  error: string | null;
}

export type CustomMaxTokensField = "max_tokens" | "max_completion_tokens";
export type CustomReasoningRequestFormat = "none" | "open_ai_effort" | "open_router_object";
export type CustomReasoningEchoField = "reasoning_content" | "reasoning";

export interface ChatCompletionCapabilities {
  reasoning_text_echo_field?: CustomReasoningEchoField | null;
  reasoning_request_format: CustomReasoningRequestFormat;
  max_tokens_field: CustomMaxTokensField;
  send_stream_options_include_usage: boolean;
  repair_stringified_tool_args: boolean;
}

export type CustomRoutingEffort =
  | "off"
  | "on"
  | "minimal"
  | "low"
  | "medium"
  | "high"
  | "xhigh"
  | "max";

export interface CustomModelMetadata {
  display_name?: string;
  context_window?: number;
  max_output_tokens?: number;
  supports_images?: boolean;
  effort_levels?: CustomRoutingEffort[];
  default_effort?: CustomRoutingEffort;
}

export interface CustomManualModelConfig {
  id: string;
  display_name?: string | null;
}

export interface RedactedCustomEndpointConfig {
  id: string;
  name: string;
  base_url: string;
  enabled: boolean;
  preset?: string | null;
  enabled_models: string[];
  manual_models: CustomManualModelConfig[];
  model_metadata?: Record<string, CustomModelMetadata>;
  timeout_secs: number;
  session_id_header?: string;
  capabilities?: ChatCompletionCapabilities | null;
  api_key_configured: boolean;
  api_key_hint: string | null;
}

export interface CustomEndpointPresetDto {
  id: string;
  name: string;
  default_base_url: string;
  key_portal_url?: string | null;
  key_portal_display?: string | null;
  default_capabilities: ChatCompletionCapabilities;
}

export interface DiscoveredCustomModel {
  id: string;
  display_name?: string | null;
  context_window?: number | null;
  max_output_tokens?: number | null;
  supports_images?: boolean | null;
  effort_levels?: CustomRoutingEffort[];
  default_effort?: CustomRoutingEffort | null;
}

export interface DiscoverCustomModelsResult {
  supported: boolean;
  normalized_base_url: string;
  models: DiscoveredCustomModel[];
  message?: string | null;
}

export interface TestCustomEndpointResult {
  ok: boolean;
  discovery_supported: boolean;
  normalized_base_url: string;
  latency_ms?: number | null;
  models_found: number;
  message: string;
}

export interface SaveCustomEndpointArgs {
  id: string;
  name: string;
  base_url: string;
  enabled: boolean;
  preset?: string;
  enabled_models: string[];
  manual_models: CustomManualModelConfig[];
  model_metadata?: Record<string, CustomModelMetadata>;
  timeout_secs: number;
  session_id_header?: string;
  capabilities?: ChatCompletionCapabilities;
  api_key?: ApiKeyPatch;
}

export interface DeleteCustomEndpointArgs {
  id: string;
}

export interface DiscoverCustomModelsArgs {
  id?: string;
  base_url: string;
  api_key?: ApiKeyPatch;
  timeout_secs?: number;
}

export interface TestCustomEndpointArgs {
  id?: string;
  base_url: string;
  api_key?: ApiKeyPatch;
  probe_model?: string;
  timeout_secs?: number;
}

export interface CustomEndpointDraftState {
  mode: "add" | "edit";
  editingId: string | null;
  preset: string | null;
  name: string;
  baseUrl: string;
  apiKey: string;
  clearApiKey: boolean;
  timeoutSecs: number;
  sessionIdHeader: string;
  reasoningEchoEnabled: boolean;
  reasoningEffortEnabled: boolean;
  advancedOpen: boolean;
  testing: boolean;
  feedback: InlineFeedback | null;
}

export interface CustomEndpointRuntimeState {
  discoveredModels: DiscoveredCustomModel[] | null;
  discoverySupported: boolean | null;
  discoveryMessage: string | null;
  discovering: boolean;
  testing: boolean;
  feedback: InlineFeedback | null;
  searchQuery: string;
  addModelOpen: boolean;
  manualIdDraft: string;
  manualDisplayDraft: string;
  manualError: string | null;
  removeConfirmOpen: boolean;
}

export interface RedactedConfig {
  schema_version: number;
  proxy: ProxyConfig;
  providers: {
    gemini: RedactedGeminiConfig;
    codex: RedactedCodexConfig;
    ollama: RedactedOllamaConfig;
    ollama_local?: RedactedOllamaLocalConfig;
    openrouter: RedactedOpenRouterConfig;
    opencode_go?: RedactedOpenCodeGoConfig;
    custom_endpoints?: RedactedCustomEndpointConfig[];
  };
  launcher_auto_start: boolean | null;
  check_for_updates?: boolean | null;
}

export interface ProxyHealthSummary {
  reachable: boolean;
  status: string | null;
  version: string | null;
  protocol_version: number | null;
  error: string | null;
}

export interface UsageStatsSnapshot {
  requests: number;
  prompt_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
  cache_hit_ratio: number;
}

export interface RecentCallSnapshot {
  timestamp_ms: number;
  provider: string;
  source: string;
  model: string;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
  latency_ms: number;
  cold_start: boolean;
  cache_break: boolean;
}

export interface SubagentModelStats {
  requests: number;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
}

export interface ModelSessionStats {
  provider: string;
  source: string;
  model: string;
  model_display_name?: string | null;
  requests: number;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
  total_latency_ms: number;
  subagent?: SubagentModelStats | null;
}

export interface StatsSnapshot {
  usage: UsageStatsSnapshot;
  proxy_rss_bytes: number | null;
  max_context_tokens: number | null;
  recent_calls: RecentCallSnapshot[];
  by_model: ModelSessionStats[];
}

export interface LauncherIntegrationStatus {
  state: IntegrationState;
  enabled: boolean;
  hybrid_active: boolean;
  shell: string | null;
  rc_path: string | null;
  env_script_path: string | null;
  binary_path: string | null;
  symlink_target: string | null;
  manual_snippet: string | null;
  message: string | null;
}

export interface ModelPreset {
  id: string;
  display_name: string;
  short_label: string;
}

export interface CodexUsageWindow {
  used_percent: number;
  resets_at?: number | null;
  observed_at_ms: number;
}

export interface CodexUsageLimits {
  five_hour?: CodexUsageWindow | null;
  weekly?: CodexUsageWindow | null;
}

export type AntigravityQuotaWindow = "5h" | "weekly";

export interface AntigravityQuotaBucket {
  window: AntigravityQuotaWindow;
  remaining_fraction: number;
  resets_at_ms: number | null;
  disabled: boolean;
}

export interface AntigravityQuotaGroup {
  display_name: string;
  buckets: AntigravityQuotaBucket[];
}

export type AntigravitySubscriptionState = "loading" | "ready" | "unavailable";

export interface AntigravitySubscription {
  tier_name: string;
  email: string | null;
  groups: AntigravityQuotaGroup[];
}

export interface OllamaIncludedUsdBalance {
  balance_usd: number;
  allowance_usd: number;
  period_from?: string | null;
  period_until?: string | null;
}

export interface OllamaLegacyQuotaWindow {
  remaining_percent: number;
  resets_at?: string | null;
}

export interface OllamaBalanceSnapshot {
  included?: OllamaIncludedUsdBalance | null;
  purchased_balance_usd?: number | null;
  session?: OllamaLegacyQuotaWindow | null;
  weekly?: OllamaLegacyQuotaWindow | null;
  plan_tier?: string | null;
}

export interface OpenCodeGoUsageWindow {
  status: string;
  percent: number;
  resets_at?: string | null;
}

export interface OpenCodeGoUsage {
  rolling?: OpenCodeGoUsageWindow | null;
  weekly?: OpenCodeGoUsageWindow | null;
  monthly?: OpenCodeGoUsageWindow | null;
}

export interface OpenCodeGoUsageSnapshot {
  usage?: OpenCodeGoUsage | null;
  observed_at_utc?: number | null;
  stale: boolean;
  last_failed: boolean;
}

export interface OllamaBalanceStatus {
  snapshot: OllamaBalanceSnapshot | null;
  fetched_at_ms: number | null;
  next_allowed_poll_at_ms: number;
  last_error: string | null;
  last_attempt_at_ms: number | null;
  refreshing: boolean;
}

export type CodingFilterReason =
  | "non_text_input"
  | "non_text_output"
  | "no_tools"
  | "low_context"
  | "low_max_output"
  | "dynamic_router"
  | "batch_only"
  | "web_search_surcharge"
  | "non_coding_specialty";

export interface OpenRouterModelPricing {
  prompt: number | null;
  completion: number | null;
  input_cache_read: number | null;
  input_cache_write: number | null;
  request: number | null;
  image: number | null;
}

export interface OpenRouterModelInfo {
  id: string;
  name: string;
  context_length: number | null;
  max_output_tokens: number | null;
  pricing: OpenRouterModelPricing;
  supports_reasoning: boolean;
  supports_vision: boolean;
  supports_tools: boolean;
  supports_structured_outputs: boolean;
  coding_ready: boolean;
  coding_filter_reasons: CodingFilterReason[];
  zdr_supported: boolean;
  zdr_strict: boolean;
}

export interface GetOpenRouterModelsResult {
  models: OpenRouterModelInfo[];
  total_count: number;
  coding_ready_count: number;
  zdr_fetched: boolean;
  zdr_error: string | null;
  cached: boolean;
  fetched_at_ms: number | null;
  curated_models: ModelPreset[];
}

export interface OpenRouterKeyStatusSnapshot {
  label: string | null;
  limit_usd: number | null;
  limit_remaining_usd: number | null;
  limit_reset: string | null;
  include_byok_in_limit: boolean;
  usage_usd: number;
  usage_daily_usd: number;
  usage_weekly_usd: number;
  usage_monthly_usd: number;
  byok_usage_usd: number;
  byok_usage_daily_usd: number;
  byok_usage_weekly_usd: number;
  byok_usage_monthly_usd: number;
  is_free_tier: boolean;
  rate_limit_requests: number | null;
  rate_limit_interval: string | null;
  free_model_daily_requests: number | null;
  fetched_at_ms: number;
  next_allowed_poll_at_ms: number;
  last_error: string | null;
}

export interface GetOpenRouterKeyResult {
  configured: boolean;
  key_status: OpenRouterKeyStatusSnapshot | null;
  stale: boolean;
  last_error: string | null;
}

export interface SessionUsageScope {
  conversation_id: string;
  root_conversation_id: string;
  is_subagent: boolean;
  conversation_count: number;
  since_utc?: string | null;
}

export interface SessionUsageTotals {
  requests: number;
  input: number;
  cached: number;
  cache_write?: number;
  output: number;
  reasoning: number;
  cache_hit_ratio: number;
}

/** Exact lifetime totals for one conversation and every conversation beneath it, read
 * from the local usage log. `null` on the snapshot means the log was missing or
 * unreadable — never "zero calls". */
export interface SessionUsage {
  scope?: SessionUsageScope | null;
  totals: SessionUsageTotals;
  by_model: ModelSessionStats[];
  generated_at_utc: string;
  last_persisted_at_utc?: string | null;
}

export interface DeepSeekCurrencyBalance {
  currency: string;
  total_balance: number;
  granted_balance: number;
  topped_up_balance: number;
}

export interface DeepSeekBalanceSnapshot {
  endpoint_id: string;
  is_available: boolean;
  balance_infos: DeepSeekCurrencyBalance[];
  fetched_at_ms: number;
}

export interface DeepSeekBalanceStatus {
  snapshot?: DeepSeekBalanceSnapshot | null;
  last_error?: string | null;
  fetched_at_ms?: number | null;
  last_attempt_at_ms?: number | null;
  refreshing: boolean;
}

export interface SettingsSnapshot {
  config: RedactedConfig;
  binary_version: string;
  proxy: ProxyHealthSummary;
  version_skew: boolean;
  stats: StatsSnapshot | null;
  session_usage?: SessionUsage | null;
  launcher_integration: LauncherIntegrationStatus | null;
  supported_models: ModelPreset[];
  supported_codex_models: ModelPreset[];
  supported_ollama_models: ModelPreset[];
  custom_endpoint_presets?: CustomEndpointPresetDto[];
  codex_login_pending: boolean;
  codex_usage_limits?: CodexUsageLimits | null;
  ollama_balance?: OllamaBalanceStatus | null;
  openrouter_key_status?: OpenRouterKeyStatusSnapshot | null;
  opencode_go_usage?: OpenCodeGoUsageSnapshot | null;
  deepseek_balance?: DeepSeekBalanceStatus | null;
  antigravity_subscription: AntigravitySubscription | null;
  antigravity_subscription_state?: AntigravitySubscriptionState | null;
  platform: HostPlatform;
  host_surface?: HostSurface;
  account_plan: AccountPlanStatus;
  proxy_rss_bytes: number | null;
  ls_telemetry_active: boolean;
  /** Windows: a detached helper is waiting for Antigravity to quit, then relaunches it via Companion. */
  reopen_pending: boolean;
  /** True when this mutation response force-warmed Antigravity language_server's model catalog cache. */
  ls_catalog_refreshed: boolean;
  last_catalog_refresh_at_ms: number | null;
  update?: UpdateStatusSnapshot | null;
}

export interface UsageBucket {
  label: string;
  requests: number;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
}

export interface UsageBreakdownRow {
  key: string;
  provider: string;
  source: string | null;
  model_display_name?: string | null;
  project_display_name?: string | null;
  model_count: number | null;
  requests: number;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
  avg_latency_ms: number;
}

export interface UsageProjectModelRow {
  project: string;
  provider: string;
  source: string;
  model: string;
  input_tokens: number;
  cached_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  reasoning_tokens: number;
}

export interface UsageSummary {
  range: UsageRange;
  since_utc: string;
  totals: UsageBucket;
  buckets: UsageBucket[];
  by_model: UsageBreakdownRow[];
  by_provider: UsageBreakdownRow[];
  by_project: UsageBreakdownRow[];
  by_project_models: UsageProjectModelRow[];
}

export interface CachedUsageEntry {
  summary: UsageSummary;
  fetchedAtMs: number;
  localDate: string;
  epoch?: number;
  stale?: boolean;
}

export type UsageCache = Partial<Record<UsageRange, CachedUsageEntry>>;

export type ApiKeyPatch = "clear" | { set: string };

export type TestConnectionProvider = "gemini" | "codex" | "ollama" | "ollama_local" | "openrouter";

export interface CodexSettingsPatch {
  base_url?: string;
  default_model?: string;
  enabled_models?: string[];
  compaction_window?: number | null;
}

export interface OllamaSettingsPatch {
  api_key?: ApiKeyPatch;
  enabled_models?: string[];
}

export interface OllamaLocalSettingsPatch {
  enabled?: boolean;
  base_url?: string;
  enabled_models?: string[];
  timeout_secs?: number;
  num_ctx?: number | null;
}

export interface OpenRouterSettingsPatch {
  api_key?: ApiKeyPatch;
  base_url?: string;
  enabled_models?: string[];
  timeout_secs?: number;
  zdr_only?: boolean;
}

export interface SaveSettingsArgs {
  providers?: {
    gemini?: {
      api_key?: ApiKeyPatch;
      enabled_models?: string[];
    };
    codex?: CodexSettingsPatch;
    ollama?: OllamaSettingsPatch;
    ollama_local?: OllamaLocalSettingsPatch;
    openrouter?: OpenRouterSettingsPatch;
  };
  account_plan?: AccountPlanChoice;
  check_for_updates?: boolean;
}

export interface TestConnectionPayload {
  ok: boolean;
  message: string;
}

export interface StartCodexLoginPayload {
  authorize_url: string;
  callback_listening: boolean;
  manual_fallback: boolean;
}

export interface InlineFeedback {
  tone: StatusTone;
  text: string;
}

export interface CatalogRefreshReminder {
  baselineCatalogRefreshAtMs: number | null;
  changedAtMs: number;
  lsCacheWarmed: boolean;
}

export interface CuratedModelInfo {
  id: string;
  label: string;
  displayName: string;
  defaultOn: boolean;
  desc: string;
  meta: string;
  publisher?: string;
  readonly provider?: string;
}

export interface ProviderDescriptor {
  id: "gemini";
  title: string;
  keyPortalUrl: string;
  keyPortalDisplay: string;
  models: ReadonlyArray<CuratedModelInfo>;
}

export interface AppState {
  connected: boolean;
  standalone: boolean;
  hydratedFromInitialResult: boolean;
  initialTabApplied: boolean;
  tabPinnedByUser: boolean;
  activeTab: ActiveTab;
  snapshot: SettingsSnapshot | null;
  snapshotEpoch: number;
  loadError: string | null;
  sidecarStatus?: SidecarConnectionStatus;
  sidecarFailStreak?: number;

  refreshing: boolean;
  saving: boolean;
  testing: boolean;
  clearing: boolean;
  updatingIntegration: boolean;
  reopenBusy: boolean;
  unhealthyStreak: number;

  apiKeyDraft: string;
  geminiKeyEditOpen: boolean;
  clearConfirmOpen: boolean;
  disableProxyConfirmOpen: boolean;
  advOpen: boolean;
  keyFeedback: InlineFeedback | null;
  modelFeedback: InlineFeedback | null;
  advFeedback: InlineFeedback | null;
  catalogRefreshReminder: CatalogRefreshReminder | null;

  codexBusy: boolean;
  codexTesting: boolean;
  codexAuthorizeUrl: string | null;
  codexManualFallbackOpen: boolean;
  codexManualInputDraft: string;
  codexSignOutConfirmOpen: boolean;
  codexFeedback: InlineFeedback | null;
  codexModelFeedback: InlineFeedback | null;
  codexCompactionFeedback?: InlineFeedback | null;

  ollamaApiKeyDraft: string;
  ollamaKeyEditOpen: boolean;
  ollamaClearConfirmOpen: boolean;
  ollamaSaving: boolean;
  ollamaTesting: boolean;
  ollamaClearing: boolean;
  ollamaKeyFeedback: InlineFeedback | null;
  ollamaModelFeedback: InlineFeedback | null;

  openrouterApiKeyDraft?: string;
  openrouterKeyEditOpen?: boolean;
  openrouterClearConfirmOpen?: boolean;
  openrouterSaving?: boolean;
  openrouterTesting?: boolean;
  openrouterClearing?: boolean;
  openrouterKeyFeedback?: InlineFeedback | null;
  openrouterModelFeedback?: InlineFeedback | null;
  openrouterCatalog?: OpenRouterModelInfo[] | null;
  openrouterCatalogTotalCount?: number;
  openrouterCatalogCodingReadyCount?: number;
  openrouterCatalogLoading?: boolean;
  openrouterCatalogError?: string | null;
  openrouterCatalogNote?: string | null;
  openrouterZdrFetched?: boolean;
  openrouterZdrError?: string | null;
  openrouterZdrSaving?: boolean;

  opencodeGoBusy?: boolean;
  openCodeGoConfigured?: boolean;
  openCodeGoEnabled?: boolean;
  openCodeGoUsage?: OpenCodeGoUsage | null;
  openCodeGoUsageError?: string | null;
  openCodeGoUsageLoading?: boolean;

  ollamaLocalBusy?: boolean;
  ollamaLocalTesting?: boolean;
  ollamaLocalCatalogLoading?: boolean;
  ollamaLocalCatalogFetched?: boolean;
  ollamaLocalReachable?: boolean | null;
  ollamaLocalModels?: LocalOllamaModelInfo[] | null;
  ollamaLocalCatalogError?: string | null;
  ollamaLocalFeedback?: InlineFeedback | null;
  ollamaLocalModelFeedback?: InlineFeedback | null;

  customEndpointBusy?: boolean;
  customEndpointForm?: CustomEndpointDraftState | null;
  customEndpointResults?: Record<string, CustomEndpointRuntimeState>;
  customEndpointListFeedback?: InlineFeedback | null;

  usageRange: UsageRange;
  usageUnit: UsageUnit;
  usageGroup: UsageGroup;
  usageSummary: UsageSummary | null;
  usageLoading: boolean;
  usageError: string | null;
  usageEpoch: number;

  toastMessage: string | null;
}
