export type HostPlatform = "macos" | "linux" | "windows";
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

export type AgentProviderId = "codex" | "claude" | "grok-build";
export type AgentMode = "plan" | "agent";

export interface RedactedAgentHarnessConfig {
  enabled: boolean;
  default_mode: AgentMode;
  default_model: string | null;
  default_effort: string | null;
}

export interface RedactedGrokBuildConfig extends RedactedAgentHarnessConfig {
  api_key_configured: boolean;
  api_key_hint: string | null;
}

export interface RedactedAgentProvidersConfig {
  codex: RedactedAgentHarnessConfig;
  claude: RedactedAgentHarnessConfig;
  grok_build: RedactedGrokBuildConfig;
}

export interface AgentHarnessRuntimeStatus {
  cli_found: boolean;
  cli_version: string | null;
  authenticated: boolean;
  auth_source: string | null;
  account_hint: string | null;
  plan_hint: string | null;
  runtime_ready: boolean;
  error: string | null;
}

export interface AgentProvidersStatus {
  codex: AgentHarnessRuntimeStatus;
  claude: AgentHarnessRuntimeStatus;
  grok_build: AgentHarnessRuntimeStatus;
  checked_at_ms: number;
}

export interface AgentHarnessSettingsPatch {
  enabled?: boolean;
  default_mode?: AgentMode;
  default_model?: string | null;
  default_effort?: string | null;
}

export interface GrokBuildSettingsPatch extends AgentHarnessSettingsPatch {
  api_key?: ApiKeyPatch;
}

export interface AgentProvidersSettingsPatch {
  codex?: AgentHarnessSettingsPatch;
  claude?: AgentHarnessSettingsPatch;
  grok_build?: GrokBuildSettingsPatch;
}

export interface TestAgentProviderPayload {
  ok: boolean;
  message: string;
  provider: AgentProviderId;
  status: AgentHarnessRuntimeStatus;
}

export interface SetupGrokBuildRuntimePayload {
  ok: boolean;
  message: string;
  status: AgentHarnessRuntimeStatus;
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
  };
  agent_providers?: RedactedAgentProvidersConfig;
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
  codex_login_pending: boolean;
  codex_usage_limits?: CodexUsageLimits | null;
  ollama_balance?: OllamaBalanceStatus | null;
  openrouter_key_status?: OpenRouterKeyStatusSnapshot | null;
  antigravity_subscription: AntigravitySubscription | null;
  antigravity_subscription_state?: AntigravitySubscriptionState | null;
  agent_providers_status?: AgentProvidersStatus | null;
  platform: HostPlatform;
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
}

export type UsageCache = Partial<Record<UsageRange, CachedUsageEntry>>;

export type ApiKeyPatch = "clear" | { set: string };

export type TestConnectionProvider = "gemini" | "codex" | "ollama" | "ollama_local" | "openrouter";

export interface CodexSettingsPatch {
  base_url?: string;
  default_model?: string;
  enabled_models?: string[];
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
  agent_providers?: AgentProvidersSettingsPatch;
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
  openrouterKeyStatus?: OpenRouterKeyStatusSnapshot | null;
  openrouterKeyStaleError?: string | null;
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

  agentProviderBusy?: boolean;
  agentProviderTesting?: AgentProviderId | null;
  agentProviderLoggingIn?: AgentProviderId | null;
  grokBuildRuntimeInstalling?: boolean;
  grokBuildApiKeyDraft?: string;
  grokBuildKeyEditOpen?: boolean;
  grokBuildClearConfirmOpen?: boolean;
  agentProviderFeedback?: Partial<Record<AgentProviderId, InlineFeedback | null>>;
  agentStatusOverrides?: Partial<Record<AgentProviderId, AgentHarnessRuntimeStatus>>;

  usageRange: UsageRange;
  usageUnit: UsageUnit;
  usageGroup: UsageGroup;
  usageSummary: UsageSummary | null;
  usageLoading: boolean;
  usageError: string | null;
  usageEpoch: number;

  toastMessage: string | null;
}
