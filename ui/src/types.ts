export type HostPlatform = "macos" | "linux" | "windows";
export type ActiveTab = "monitor" | "usage" | "settings";
export type UsageRange = "1d" | "7d" | "30d";
export type UsageUnit = "usd" | "tok";
export type UsageGroup = "model" | "provider" | "project";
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

export interface RedactedConfig {
  schema_version: number;
  proxy: ProxyConfig;
  providers: {
    gemini: RedactedGeminiConfig;
    codex: RedactedCodexConfig;
    ollama: RedactedOllamaConfig;
    openrouter: RedactedOpenRouterConfig;
    opencode_go?: RedactedOpenCodeGoConfig;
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
  utcDate: string;
  epoch?: number;
}

export type UsageCache = Partial<Record<UsageRange, CachedUsageEntry>>;

export type ApiKeyPatch = "clear" | { set: string };

export type TestConnectionProvider = "gemini" | "codex" | "ollama" | "openrouter";

export interface CodexSettingsPatch {
  base_url?: string;
  default_model?: string;
  enabled_models?: string[];
}

export interface OllamaSettingsPatch {
  api_key?: ApiKeyPatch;
  enabled_models?: string[];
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

export interface ToolCallResultLike {
  content?: Array<{ type?: string; text?: string }>;
  structuredContent?: unknown;
  isError?: boolean;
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

  usageRange: UsageRange;
  usageUnit: UsageUnit;
  usageGroup: UsageGroup;
  usageSummary: UsageSummary | null;
  usageLoading: boolean;
  usageError: string | null;
  usageEpoch: number;

  toastMessage: string | null;
}

export const PLACEHOLDER_API_KEY = "agy-companion-local";

export const DEFAULT_ENABLED_MODELS: ReadonlyArray<string> = [
  "gemini-4-carbon",
  "gemini-4-neon",
  "gemini-4-hydrogen",
];

export const CURATED_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "gemini-4-carbon",
    label: "4 Carbon",
    displayName: "Gemini 4 Carbon",
    defaultOn: true,
    desc: "Best for deep verification, hard debugging, security audits, and long-horizon tasks.",
    meta: "Strongest reasoning \u00b7 Deliberate \u00b7 Paid API tier",
  },
  {
    id: "gemini-4-neon",
    label: "4 Neon",
    displayName: "Gemini 4 Neon",
    defaultOn: true,
    desc: "Best for complex multi-file coding, refactoring, and analysis with faster turnaround than Carbon.",
    meta: "Frontier quality \u00b7 Balanced speed \u00b7 Paid API tier",
  },
  {
    id: "gemini-4-hydrogen",
    label: "4 Hydrogen",
    displayName: "Gemini 4 Hydrogen",
    defaultOn: true,
    desc: "Best for fast everyday coding, routine edits, and parallel agent workflows at lower cost.",
    meta: "Fast & efficient \u00b7 Free & Paid API tiers",
  },
  {
    id: "gemini-4-argon",
    label: "4 Argon",
    displayName: "Gemini 4 Argon",
    defaultOn: false,
    desc: "Best for efficient Gemini 4 coding, math, and science with lower token spend per turn than Carbon.",
    meta: "Efficient frontier \u00b7 Paid API tier",
  },
  {
    id: "gemini-3.8-flash",
    label: "3.8 Flash",
    displayName: "Gemini 3.8 Flash",
    defaultOn: false,
    desc: "Best for cost-efficient previous-gen Flash coding, multi-file edits, and steady tool execution.",
    meta: "Previous-gen Flash \u00b7 1M in / 64K out",
  },
];

export const DEFAULT_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const LIVE_PROVIDERS: ReadonlyArray<ProviderDescriptor> = [
  {
    id: "gemini",
    title: "Google AI Studio",
    keyPortalUrl: "https://aistudio.google.com/api-keys",
    keyPortalDisplay: "aistudio.google.com/api-keys",
    models: CURATED_MODEL_CATALOG,
  },
];

export const DEFAULT_ENABLED_CODEX_MODELS: ReadonlyArray<string> = [
  "gpt-6.3-astra",
  "gpt-6.2-sol",
];

export const CURATED_CODEX_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "gpt-6.3-astra",
    label: "6.3 Astra",
    displayName: "GPT-6.3 Astra",
    defaultOn: true,
    desc: "Best for complex coding, hard debugging, architecture, and deep professional work.",
    meta: "1.05M context \u00b7 Low / Medium / High / XHigh \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6.2-sol",
    label: "6.2 Sol",
    displayName: "GPT-6.2 Sol",
    defaultOn: true,
    desc: "Best as the fast, go-to model for everyday coding and large-context repositories.",
    meta: "1.05M context \u00b7 Low / Medium / High / XHigh \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6.1-terra",
    label: "6.1 Terra",
    displayName: "GPT-6.1 Terra",
    defaultOn: false,
    desc: "Best for visual understanding, screenshots, and efficient computer-use workflows.",
    meta: "1.05M context \u00b7 Low / Medium / High \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6-luna",
    label: "6 Luna",
    displayName: "GPT-6 Luna",
    defaultOn: false,
    desc: "Best for fast, lightweight edits and preserving ChatGPT subscription quota.",
    meta: "1.05M context \u00b7 Low / Medium / High \u00b7 ChatGPT subscription",
  },
];

export const DEFAULT_CODEX_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_CODEX_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const DEFAULT_CODEX_CONFIG: RedactedCodexConfig = {
  base_url: "https://chatgpt.com/backend-api/codex",
  default_model: "gpt-6.2-sol",
  enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
  timeout_secs: 900,
  authenticated: false,
  account_hint: null,
  plan_type: null,
  expires_at_ms: null,
};

export const DEFAULT_ENABLED_OLLAMA_MODELS: ReadonlyArray<string> = [
  "deepseek-v4.1-flash:1017",
  "gemma4:31b",
  "glm-5.3",
  "kimi-k3.1-pro",
];

export const CURATED_OLLAMA_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "deepseek-v4-pro:0813",
    label: "DeepSeek V4 Pro",
    displayName: "DeepSeek V4 Pro",
    defaultOn: false,
    publisher: "DeepSeek",
    desc: "Deep reasoning and multi-file engineering model.",
    meta: "1.05M context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "deepseek-v4.1-flash:1017",
    label: "DeepSeek V4.1 Flash",
    displayName: "DeepSeek V4.1 Flash",
    defaultOn: true,
    publisher: "DeepSeek",
    desc: "Fast multimodal reasoning and iterative coding model.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "gemma4:31b",
    label: "Gemma 4 31B",
    displayName: "Gemma 4 31B",
    defaultOn: true,
    publisher: "Google",
    desc: "Compact multimodal coding model with optional thinking mode.",
    meta: "262K context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "glm-5.3",
    label: "GLM-5.3",
    displayName: "GLM-5.3",
    defaultOn: true,
    publisher: "Z.ai",
    desc: "High-capability coding and structured reasoning flagship model.",
    meta: "1.05M context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "glm-5.3-flash",
    label: "GLM-5.3 Flash",
    displayName: "GLM-5.3 Flash",
    defaultOn: false,
    publisher: "Z.ai",
    desc: "Fast multimodal reasoning model for interactive editing.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "gpt-oss:120b",
    label: "GPT-OSS 120B",
    displayName: "GPT-OSS 120B",
    defaultOn: false,
    publisher: "OpenAI",
    desc: "Open-weight reasoning model for structured coding and tool use.",
    meta: "131K context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "hy4",
    label: "HY4",
    displayName: "Hunyuan 4",
    defaultOn: false,
    publisher: "Tencent",
    desc: "Multimodal coding and general reasoning flagship.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "kimi-k3.1-pro",
    label: "Kimi K3.1 Pro",
    displayName: "Kimi K3.1 Pro",
    defaultOn: true,
    publisher: "Moonshot AI",
    desc: "Flagship agentic coding and long-horizon reasoning model on Ollama Cloud.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "mimo-v2.6-pro",
    label: "MiMo V2.6 Pro",
    displayName: "MiMo V2.6 Pro",
    defaultOn: false,
    publisher: "Xiaomi",
    desc: "High-throughput multimodal reasoning and coding model.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "minimax-m3.1-flash",
    label: "MiniMax M3.1 Flash",
    displayName: "MiniMax M3.1 Flash",
    defaultOn: false,
    publisher: "MiniMax",
    desc: "Low-latency multimodal model for quick edits and tool runs.",
    meta: "1M context \u00b7 Vision \u00b7 Ollama Cloud",
  },
  {
    id: "mistral-large-4",
    label: "Mistral Large 4",
    displayName: "Mistral Large 4",
    defaultOn: false,
    publisher: "Mistral AI",
    desc: "Multimodal flagship for coding and tool-calling workflows.",
    meta: "1.05M context \u00b7 Vision \u00b7 Ollama Cloud",
  },
  {
    id: "muse-spark-open",
    label: "Muse Spark",
    displayName: "Muse Spark Open",
    defaultOn: false,
    publisher: "Meta",
    desc: "Multimodal model with extended reasoning effort levels.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
];

export const DEFAULT_OLLAMA_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_OLLAMA_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const DEFAULT_OLLAMA_CONFIG: RedactedOllamaConfig = {
  base_url: "https://ollama.com",
  default_model: "kimi-k3.1-pro",
  enabled_models: [...DEFAULT_ENABLED_OLLAMA_MODELS],
  timeout_secs: 900,
  api_key_configured: false,
  api_key_hint: null,
};

export const DEFAULT_ENABLED_OPENROUTER_MODELS: ReadonlyArray<string> = [
  "anthropic/claude-opus-5.5",
  "anthropic/claude-sonnet-5.5",
  "openai/gpt-6.3-astra",
  "google/gemini-4-neon",
  "moonshotai/kimi-k3.1-pro",
  "deepseek/deepseek-v4.1-flash",
];

export const CURATED_OPENROUTER_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "anthropic/claude-opus-5.5",
    label: "Claude Opus 5.5",
    displayName: "Claude Opus 5.5",
    defaultOn: true,
    publisher: "Anthropic",
    desc: "Flagship Anthropic reasoning and multi-file engineering model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "anthropic/claude-sonnet-5.5",
    label: "Claude Sonnet 5.5",
    displayName: "Claude Sonnet 5.5",
    defaultOn: true,
    publisher: "Anthropic",
    desc: "Balanced frontier coding and refactoring model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "openai/gpt-6.3-astra",
    label: "GPT-6.3 Astra",
    displayName: "GPT-6.3 Astra",
    defaultOn: true,
    publisher: "OpenAI",
    desc: "Deep reasoning and architecture model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "google/gemini-4-neon",
    label: "Gemini 4 Neon",
    displayName: "Gemini 4 Neon",
    defaultOn: true,
    publisher: "Google",
    desc: "Frontier multimodal coding and analysis model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "moonshotai/kimi-k3.1-pro",
    label: "Kimi K3.1 Pro",
    displayName: "Kimi K3.1 Pro",
    defaultOn: true,
    publisher: "Moonshot AI",
    desc: "Agentic coding and long-horizon reasoning model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "deepseek/deepseek-v4.1-flash",
    label: "DeepSeek V4.1 Flash",
    displayName: "DeepSeek V4.1 Flash",
    defaultOn: true,
    publisher: "DeepSeek",
    desc: "Fast, ultra-budget multimodal reasoning model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "z-ai/glm-5.4",
    label: "GLM-5.4",
    displayName: "GLM-5.4",
    defaultOn: false,
    publisher: "Z.ai",
    desc: "High-capability multimodal coding model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "qwen/qwen4-max",
    label: "Qwen4 Max",
    displayName: "Qwen4 Max",
    defaultOn: false,
    publisher: "Qwen",
    desc: "Flagship Qwen multimodal reasoning model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
];

export const DEFAULT_OPENROUTER_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_OPENROUTER_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: `${m.displayName} (OpenRouter)`,
    short_label: m.label,
  }));

export const DEFAULT_OPENROUTER_CONFIG: RedactedOpenRouterConfig = {
  base_url: "https://openrouter.ai/api/v1",
  api_key_configured: false,
  api_key_hint: null,
  enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
  timeout_secs: 900,
  zdr_only: false,
};

export const DEFAULT_ENABLED_OPENCODE_GO_MODELS: ReadonlyArray<string> = [
  "deepseek-v4.1-flash",
  "kimi-k3.1-pro",
];

export const DEFAULT_OPENCODE_GO_CONFIG: RedactedOpenCodeGoConfig = {
  base_url: "https://opencode.ai/inference/go",
  enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
  timeout_secs: 900,
};

export const DEFAULT_CONFIG: RedactedConfig = {
  schema_version: 1,
  proxy: {
    host: "127.0.0.1",
    port: 24141,
  },
  providers: {
    gemini: {
      base_url: "https://generativelanguage.googleapis.com",
      default_model: "gemini-4-hydrogen",
      enabled_models: [...DEFAULT_ENABLED_MODELS],
      timeout_secs: 900,
      api_key_configured: false,
      api_key_hint: null,
    },
    codex: {
      ...DEFAULT_CODEX_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
    },
    ollama: {
      ...DEFAULT_OLLAMA_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OLLAMA_MODELS],
    },
    openrouter: {
      ...DEFAULT_OPENROUTER_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
    },
    opencode_go: {
      ...DEFAULT_OPENCODE_GO_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
    },
  },
  launcher_auto_start: null,
  check_for_updates: null,
};

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function asString(v: unknown): string | null {
  return typeof v === "string" ? v : null;
}

function asNumber(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function asBoolean(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

function asNullableString(v: unknown): string | null | undefined {
  if (v === null) return null;
  return typeof v === "string" ? v : undefined;
}

function asOptionalNullableString(v: unknown): string | null {
  return typeof v === "string" ? v : null;
}

function asNullableNumber(v: unknown): number | null | undefined {
  if (v === null) return null;
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function asOptionalNullableNumber(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function asOptionalNullableBoolean(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

export function normalizeHostPlatform(raw: unknown): HostPlatform {
  if (raw === "macos" || raw === "linux" || raw === "windows") {
    return raw;
  }
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  if (/Windows/i.test(ua)) return "windows";
  if (/Mac|Darwin/i.test(ua)) return "macos";
  return "linux";
}

function asIntegrationState(raw: unknown): IntegrationState | null {
  if (
    raw === "active" ||
    raw === "enabled" ||
    raw === "manual_required" ||
    raw === "disabled" ||
    raw === "unsupported"
  ) {
    return raw;
  }
  return null;
}

function parseAccountPlanStatus(raw: unknown): AccountPlanStatus {
  if (!isRecord(raw)) {
    return { mode: "auto", resolved: null };
  }
  const modeRaw = raw.mode;
  const mode: AccountPlanMode =
    modeRaw === "auto" ||
    modeRaw === "personal" ||
    modeRaw === "organization" ||
    modeRaw === "custom"
      ? modeRaw
      : "auto";
  const resRaw = raw.resolved;
  const resolved: ResolvedAccountPlan | null =
    resRaw === "personal" || resRaw === "organization" ? resRaw : null;
  return { mode, resolved };
}

function parseEnabledModelsArray(
  raw: unknown,
  fallback: ReadonlyArray<string>,
): string[] | null {
  if (raw === undefined) {
    return [...fallback];
  }
  if (!Array.isArray(raw)) {
    return null;
  }
  return raw
    .filter((item): item is string => typeof item === "string")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

function parseRedactedCodexConfig(raw: unknown): RedactedCodexConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_CODEX_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const defaultModel = asString(raw.default_model);
  const timeoutSecs = asNumber(raw.timeout_secs);
  const authenticated = asBoolean(raw.authenticated);
  const accountHint = asNullableString(raw.account_hint);
  const planType = asNullableString(raw.plan_type);
  const expiresAtMs = asNullableNumber(raw.expires_at_ms);

  if (
    baseUrl === null ||
    defaultModel === null ||
    timeoutSecs === null ||
    authenticated === null ||
    accountHint === undefined ||
    planType === undefined ||
    expiresAtMs === undefined
  ) {
    return null;
  }

  const enabledModels = parseEnabledModelsArray(raw.enabled_models, DEFAULT_ENABLED_CODEX_MODELS);
  if (enabledModels === null) return null;

  return {
    base_url: baseUrl,
    default_model: defaultModel,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
    authenticated,
    account_hint: accountHint,
    plan_type: planType,
    expires_at_ms: expiresAtMs,
  };
}

function parseRedactedOllamaConfig(raw: unknown): RedactedOllamaConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_OLLAMA_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OLLAMA_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const defaultModel = asString(raw.default_model);
  const timeoutSecs = asNumber(raw.timeout_secs);
  const apiKeyConfigured = asBoolean(raw.api_key_configured);
  const apiKeyHint = asNullableString(raw.api_key_hint);

  if (
    baseUrl === null ||
    defaultModel === null ||
    timeoutSecs === null ||
    apiKeyConfigured === null ||
    apiKeyHint === undefined
  ) {
    return null;
  }

  const enabledModels = parseEnabledModelsArray(raw.enabled_models, DEFAULT_ENABLED_OLLAMA_MODELS);
  if (enabledModels === null) return null;

  return {
    base_url: baseUrl,
    default_model: defaultModel,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
    api_key_configured: apiKeyConfigured,
    api_key_hint: apiKeyHint,
  };
}

export function parseRedactedOpenRouterConfig(raw: unknown): RedactedOpenRouterConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_OPENROUTER_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const timeoutSecs = asNumber(raw.timeout_secs);
  const apiKeyConfigured = asBoolean(raw.api_key_configured);
  const apiKeyHint =
    raw.api_key_hint === undefined ? null : asNullableString(raw.api_key_hint);
  const zdrOnly =
    raw.zdr_only === undefined ? false : asBoolean(raw.zdr_only);

  if (
    baseUrl === null ||
    timeoutSecs === null ||
    apiKeyConfigured === null ||
    apiKeyHint === undefined ||
    zdrOnly === null
  ) {
    return null;
  }

  const enabledModels = parseEnabledModelsArray(
    raw.enabled_models,
    DEFAULT_ENABLED_OPENROUTER_MODELS,
  );
  if (enabledModels === null) return null;

  return {
    base_url: baseUrl,
    api_key_configured: apiKeyConfigured,
    api_key_hint: apiKeyHint,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
    zdr_only: zdrOnly,
  };
}

function parseRedactedOpenCodeGoConfig(raw: unknown): RedactedOpenCodeGoConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_OPENCODE_GO_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const timeoutSecs = asNumber(raw.timeout_secs);
  if (baseUrl === null || timeoutSecs === null) {
    return null;
  }

  const enabledModels = parseEnabledModelsArray(
    raw.enabled_models,
    DEFAULT_ENABLED_OPENCODE_GO_MODELS,
  );
  if (enabledModels === null) return null;

  return {
    base_url: baseUrl,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
  };
}

function parseRedactedConfig(raw: unknown): RedactedConfig | null {
  if (!isRecord(raw) || !isRecord(raw.proxy) || !isRecord(raw.providers)) {
    return null;
  }
  const geminiRaw = raw.providers.gemini;
  if (!isRecord(geminiRaw)) return null;

  const codex = parseRedactedCodexConfig(raw.providers.codex);
  if (codex === null) return null;

  const ollama = parseRedactedOllamaConfig(raw.providers.ollama);
  if (ollama === null) return null;

  const openrouter = parseRedactedOpenRouterConfig(raw.providers.openrouter);
  if (openrouter === null) return null;

  const opencodeGo = parseRedactedOpenCodeGoConfig(raw.providers.opencode_go);
  if (opencodeGo === null) return null;

  const schemaVersion = asNumber(raw.schema_version) ?? 1;
  const host = asString(raw.proxy.host);
  const port = asNumber(raw.proxy.port);
  const baseUrl = asString(geminiRaw.base_url);
  const defaultModel = asString(geminiRaw.default_model);
  const timeoutSecs = asNumber(geminiRaw.timeout_secs);
  const apiKeyConfigured = asBoolean(geminiRaw.api_key_configured);
  const apiKeyHint = asNullableString(geminiRaw.api_key_hint);

  if (
    host === null ||
    port === null ||
    baseUrl === null ||
    defaultModel === null ||
    timeoutSecs === null ||
    apiKeyConfigured === null ||
    apiKeyHint === undefined
  ) {
    return null;
  }

  const enabledModels = parseEnabledModelsArray(geminiRaw.enabled_models, DEFAULT_ENABLED_MODELS) ??
    [...DEFAULT_ENABLED_MODELS];

  return {
    schema_version: schemaVersion,
    proxy: { host, port },
    providers: {
      gemini: {
        base_url: baseUrl,
        default_model: defaultModel,
        enabled_models: enabledModels,
        timeout_secs: timeoutSecs,
        api_key_configured: apiKeyConfigured,
        api_key_hint: apiKeyHint,
      },
      codex,
      ollama,
      openrouter,
      opencode_go: opencodeGo,
    },
    launcher_auto_start: asOptionalNullableBoolean(raw.launcher_auto_start),
    check_for_updates: asOptionalNullableBoolean(raw.check_for_updates),
  };
}

function parseProxyHealth(raw: unknown): ProxyHealthSummary | null {
  if (!isRecord(raw)) return null;
  const reachable = asBoolean(raw.reachable);
  const status = asNullableString(raw.status);
  const version = asNullableString(raw.version);
  const protocolVersion = asNullableNumber(raw.protocol_version);
  const error = asNullableString(raw.error);

  if (
    reachable === null ||
    status === undefined ||
    version === undefined ||
    protocolVersion === undefined ||
    error === undefined
  ) {
    return null;
  }

  return {
    reachable,
    status,
    version,
    protocol_version: protocolVersion,
    error,
  };
}

function parseRecentCalls(raw: unknown): RecentCallSnapshot[] {
  if (!Array.isArray(raw)) return [];
  const calls: RecentCallSnapshot[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const timestampMs = asNumber(item.timestamp_ms);
    const provider = asString(item.provider);
    const source = asString(item.source);
    const model = asString(item.model);
    const inputTokens = asNumber(item.input_tokens);
    const cachedTokens = asNumber(item.cached_tokens);
    const outputTokens = asNumber(item.output_tokens);
    const reasoningTokens = asNumber(item.reasoning_tokens) ?? 0;
    const latencyMs = asNumber(item.latency_ms) ?? 0;
    const coldStart = asBoolean(item.cold_start) ?? false;
    const cacheBreak = asBoolean(item.cache_break) ?? false;

    if (
      timestampMs === null ||
      provider === null ||
      source === null ||
      model === null ||
      inputTokens === null ||
      cachedTokens === null ||
      outputTokens === null
    ) {
      continue;
    }
    calls.push({
      timestamp_ms: timestampMs,
      provider,
      source,
      model,
      input_tokens: inputTokens,
      cached_tokens: cachedTokens,
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      latency_ms: latencyMs,
      cold_start: coldStart,
      cache_break: cacheBreak,
    });
  }
  return calls;
}

function parseSubagentModelStats(raw: unknown): SubagentModelStats | null {
  if (!isRecord(raw)) return null;
  const requests = asNumber(raw.requests);
  const inputTokens = asNumber(raw.input_tokens);
  const cachedTokens = asNumber(raw.cached_tokens);
  const outputTokens = asNumber(raw.output_tokens);
  const reasoningTokens = asNumber(raw.reasoning_tokens) ?? 0;

  if (
    requests === null ||
    requests <= 0 ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    requests,
    input_tokens: Math.max(0, inputTokens),
    cached_tokens: Math.max(0, cachedTokens),
    output_tokens: Math.max(0, outputTokens),
    reasoning_tokens: Math.max(0, reasoningTokens),
  };
}

function parseByModel(raw: unknown): ModelSessionStats[] {
  if (!Array.isArray(raw)) return [];
  const rows: ModelSessionStats[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const provider = asString(item.provider);
    const source = asString(item.source);
    const model = asString(item.model);
    const requests = asNumber(item.requests);
    const inputTokens = asNumber(item.input_tokens);
    const cachedTokens = asNumber(item.cached_tokens);
    const outputTokens = asNumber(item.output_tokens);
    const reasoningTokens = asNumber(item.reasoning_tokens) ?? 0;
    const totalLatencyMs = asNumber(item.total_latency_ms) ?? 0;

    if (
      provider === null ||
      source === null ||
      model === null ||
      requests === null ||
      inputTokens === null ||
      cachedTokens === null ||
      outputTokens === null
    ) {
      continue;
    }
    rows.push({
      provider,
      source,
      model,
      model_display_name: asOptionalNullableString(item.model_display_name),
      requests,
      input_tokens: inputTokens,
      cached_tokens: cachedTokens,
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      total_latency_ms: totalLatencyMs,
      subagent: parseSubagentModelStats(item.subagent),
    });
  }
  return rows;
}

function parseStatsSnapshot(raw: unknown): StatsSnapshot | null {
  if (!isRecord(raw) || !isRecord(raw.usage)) return null;
  const u = raw.usage;
  const requests = asNumber(u.requests);
  const promptTokens = asNumber(u.prompt_tokens);
  const cachedTokens = asNumber(u.cached_tokens);
  const outputTokens = asNumber(u.output_tokens);
  const reasoningTokens = asNumber(u.reasoning_tokens);
  const cacheHitRatio = asNumber(u.cache_hit_ratio);

  if (
    requests === null ||
    promptTokens === null ||
    cachedTokens === null ||
    outputTokens === null ||
    reasoningTokens === null ||
    cacheHitRatio === null
  ) {
    return null;
  }

  const rawMaxCtx = asOptionalNullableNumber(raw.max_context_tokens);
  const maxContextTokens = rawMaxCtx !== null && rawMaxCtx > 0 ? rawMaxCtx : null;

  return {
    usage: {
      requests,
      prompt_tokens: promptTokens,
      cached_tokens: cachedTokens,
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      cache_hit_ratio: cacheHitRatio,
    },
    proxy_rss_bytes: asOptionalNullableNumber(raw.proxy_rss_bytes),
    max_context_tokens: maxContextTokens,
    recent_calls: parseRecentCalls(raw.recent_calls),
    by_model: parseByModel(raw.by_model),
  };
}


function parseSessionUsage(raw: unknown): SessionUsage | null {
  if (!isRecord(raw) || !isRecord(raw.totals) || !Array.isArray(raw.by_model)) return null;
  const t = raw.totals;
  const requests = asNumber(t.requests);
  const input = asNumber(t.input);
  const cached = asNumber(t.cached);
  const output = asNumber(t.output);
  const reasoning = asNumber(t.reasoning);
  const cacheHitRatio = asNumber(t.cache_hit_ratio);
  if (
    requests === null ||
    input === null ||
    cached === null ||
    output === null ||
    reasoning === null ||
    cacheHitRatio === null
  ) {
    return null;
  }

  let scope: SessionUsageScope | null = null;
  if (isRecord(raw.scope)) {
    const conversationId = asString(raw.scope.conversation_id);
    if (conversationId !== null) {
      scope = {
        conversation_id: conversationId,
        root_conversation_id: asString(raw.scope.root_conversation_id) ?? conversationId,
        is_subagent: asBoolean(raw.scope.is_subagent) ?? false,
        conversation_count: asNumber(raw.scope.conversation_count) ?? 0,
        since_utc: asOptionalNullableString(raw.scope.since_utc),
      };
    }
  }

  return {
    scope,
    totals: { requests, input, cached, output, reasoning, cache_hit_ratio: cacheHitRatio },
    by_model: parseByModel(raw.by_model),
    generated_at_utc: asString(raw.generated_at_utc) ?? "",
    last_persisted_at_utc: asOptionalNullableString(raw.last_persisted_at_utc),
  };
}

function parseLauncherIntegration(raw: unknown): LauncherIntegrationStatus | null {
  if (!isRecord(raw)) return null;
  const integrationState = asIntegrationState(raw.state);
  const enabled = asBoolean(raw.enabled);
  const hybridActive = asBoolean(raw.hybrid_active);
  if (integrationState === null || enabled === null || hybridActive === null) {
    return null;
  }

  return {
    state: integrationState,
    enabled,
    hybrid_active: hybridActive,
    shell: asOptionalNullableString(raw.shell),
    rc_path: asOptionalNullableString(raw.rc_path),
    env_script_path: asOptionalNullableString(raw.env_script_path),
    binary_path: asOptionalNullableString(raw.binary_path),
    symlink_target: asOptionalNullableString(raw.symlink_target),
    manual_snippet: asOptionalNullableString(raw.manual_snippet),
    message: asOptionalNullableString(raw.message),
  };
}

function parseModelPresetsWithFallback(
  raw: unknown,
  fallback: ReadonlyArray<ModelPreset>,
): ModelPreset[] {
  if (!Array.isArray(raw)) {
    return [...fallback];
  }
  const presets: ModelPreset[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const id = asString(item.id)?.trim() ?? "";
    const displayName = asString(item.display_name)?.trim() ?? "";
    const shortLabel = asString(item.short_label)?.trim() ?? "";
    if (id && displayName && shortLabel) {
      presets.push({ id, display_name: displayName, short_label: shortLabel });
    }
  }
  return presets.length > 0 ? presets : [...fallback];
}

function parseCodexUsageWindow(raw: unknown): CodexUsageWindow | null {
  if (!isRecord(raw)) return null;
  const usedPercent = asNumber(raw.used_percent);
  const observedAtMs = asNumber(raw.observed_at_ms);
  if (
    usedPercent === null || usedPercent < 0 || usedPercent > 100 ||
    observedAtMs === null || !Number.isSafeInteger(observedAtMs) || observedAtMs <= 0
  ) {
    return null;
  }
  const resetsAt = asNumber(raw.resets_at);
  return {
    used_percent: usedPercent,
    observed_at_ms: observedAtMs,
    resets_at: resetsAt !== null && Number.isSafeInteger(resetsAt) && resetsAt > 0 &&
      Number.isFinite(new Date(resetsAt * 1000).getTime()) ? resetsAt : null,
  };
}

function parseCodexUsageLimits(raw: unknown): CodexUsageLimits | null {
  if (!isRecord(raw)) return null;
  const fiveHour = parseCodexUsageWindow(raw.five_hour);
  const weekly = parseCodexUsageWindow(raw.weekly);
  return fiveHour || weekly ? { five_hour: fiveHour, weekly } : null;
}

function parseOllamaLegacyWindow(raw: unknown): OllamaLegacyQuotaWindow | null {
  if (!isRecord(raw)) return null;
  const pct = asNumber(raw.remaining_percent);
  if (pct === null) return null;
  const resetsAt = asString(raw.resets_at)?.trim() || null;
  return {
    remaining_percent: Math.max(0, Math.min(100, pct)),
    resets_at: resetsAt,
  };
}

function parseOllamaIncludedUsd(raw: unknown): OllamaIncludedUsdBalance | null | undefined {
  if (raw === undefined || raw === null) return null;
  if (!isRecord(raw)) return undefined;
  const balanceUsd = asNumber(raw.balance_usd);
  const allowanceUsd = asNumber(raw.allowance_usd);
  if (balanceUsd === null || balanceUsd < 0 || allowanceUsd === null || allowanceUsd < 0) {
    return undefined;
  }
  const periodFrom = asString(raw.period_from)?.trim() || null;
  const periodUntil = asString(raw.period_until)?.trim() || null;
  return {
    balance_usd: balanceUsd,
    allowance_usd: allowanceUsd,
    period_from: periodFrom,
    period_until: periodUntil,
  };
}

export function parseOllamaBalanceSnapshot(raw: unknown): OllamaBalanceSnapshot | null {
  if (!isRecord(raw)) return null;
  const included = parseOllamaIncludedUsd(raw.included);
  if (included === undefined) return null;

  let purchasedBalanceUsd: number | null = null;
  if (raw.purchased_balance_usd !== undefined && raw.purchased_balance_usd !== null) {
    const val = asNumber(raw.purchased_balance_usd);
    if (val === null || val < 0) return null;
    purchasedBalanceUsd = val;
  }

  const session = parseOllamaLegacyWindow(raw.session);
  const weekly = parseOllamaLegacyWindow(raw.weekly);
  const planTier = asString(raw.plan_tier)?.trim() || null;

  if (
    included === null &&
    purchasedBalanceUsd === null &&
    session === null &&
    weekly === null
  ) {
    return null;
  }

  return {
    included,
    purchased_balance_usd: purchasedBalanceUsd,
    session,
    weekly,
    plan_tier: planTier,
  };
}

export function parseOllamaBalanceStatus(raw: unknown): OllamaBalanceStatus | null {
  if (!isRecord(raw)) return null;

  let snapshot: OllamaBalanceSnapshot | null = null;
  if (raw.snapshot !== undefined && raw.snapshot !== null) {
    snapshot = parseOllamaBalanceSnapshot(raw.snapshot);
    if (snapshot === null) {
      return null;
    }
  }

  const fetchedAtMs = asOptionalNullableNumber(raw.fetched_at_ms);
  const nextAllowedRaw = asNumber(raw.next_allowed_poll_at_ms);
  const nextAllowedPollAtMs =
    nextAllowedRaw !== null && nextAllowedRaw >= 0 ? nextAllowedRaw : 0;
  const lastError = asString(raw.last_error)?.trim() || null;
  const lastAttemptAtMs = asOptionalNullableNumber(raw.last_attempt_at_ms);
  const refreshing = raw.refreshing === true;

  if (
    snapshot === null &&
    !refreshing &&
    lastError === null &&
    nextAllowedPollAtMs === 0
  ) {
    return null;
  }

  return {
    snapshot,
    fetched_at_ms: fetchedAtMs,
    next_allowed_poll_at_ms: nextAllowedPollAtMs,
    last_error: lastError,
    last_attempt_at_ms: lastAttemptAtMs,
    refreshing,
  };
}

const VALID_CODING_FILTER_REASONS: ReadonlySet<string> = new Set<CodingFilterReason>([
  "non_text_input",
  "non_text_output",
  "no_tools",
  "low_context",
  "low_max_output",
  "dynamic_router",
  "batch_only",
  "web_search_surcharge",
  "non_coding_specialty",
]);

function asOptionalNonNegativeNumber(v: unknown): number | null {
  const n = asNumber(v);
  return n !== null && n >= 0 ? n : null;
}

function parseOpenRouterModelPricing(raw: unknown): OpenRouterModelPricing {
  if (!isRecord(raw)) {
    return {
      prompt: null,
      completion: null,
      input_cache_read: null,
      input_cache_write: null,
      request: null,
      image: null,
    };
  }
  return {
    prompt: asOptionalNonNegativeNumber(raw.prompt),
    completion: asOptionalNonNegativeNumber(raw.completion),
    input_cache_read: asOptionalNonNegativeNumber(raw.input_cache_read),
    input_cache_write: asOptionalNonNegativeNumber(raw.input_cache_write),
    request: asOptionalNonNegativeNumber(raw.request),
    image: asOptionalNonNegativeNumber(raw.image),
  };
}

function parseOpenRouterModelInfo(raw: unknown): OpenRouterModelInfo | null {
  if (!isRecord(raw)) return null;
  const id = asString(raw.id)?.trim() ?? "";
  const name = asString(raw.name)?.trim() ?? "";
  if (!id || !name) return null;

  const rawCtx = asNumber(raw.context_length);
  const contextLength = rawCtx !== null && rawCtx > 0 ? Math.trunc(rawCtx) : null;
  const rawMaxOut = asNumber(raw.max_output_tokens);
  const maxOutputTokens = rawMaxOut !== null && rawMaxOut > 0 ? Math.trunc(rawMaxOut) : null;

  const reasons: CodingFilterReason[] = [];
  if (Array.isArray(raw.coding_filter_reasons)) {
    for (const item of raw.coding_filter_reasons) {
      if (typeof item === "string" && VALID_CODING_FILTER_REASONS.has(item)) {
        reasons.push(item as CodingFilterReason);
      }
    }
  }

  return {
    id,
    name,
    context_length: contextLength,
    max_output_tokens: maxOutputTokens,
    pricing: parseOpenRouterModelPricing(raw.pricing),
    supports_reasoning: asBoolean(raw.supports_reasoning) ?? false,
    supports_vision: asBoolean(raw.supports_vision) ?? false,
    supports_tools: asBoolean(raw.supports_tools) ?? false,
    supports_structured_outputs: asBoolean(raw.supports_structured_outputs) ?? false,
    coding_ready: asBoolean(raw.coding_ready) ?? true,
    coding_filter_reasons: reasons,
    zdr_supported: asBoolean(raw.zdr_supported) ?? false,
    zdr_strict: asBoolean(raw.zdr_strict) ?? false,
  };
}

export function parseGetOpenRouterModelsResult(raw: unknown): GetOpenRouterModelsResult | null {
  if (!isRecord(raw) || !Array.isArray(raw.models)) return null;
  const totalCount = asNumber(raw.total_count);
  const cached = asBoolean(raw.cached);
  if (totalCount === null || totalCount < 0 || cached === null) return null;

  const models: OpenRouterModelInfo[] = [];
  for (const item of raw.models) {
    const parsed = parseOpenRouterModelInfo(item);
    if (parsed) models.push(parsed);
  }

  const rawCodingCount = asNumber(raw.coding_ready_count);
  const codingReadyCount =
    rawCodingCount !== null && rawCodingCount >= 0
      ? Math.trunc(rawCodingCount)
      : models.filter((m) => m.coding_ready).length;
  const zdrFetched = asBoolean(raw.zdr_fetched) ?? false;
  const zdrError = asString(raw.zdr_error)?.trim() || null;
  const fetchedAtMs = asOptionalNullableNumber(raw.fetched_at_ms);
  const curatedModels = parseModelPresetsWithFallback(
    raw.curated_models,
    DEFAULT_OPENROUTER_MODEL_PRESETS,
  );

  return {
    models,
    total_count: Math.trunc(totalCount),
    coding_ready_count: codingReadyCount,
    zdr_fetched: zdrFetched,
    zdr_error: zdrError,
    cached,
    fetched_at_ms: fetchedAtMs,
    curated_models: curatedModels,
  };
}

export function parseOpenRouterKeyStatusSnapshot(
  raw: unknown,
): OpenRouterKeyStatusSnapshot | null {
  if (!isRecord(raw)) return null;
  const includeByokInLimit = asBoolean(raw.include_byok_in_limit);
  const usageUsd = asNumber(raw.usage_usd);
  const usageDailyUsd = asNumber(raw.usage_daily_usd);
  const usageWeeklyUsd = asNumber(raw.usage_weekly_usd);
  const usageMonthlyUsd = asNumber(raw.usage_monthly_usd);
  const byokUsageUsd = asNumber(raw.byok_usage_usd);
  const byokUsageDailyUsd = asNumber(raw.byok_usage_daily_usd);
  const byokUsageWeeklyUsd = asNumber(raw.byok_usage_weekly_usd);
  const byokUsageMonthlyUsd = asNumber(raw.byok_usage_monthly_usd);
  const isFreeTier = asBoolean(raw.is_free_tier);
  const fetchedAtMs = asNumber(raw.fetched_at_ms);
  const nextAllowedPollAtMs = asNumber(raw.next_allowed_poll_at_ms);

  if (
    includeByokInLimit === null ||
    usageUsd === null ||
    usageDailyUsd === null ||
    usageWeeklyUsd === null ||
    usageMonthlyUsd === null ||
    byokUsageUsd === null ||
    byokUsageDailyUsd === null ||
    byokUsageWeeklyUsd === null ||
    byokUsageMonthlyUsd === null ||
    isFreeTier === null ||
    fetchedAtMs === null ||
    nextAllowedPollAtMs === null
  ) {
    return null;
  }

  return {
    label: asString(raw.label)?.trim() || null,
    limit_usd: asOptionalNullableNumber(raw.limit_usd),
    limit_remaining_usd: asOptionalNullableNumber(raw.limit_remaining_usd),
    limit_reset: asString(raw.limit_reset)?.trim() || null,
    include_byok_in_limit: includeByokInLimit,
    usage_usd: Math.max(0, usageUsd),
    usage_daily_usd: Math.max(0, usageDailyUsd),
    usage_weekly_usd: Math.max(0, usageWeeklyUsd),
    usage_monthly_usd: Math.max(0, usageMonthlyUsd),
    byok_usage_usd: Math.max(0, byokUsageUsd),
    byok_usage_daily_usd: Math.max(0, byokUsageDailyUsd),
    byok_usage_weekly_usd: Math.max(0, byokUsageWeeklyUsd),
    byok_usage_monthly_usd: Math.max(0, byokUsageMonthlyUsd),
    is_free_tier: isFreeTier,
    rate_limit_requests: asOptionalNullableNumber(raw.rate_limit_requests),
    rate_limit_interval: asString(raw.rate_limit_interval)?.trim() || null,
    free_model_daily_requests: asOptionalNullableNumber(raw.free_model_daily_requests),
    fetched_at_ms: Math.max(0, Math.trunc(fetchedAtMs)),
    next_allowed_poll_at_ms: Math.max(0, Math.trunc(nextAllowedPollAtMs)),
    last_error: asString(raw.last_error)?.trim() || null,
  };
}

export function parseGetOpenRouterKeyResult(raw: unknown): GetOpenRouterKeyResult | null {
  if (!isRecord(raw)) return null;
  const configured = asBoolean(raw.configured);
  const stale = asBoolean(raw.stale);
  if (configured === null || stale === null) return null;

  let keyStatus: OpenRouterKeyStatusSnapshot | null = null;
  if (raw.key_status !== undefined && raw.key_status !== null) {
    keyStatus = parseOpenRouterKeyStatusSnapshot(raw.key_status);
    if (keyStatus === null) return null;
  }

  return {
    configured,
    key_status: keyStatus,
    stale,
    last_error: asString(raw.last_error)?.trim() || null,
  };
}

const ANTIGRAVITY_WINDOW_ORDER: readonly AntigravityQuotaWindow[] = ["5h", "weekly"];

function parseAntigravityQuotaBucket(raw: unknown): AntigravityQuotaBucket | null {
  if (!isRecord(raw)) return null;
  const window = ANTIGRAVITY_WINDOW_ORDER.find((w) => w === raw.window);
  const fraction = asNumber(raw.remaining_fraction);
  if (!window || fraction === null || fraction < 0 || fraction > 1) return null;
  const resetsAtMs = asNumber(raw.resets_at_ms);
  return {
    window,
    remaining_fraction: fraction,
    resets_at_ms: resetsAtMs !== null && Number.isSafeInteger(resetsAtMs) && resetsAtMs > 0 &&
      Number.isFinite(new Date(resetsAtMs).getTime()) ? resetsAtMs : null,
    disabled: raw.disabled === true,
  };
}

function parseAntigravitySubscription(raw: unknown): AntigravitySubscription | null {
  if (!isRecord(raw)) return null;
  const tierName = asString(raw.tier_name)?.trim();
  if (!tierName) return null;
  const email = asString(raw.email)?.trim() || null;
  const groups: AntigravityQuotaGroup[] = [];
  for (const rawGroup of Array.isArray(raw.groups) ? raw.groups : []) {
    if (!isRecord(rawGroup)) continue;
    const displayName = asString(rawGroup.display_name);
    const buckets = (Array.isArray(rawGroup.buckets) ? rawGroup.buckets : [])
      .map(parseAntigravityQuotaBucket)
      .filter((b): b is AntigravityQuotaBucket => b !== null)
      .sort((a, b) =>
        ANTIGRAVITY_WINDOW_ORDER.indexOf(a.window) - ANTIGRAVITY_WINDOW_ORDER.indexOf(b.window));
    if (displayName?.trim() && buckets.length > 0) {
      groups.push({ display_name: displayName, buckets });
    }
  }
  return groups.length > 0 ? { tier_name: tierName, email, groups } : null;
}

export function parseSettingsSnapshot(raw: unknown): SettingsSnapshot | null {
  if (!isRecord(raw)) return null;
  const config = parseRedactedConfig(raw.config);
  const binaryVersion = asString(raw.binary_version);
  const proxy = parseProxyHealth(raw.proxy);
  const versionSkew = asBoolean(raw.version_skew);
  if (!config || binaryVersion === null || !proxy || versionSkew === null) {
    return null;
  }

  let stats: StatsSnapshot | null = null;
  if (raw.stats !== null && raw.stats !== undefined) {
    stats = parseStatsSnapshot(raw.stats);
    if (stats === null) {
      return null;
    }
  }

  const launcherIntegration =
    raw.launcher_integration !== undefined && raw.launcher_integration !== null
      ? parseLauncherIntegration(raw.launcher_integration)
      : null;
  const supportedModels = parseModelPresetsWithFallback(
    raw.supported_models,
    DEFAULT_MODEL_PRESETS,
  );
  const supportedCodexModels = parseModelPresetsWithFallback(
    raw.supported_codex_models,
    DEFAULT_CODEX_MODEL_PRESETS,
  );
  const supportedOllamaModels = parseModelPresetsWithFallback(
    raw.supported_ollama_models,
    DEFAULT_OLLAMA_MODEL_PRESETS,
  );
  let codexLoginPending = false;
  if (raw.codex_login_pending !== undefined) {
    const parsedPending = asBoolean(raw.codex_login_pending);
    if (parsedPending === null) return null;
    codexLoginPending = parsedPending;
  }
  const platform = normalizeHostPlatform(raw.platform);
  const accountPlan = parseAccountPlanStatus(raw.account_plan);
  const topRss = asOptionalNullableNumber(raw.proxy_rss_bytes);
  const proxyRssBytes = topRss !== null ? topRss : (stats?.proxy_rss_bytes ?? null);
  const lsTelemetryActive = asBoolean(raw.ls_telemetry_active) ?? false;
  const reopenPending = asBoolean(raw.reopen_pending) ?? false;
  const lsCatalogRefreshed = asBoolean(raw.ls_catalog_refreshed) ?? false;
  const lastCatalogRefreshAtMs = asOptionalNullableNumber(raw.last_catalog_refresh_at_ms);
  const update =
    raw.update !== undefined && raw.update !== null
      ? parseUpdateStatusSnapshot(raw.update)
      : null;

  return {
    config,
    binary_version: binaryVersion,
    proxy,
    version_skew: versionSkew,
    stats,
    // Additive and optional: a malformed block degrades to "log unavailable", never to a
    // zero session, and never invalidates the rest of the snapshot.
    session_usage: parseSessionUsage(raw.session_usage),
    launcher_integration: launcherIntegration,
    supported_models: supportedModels,
    supported_codex_models: supportedCodexModels,
    supported_ollama_models: supportedOllamaModels,
    codex_login_pending: codexLoginPending,
    codex_usage_limits: config.providers.codex.authenticated && !codexLoginPending
      ? parseCodexUsageLimits(raw.codex_usage_limits)
      : null,
    ollama_balance: config.providers.ollama.api_key_configured
      ? parseOllamaBalanceStatus(raw.ollama_balance)
      : null,
    openrouter_key_status: config.providers.openrouter.api_key_configured
      ? parseOpenRouterKeyStatusSnapshot(raw.openrouter_key_status)
      : null,
    antigravity_subscription: parseAntigravitySubscription(raw.antigravity_subscription),
    platform,
    account_plan: accountPlan,
    proxy_rss_bytes: proxyRssBytes,
    ls_telemetry_active: lsTelemetryActive,
    reopen_pending: reopenPending,
    ls_catalog_refreshed: lsCatalogRefreshed,
    last_catalog_refresh_at_ms: lastCatalogRefreshAtMs,
    update,
  };
}

function asUpdateLifecycleState(raw: unknown): UpdateLifecycleState | null {
  if (
    raw === "up_to_date" ||
    raw === "available" ||
    raw === "upgrading" ||
    raw === "upgraded" ||
    raw === "failed" ||
    raw === "disabled"
  ) {
    return raw;
  }
  return null;
}

function asInstallChannel(raw: unknown): InstallChannel | null {
  if (raw === "npx" || raw === "uvx" || raw === "direct" || raw === "local") {
    return raw;
  }
  return null;
}

export function parseUpdateStatusSnapshot(raw: unknown): UpdateStatusSnapshot | null {
  if (!isRecord(raw)) return null;
  const state = asUpdateLifecycleState(raw.state);
  const channel = asInstallChannel(raw.channel);
  const currentVersion = asString(raw.current_version)?.trim() ?? "";
  const canOneClickUpgrade = asBoolean(raw.can_one_click_upgrade);
  const fallbackCommand = asString(raw.fallback_command);

  if (
    state === null ||
    channel === null ||
    !currentVersion ||
    canOneClickUpgrade === null ||
    fallbackCommand === null
  ) {
    return null;
  }

  return {
    state,
    channel,
    current_version: currentVersion,
    latest_version: asOptionalNullableString(raw.latest_version),
    can_one_click_upgrade: canOneClickUpgrade,
    fallback_command: fallbackCommand,
    checked_at_ms: asOptionalNullableNumber(raw.checked_at_ms),
    error: asOptionalNullableString(raw.error),
    checking: asBoolean(raw.checking) ?? false,
    check_error: asOptionalNullableString(raw.check_error),
    last_attempt_at_ms: asOptionalNullableNumber(raw.last_attempt_at_ms),
    manual_cooldown_remaining_secs: asOptionalNullableNumber(raw.manual_cooldown_remaining_secs),
    auto_check_enabled: asBoolean(raw.auto_check_enabled) ?? true,
    auto_check_disabled_by_env: asBoolean(raw.auto_check_disabled_by_env) ?? false,
  };
}

export interface ParsedSemVer {
  major: number;
  minor: number;
  patch: number;
  prerelease: Array<number | string>;
}

export function parseSemVerStrict(raw: string): ParsedSemVer | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const dashIdx = trimmed.indexOf("-");
  const core = dashIdx === -1 ? trimmed : trimmed.slice(0, dashIdx);
  const preRaw = dashIdx === -1 ? null : trimmed.slice(dashIdx + 1);
  const parts = core.split(".");
  if (parts.length !== 3) return null;
  const nums: number[] = [];
  for (const part of parts) {
    if (!/^(0|[1-9][0-9]*)$/.test(part)) return null;
    const n = Number(part);
    if (!Number.isSafeInteger(n)) return null;
    nums.push(n);
  }
  const prerelease: Array<number | string> = [];
  if (preRaw !== null) {
    if (!preRaw) return null;
    for (const ident of preRaw.split(".")) {
      if (!ident || !/^[0-9A-Za-z-]+$/.test(ident)) return null;
      if (/^[0-9]+$/.test(ident)) {
        if (ident.length > 1 && ident.startsWith("0")) return null;
        const n = Number(ident);
        if (!Number.isSafeInteger(n)) return null;
        prerelease.push(n);
      } else {
        prerelease.push(ident);
      }
    }
  }
  return { major: nums[0], minor: nums[1], patch: nums[2], prerelease };
}

export function compareSemVer(a: string, b: string): number | null {
  const pa = parseSemVerStrict(a);
  const pb = parseSemVerStrict(b);
  if (!pa || !pb) return null;
  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;

  const aPre = pa.prerelease;
  const bPre = pb.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const len = Math.min(aPre.length, bPre.length);
  for (let i = 0; i < len; i += 1) {
    const ai = aPre[i];
    const bi = bPre[i];
    if (ai === bi) continue;
    if (typeof ai === "number" && typeof bi === "number") {
      return ai < bi ? -1 : 1;
    }
    if (typeof ai === "number") return -1;
    if (typeof bi === "number") return 1;
    return ai < bi ? -1 : 1;
  }
  if (aPre.length === bPre.length) return 0;
  return aPre.length < bPre.length ? -1 : 1;
}

function parseUsageBucket(raw: unknown): UsageBucket | null {
  if (!isRecord(raw)) return null;
  const label = asString(raw.label);
  const requests = asNumber(raw.requests);
  const inputTokens = asNumber(raw.input_tokens);
  const cachedTokens = asNumber(raw.cached_tokens);
  const outputTokens = asNumber(raw.output_tokens);
  const reasoningTokens = asNumber(raw.reasoning_tokens) ?? 0;

  if (
    label === null ||
    requests === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    label,
    requests,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
  };
}

function parseUsageBreakdownRow(raw: unknown): UsageBreakdownRow | null {
  if (!isRecord(raw)) return null;
  const key = asString(raw.key);
  const provider = asString(raw.provider);
  const requests = asNumber(raw.requests);
  const inputTokens = asNumber(raw.input_tokens);
  const cachedTokens = asNumber(raw.cached_tokens);
  const outputTokens = asNumber(raw.output_tokens);
  const reasoningTokens = asNumber(raw.reasoning_tokens) ?? 0;
  const avgLatencyMs = asNumber(raw.avg_latency_ms) ?? 0;

  if (
    key === null ||
    provider === null ||
    requests === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    key,
    provider,
    source: asOptionalNullableString(raw.source),
    model_display_name: asOptionalNullableString(raw.model_display_name),
    project_display_name: asOptionalNullableString(raw.project_display_name),
    model_count: asOptionalNullableNumber(raw.model_count),
    requests,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
    avg_latency_ms: avgLatencyMs,
  };
}

function parseUsageProjectModelRow(raw: unknown): UsageProjectModelRow | null {
  if (!isRecord(raw)) return null;
  const project = asString(raw.project);
  const provider = asString(raw.provider);
  const source = asString(raw.source);
  const model = asString(raw.model);
  const inputTokens = asNumber(raw.input_tokens);
  const cachedTokens = asNumber(raw.cached_tokens);
  const outputTokens = asNumber(raw.output_tokens);
  const reasoningTokens = asNumber(raw.reasoning_tokens) ?? 0;

  if (
    project === null ||
    provider === null ||
    source === null ||
    model === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    project,
    provider,
    source,
    model,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
  };
}

export function parseUsageSummary(raw: unknown): UsageSummary | null {
  if (!isRecord(raw)) return null;
  const rangeRaw = raw.range;
  if (rangeRaw !== "1d" && rangeRaw !== "7d" && rangeRaw !== "30d") {
    return null;
  }
  const sinceUtc = asString(raw.since_utc);
  const totals = parseUsageBucket(raw.totals);
  if (sinceUtc === null || !totals) return null;

  const buckets: UsageBucket[] = [];
  if (Array.isArray(raw.buckets)) {
    for (const item of raw.buckets) {
      const b = parseUsageBucket(item);
      if (b) buckets.push(b);
    }
  }

  const byModel: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_model)) {
    for (const item of raw.by_model) {
      const r = parseUsageBreakdownRow(item);
      if (r) byModel.push(r);
    }
  }

  const byProvider: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_provider)) {
    for (const item of raw.by_provider) {
      const r = parseUsageBreakdownRow(item);
      if (r) byProvider.push(r);
    }
  }

  const byProject: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_project)) {
    for (const item of raw.by_project) {
      const r = parseUsageBreakdownRow(item);
      if (r) byProject.push(r);
    }
  }

  const byProjectModels: UsageProjectModelRow[] = [];
  if (Array.isArray(raw.by_project_models)) {
    for (const item of raw.by_project_models) {
      const r = parseUsageProjectModelRow(item);
      if (r) byProjectModels.push(r);
    }
  }

  return {
    range: rangeRaw,
    since_utc: sinceUtc,
    totals,
    buckets,
    by_model: byModel,
    by_provider: byProvider,
    by_project: byProject,
    by_project_models: byProjectModels,
  };
}

export function parseTestConnectionPayload(raw: unknown): TestConnectionPayload | null {
  if (!isRecord(raw)) return null;
  const ok = asBoolean(raw.ok);
  const message = asString(raw.message);
  if (ok === null || message === null) return null;
  return { ok, message };
}

export function parseStartCodexLoginPayload(raw: unknown): StartCodexLoginPayload | null {
  if (!isRecord(raw)) return null;
  const authorizeUrl = asString(raw.authorize_url)?.trim() ?? "";
  const callbackListening = asBoolean(raw.callback_listening);
  const manualFallback = asBoolean(raw.manual_fallback);
  if (!authorizeUrl || callbackListening === null || manualFallback === null) return null;
  return {
    authorize_url: authorizeUrl,
    callback_listening: callbackListening,
    manual_fallback: manualFallback,
  };
}

export function extractToolText(result: ToolCallResultLike): string {
  if (!Array.isArray(result.content)) return "";
  return result.content
    .filter((block) => block.type === "text" && typeof block.text === "string")
    .map((block) => block.text ?? "")
    .join("\n")
    .trim();
}

export function extractStructuredPayload(result: ToolCallResultLike): unknown {
  if (result.structuredContent !== undefined && result.structuredContent !== null) {
    return result.structuredContent;
  }
  const text = extractToolText(result);
  if (!text) return null;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return null;
  }
}

export function extractToolErrorText(result: ToolCallResultLike): string {
  if (isRecord(result.structuredContent)) {
    const structuredError = asString(result.structuredContent.error);
    if (structuredError) return structuredError;
  }
  const text = extractToolText(result);
  return text || "The companion API reported an error.";
}

export function formatCaughtError(err: unknown): string {
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  return "Request failed. Check the companion sidecar connection.";
}

export function validateApiKey(
  raw: string,
  provider: "gemini" | "ollama" | "openrouter" = "gemini",
): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    if (provider === "ollama") return "Paste an Ollama API key first.";
    if (provider === "openrouter") return "Paste an OpenRouter API key first.";
    return "Paste a Google AI Studio API key first.";
  }
  if (trimmed.toLowerCase() === PLACEHOLDER_API_KEY) {
    if (provider === "ollama") {
      return "Placeholder key cannot be saved. Paste a real Ollama API key.";
    }
    if (provider === "openrouter") {
      return "Placeholder key cannot be saved. Paste a real OpenRouter API key.";
    }
    return "Placeholder key cannot be saved. Paste a real Gemini API key.";
  }
  if (!/^[\x21-\x7e]+$/.test(trimmed)) {
    return "API key must contain printable ASCII characters with no spaces.";
  }
  return null;
}

/** Picker/usage model-ID prefix of OpenCode Go models (mirrors `OPENCODE_GO_MODEL_PREFIX`). */
export const OPENCODE_GO_MODEL_PREFIX = "ocgo-";

/** Curated OpenCode Go models keyed by bare upstream ID (mirrors `CURATED_OPENCODE_GO_MODELS`). */
export const CURATED_OPENCODE_GO_MODELS: Readonly<
  Record<string, { displayName: string; contextWindow: number }>
> = {
  "glm-5.4": { displayName: "GLM-5.4", contextWindow: 1_000_000 },
  "kimi-k3.1-pro": { displayName: "Kimi K3.1 Pro", contextWindow: 1_048_576 },
  "deepseek-v4-pro": { displayName: "DeepSeek V4 Pro", contextWindow: 1_000_000 },
  "minimax-m4": { displayName: "MiniMax M4", contextWindow: 1_000_000 },
  "deepseek-v4.1-flash": { displayName: "DeepSeek V4.1 Flash", contextWindow: 1_000_000 },
  "kimi-k3": { displayName: "Kimi K3", contextWindow: 1_048_576 },
  "glm-5.3": { displayName: "GLM-5.3", contextWindow: 1_000_000 },
  "glm-5.3-flash": { displayName: "GLM-5.3 Flash", contextWindow: 1_000_000 },
  "minimax-m3.1-flash": { displayName: "MiniMax M3.1 Flash", contextWindow: 1_000_000 },
  "mimo-v2.6-pro": { displayName: "MiMo-V2.6 Pro", contextWindow: 1_048_576 },
  "mimo-v2.6-flash": { displayName: "MiMo-V2.6 Flash", contextWindow: 1_048_576 },
  "hy4": { displayName: "Hy4", contextWindow: 1_048_576 },
  "hy4-flash": { displayName: "Hy4 Flash", contextWindow: 1_048_576 },
  "hy4-preview": { displayName: "Hy4 Preview", contextWindow: 1_048_576 },
  "hy3": { displayName: "Hy3", contextWindow: 256_000 },
  "longcat-2.5": { displayName: "LongCat-2.5", contextWindow: 1_000_000 },
  "step-5": { displayName: "Step 5", contextWindow: 1_000_000 },
  "beam-contributor": { displayName: "Beam Contributor", contextWindow: 1_048_576 },
  "muse-spark-1.3-contributor": { displayName: "Muse Spark 1.3", contextWindow: 1_048_576 },
  "subq-savant-1.4-free": { displayName: "SubQ Savant 1.4 (Free)", contextWindow: 4_194_304 },
  "iceman-contributor-free": { displayName: "Iceman (Free)", contextWindow: 262_144 },
};
