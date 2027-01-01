import {
  DEFAULT_CODEX_MODEL_PRESETS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  DEFAULT_ENABLED_OPENCODE_GO_MODELS,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
  DEFAULT_MODEL_PRESETS,
  DEFAULT_OLLAMA_CONFIG,
  DEFAULT_OLLAMA_MODEL_PRESETS,
  DEFAULT_OPENCODE_GO_CONFIG,
  DEFAULT_OPENROUTER_CONFIG,
  DEFAULT_OPENROUTER_MODEL_PRESETS,
  PLACEHOLDER_API_KEY,
} from "./catalogs.ts";
import {
  parseCodexUsageLimits,
  parseCodexUsageWindow,
  parseRedactedCodexConfig,
  parseStartCodexLoginPayload,
} from "./codex_decoders.ts";
import {
  decodeCustomEndpointPresets,
  decodeCustomEndpoints,
} from "./custom_endpoints_decoders.ts";
import {
  asBoolean,
  asFiniteNumber,
  asNonEmptyString,
  asNullableNumber,
  asNullableString,
  asOptionalNonNegativeNumber,
  asString,
  clampPercent,
  isRecord,
  lenientOptionalBoolean,
  lenientOptionalNumber,
  lenientOptionalString,
} from "./decoder_primitives.ts";
import {
  dedupeNormalizedModelIds,
  normalizeOllamaConfigModelId,
  normalizeOpenRouterConfigModelId,
} from "./placeholder_models.ts";
import type {
  AccountPlanMode,
  AccountPlanStatus,
  AntigravityQuotaBucket,
  AntigravityQuotaGroup,
  AntigravityQuotaWindow,
  AntigravitySubscription,
  AntigravitySubscriptionState,
  CodingFilterReason,
  DeepSeekBalanceSnapshot,
  DeepSeekBalanceStatus,
  DeepSeekCurrencyBalance,
  GetOpenRouterKeyResult,
  GetOpenRouterModelsResult,
  HostPlatform,
  HostSurface,
  InstallChannel,
  IntegrationState,
  LauncherIntegrationStatus,
  ModelPreset,
  OllamaBalanceSnapshot,
  OllamaBalanceStatus,
  OllamaIncludedUsdBalance,
  OllamaLegacyQuotaWindow,
  OpenCodeGoUsage,
  OpenCodeGoUsageSnapshot,
  OpenCodeGoUsageWindow,
  OpenRouterKeyStatusSnapshot,
  OpenRouterModelInfo,
  OpenRouterModelPricing,
  ProxyHealthSummary,
  RecentCallSnapshot,
  RedactedConfig,
  RedactedOllamaConfig,
  RedactedOpenCodeGoConfig,
  RedactedOpenRouterConfig,
  ResolvedAccountPlan,
  SettingsSnapshot,
  StatsSnapshot,
  TestConnectionPayload,
  UpdateLifecycleState,
  UpdateStatusSnapshot,
} from "./types.ts";
import { parseByModel, parseSessionUsage } from "./usage_decoders.ts";
import {
  parseGetOllamaLocalModelsResult,
  parseLocalOllamaModelInfo,
  parseRedactedOllamaLocalConfig,
  validateOllamaLocalBaseUrl,
  validateOllamaLocalNumCtx,
} from "./ollama_local_decoders.ts";

export {
  parseCodexUsageLimits,
  parseCodexUsageWindow,
  parseGetOllamaLocalModelsResult,
  parseLocalOllamaModelInfo,
  parseRedactedCodexConfig,
  parseRedactedOllamaLocalConfig,
  parseStartCodexLoginPayload,
  validateOllamaLocalBaseUrl,
  validateOllamaLocalNumCtx,
};

export function normalizeHostPlatform(raw: unknown): HostPlatform {
  if (raw === "macos" || raw === "linux" || raw === "windows") {
    return raw;
  }
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  if (/Windows/i.test(ua)) return "windows";
  if (/Mac|Darwin/i.test(ua)) return "macos";
  return "linux";
}

export function normalizeHostSurface(raw: unknown): HostSurface {
  if (raw === "desktop_sidecar" || raw === "hub_sidecar" || raw === "standalone_browser") {
    return raw;
  }
  return "desktop_sidecar";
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
  const timeoutSecs = asFiniteNumber(raw.timeout_secs);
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
    default_model: normalizeOllamaConfigModelId(defaultModel),
    enabled_models: dedupeNormalizedModelIds(enabledModels, normalizeOllamaConfigModelId),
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
  const timeoutSecs = asFiniteNumber(raw.timeout_secs);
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
    enabled_models: dedupeNormalizedModelIds(enabledModels, normalizeOpenRouterConfigModelId),
    timeout_secs: timeoutSecs,
    zdr_only: zdrOnly,
  };
}

export function parseRedactedOpenCodeGoConfig(raw: unknown): RedactedOpenCodeGoConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_OPENCODE_GO_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const timeoutSecs = asFiniteNumber(raw.timeout_secs);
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

export function parseRedactedConfig(raw: unknown): RedactedConfig | null {
  if (!isRecord(raw) || !isRecord(raw.proxy) || !isRecord(raw.providers)) {
    return null;
  }
  const geminiRaw = raw.providers.gemini;
  if (!isRecord(geminiRaw)) return null;

  const codex = parseRedactedCodexConfig(raw.providers.codex);
  if (codex === null) return null;

  const ollama = parseRedactedOllamaConfig(raw.providers.ollama);
  if (ollama === null) return null;

  const ollamaLocal = parseRedactedOllamaLocalConfig(raw.providers.ollama_local);
  if (ollamaLocal === null) return null;

  const openrouter = parseRedactedOpenRouterConfig(raw.providers.openrouter);
  if (openrouter === null) return null;

  const opencodeGo = parseRedactedOpenCodeGoConfig(raw.providers.opencode_go);
  if (opencodeGo === null) return null;

  const customEndpoints = decodeCustomEndpoints(raw.providers.custom_endpoints);
  if (customEndpoints === null) return null;

  const schemaVersion = asFiniteNumber(raw.schema_version) ?? 1;
  const host = asString(raw.proxy.host);
  const port = asFiniteNumber(raw.proxy.port);
  const baseUrl = asString(geminiRaw.base_url);
  const defaultModel = asString(geminiRaw.default_model);
  const timeoutSecs = asFiniteNumber(geminiRaw.timeout_secs);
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

  const enabledModels =
    parseEnabledModelsArray(geminiRaw.enabled_models, DEFAULT_ENABLED_MODELS) ??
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
      ollama_local: ollamaLocal,
      openrouter,
      opencode_go: opencodeGo,
      custom_endpoints: customEndpoints,
    },
    launcher_auto_start: lenientOptionalBoolean(raw.launcher_auto_start),
    check_for_updates: lenientOptionalBoolean(raw.check_for_updates),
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
    const timestampMs = asFiniteNumber(item.timestamp_ms);
    const provider = asString(item.provider);
    const source = asString(item.source);
    const model = asString(item.model);
    const inputTokens = asFiniteNumber(item.input_tokens);
    const cachedTokens = asFiniteNumber(item.cached_tokens);
    const cacheWriteTokens = asOptionalNonNegativeNumber(item.cache_write_tokens);
    const outputTokens = asFiniteNumber(item.output_tokens);
    const reasoningTokens = asFiniteNumber(item.reasoning_tokens) ?? 0;
    const latencyMs = asFiniteNumber(item.latency_ms) ?? 0;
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
      ...(cacheWriteTokens !== null ? { cache_write_tokens: cacheWriteTokens } : {}),
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      latency_ms: latencyMs,
      cold_start: coldStart,
      cache_break: cacheBreak,
    });
  }
  return calls;
}

function parseStatsSnapshot(raw: unknown): StatsSnapshot | null {
  if (!isRecord(raw) || !isRecord(raw.usage)) return null;
  const u = raw.usage;
  const requests = asFiniteNumber(u.requests);
  const promptTokens = asFiniteNumber(u.prompt_tokens);
  const cachedTokens = asFiniteNumber(u.cached_tokens);
  const cacheWriteTokens = asOptionalNonNegativeNumber(u.cache_write_tokens);
  const outputTokens = asFiniteNumber(u.output_tokens);
  const reasoningTokens = asFiniteNumber(u.reasoning_tokens);
  const cacheHitRatio = asFiniteNumber(u.cache_hit_ratio);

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

  const rawMaxCtx = lenientOptionalNumber(raw.max_context_tokens);
  const maxContextTokens = rawMaxCtx !== null && rawMaxCtx > 0 ? rawMaxCtx : null;

  return {
    usage: {
      requests,
      prompt_tokens: promptTokens,
      cached_tokens: cachedTokens,
      ...(cacheWriteTokens !== null ? { cache_write_tokens: cacheWriteTokens } : {}),
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      cache_hit_ratio: cacheHitRatio,
    },
    proxy_rss_bytes: lenientOptionalNumber(raw.proxy_rss_bytes),
    max_context_tokens: maxContextTokens,
    recent_calls: parseRecentCalls(raw.recent_calls),
    by_model: parseByModel(raw.by_model),
  };
}

export function parseLauncherIntegration(raw: unknown): LauncherIntegrationStatus | null {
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
    shell: lenientOptionalString(raw.shell),
    rc_path: lenientOptionalString(raw.rc_path),
    env_script_path: lenientOptionalString(raw.env_script_path),
    binary_path: lenientOptionalString(raw.binary_path),
    symlink_target: lenientOptionalString(raw.symlink_target),
    manual_snippet: lenientOptionalString(raw.manual_snippet),
    message: lenientOptionalString(raw.message),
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
    const id = asNonEmptyString(item.id);
    const displayName = asNonEmptyString(item.display_name);
    const shortLabel = asNonEmptyString(item.short_label);
    if (id && displayName && shortLabel) {
      presets.push({ id, display_name: displayName, short_label: shortLabel });
    }
  }
  return presets.length > 0 ? presets : [...fallback];
}

function parseOllamaLegacyWindow(raw: unknown): OllamaLegacyQuotaWindow | null {
  if (!isRecord(raw)) return null;
  const pct = asFiniteNumber(raw.remaining_percent);
  if (pct === null) return null;
  const resetsAt = asNonEmptyString(raw.resets_at);
  return {
    remaining_percent: clampPercent(pct),
    resets_at: resetsAt,
  };
}

function parseOllamaIncludedUsd(raw: unknown): OllamaIncludedUsdBalance | null | undefined {
  if (raw === undefined || raw === null) return null;
  if (!isRecord(raw)) return undefined;
  const balanceUsd = asFiniteNumber(raw.balance_usd);
  const allowanceUsd = asFiniteNumber(raw.allowance_usd);
  if (balanceUsd === null || balanceUsd < 0 || allowanceUsd === null || allowanceUsd < 0) {
    return undefined;
  }
  return {
    balance_usd: balanceUsd,
    allowance_usd: allowanceUsd,
    period_from: asNonEmptyString(raw.period_from),
    period_until: asNonEmptyString(raw.period_until),
  };
}

export function parseOllamaBalanceSnapshot(raw: unknown): OllamaBalanceSnapshot | null {
  if (!isRecord(raw)) return null;
  const included = parseOllamaIncludedUsd(raw.included);
  if (included === undefined) return null;

  let purchasedBalanceUsd: number | null = null;
  if (raw.purchased_balance_usd !== undefined && raw.purchased_balance_usd !== null) {
    const val = asFiniteNumber(raw.purchased_balance_usd);
    if (val === null || val < 0) return null;
    purchasedBalanceUsd = val;
  }

  const session = parseOllamaLegacyWindow(raw.session);
  const weekly = parseOllamaLegacyWindow(raw.weekly);
  const planTier = asNonEmptyString(raw.plan_tier);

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

function parseOpenCodeGoUsageWindow(raw: unknown): OpenCodeGoUsageWindow | null {
  if (!isRecord(raw)) return null;
  const status = asNonEmptyString(raw.status);
  const percent = asFiniteNumber(raw.percent);
  if (status === null || percent === null || percent < 0 || percent > 100) return null;
  return {
    status,
    percent,
    resets_at: asNonEmptyString(raw.resets_at),
  };
}

export function parseOpenCodeGoUsageSnapshot(raw: unknown): OpenCodeGoUsageSnapshot | null {
  if (!isRecord(raw)) return null;
  let usage: OpenCodeGoUsage | null = null;
  if (isRecord(raw.usage)) {
    const rolling = parseOpenCodeGoUsageWindow(raw.usage.rolling);
    const weekly = parseOpenCodeGoUsageWindow(raw.usage.weekly);
    const monthly = parseOpenCodeGoUsageWindow(raw.usage.monthly);
    if (rolling !== null || weekly !== null || monthly !== null) {
      usage = { rolling, weekly, monthly };
    }
  }
  const observedRaw = asFiniteNumber(raw.observed_at_utc);
  const observedAtUtc = observedRaw !== null && observedRaw >= 0 ? Math.trunc(observedRaw) : null;
  const stale = raw.stale === true;
  const lastFailed = raw.last_failed === true;
  if (usage === null && !lastFailed) return null;
  return {
    usage,
    observed_at_utc: observedAtUtc,
    stale,
    last_failed: lastFailed,
  };
}

export function parseOllamaBalanceStatus(raw: unknown): OllamaBalanceStatus | null {
  if (!isRecord(raw)) return null;

  // Fail-safe: preserve status metadata (refreshing / last_error) even if snapshot fails parsing.
  let snapshot: OllamaBalanceSnapshot | null = null;
  if (raw.snapshot !== undefined && raw.snapshot !== null) {
    snapshot = parseOllamaBalanceSnapshot(raw.snapshot);
  }

  const fetchedAtMs = lenientOptionalNumber(raw.fetched_at_ms);
  const nextAllowedRaw = asFiniteNumber(raw.next_allowed_poll_at_ms);
  const nextAllowedPollAtMs =
    nextAllowedRaw !== null && nextAllowedRaw >= 0 ? nextAllowedRaw : 0;
  const lastError = asNonEmptyString(raw.last_error);
  const lastAttemptAtMs = lenientOptionalNumber(raw.last_attempt_at_ms);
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
  const id = asNonEmptyString(raw.id);
  const name = asNonEmptyString(raw.name);
  if (!id || !name) return null;

  const rawCtx = asFiniteNumber(raw.context_length);
  const contextLength = rawCtx !== null && rawCtx > 0 ? Math.trunc(rawCtx) : null;
  const rawMaxOut = asFiniteNumber(raw.max_output_tokens);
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
  const totalCount = asFiniteNumber(raw.total_count);
  const cached = asBoolean(raw.cached);
  if (totalCount === null || totalCount < 0 || cached === null) return null;

  const models: OpenRouterModelInfo[] = [];
  for (const item of raw.models) {
    const parsed = parseOpenRouterModelInfo(item);
    if (parsed) models.push(parsed);
  }

  const rawCodingCount = asFiniteNumber(raw.coding_ready_count);
  const codingReadyCount =
    rawCodingCount !== null && rawCodingCount >= 0
      ? Math.trunc(rawCodingCount)
      : models.filter((m) => m.coding_ready).length;
  const zdrFetched = asBoolean(raw.zdr_fetched) ?? false;
  const zdrError = asNonEmptyString(raw.zdr_error);
  const fetchedAtMs = lenientOptionalNumber(raw.fetched_at_ms);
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
  const usageUsd = asFiniteNumber(raw.usage_usd);
  const usageDailyUsd = asFiniteNumber(raw.usage_daily_usd);
  const usageWeeklyUsd = asFiniteNumber(raw.usage_weekly_usd);
  const usageMonthlyUsd = asFiniteNumber(raw.usage_monthly_usd);
  const byokUsageUsd = asFiniteNumber(raw.byok_usage_usd);
  const byokUsageDailyUsd = asFiniteNumber(raw.byok_usage_daily_usd);
  const byokUsageWeeklyUsd = asFiniteNumber(raw.byok_usage_weekly_usd);
  const byokUsageMonthlyUsd = asFiniteNumber(raw.byok_usage_monthly_usd);
  const isFreeTier = asBoolean(raw.is_free_tier);
  const fetchedAtMs = asFiniteNumber(raw.fetched_at_ms);
  const nextAllowedPollAtMs = asFiniteNumber(raw.next_allowed_poll_at_ms);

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
    label: asNonEmptyString(raw.label),
    limit_usd: lenientOptionalNumber(raw.limit_usd),
    limit_remaining_usd: lenientOptionalNumber(raw.limit_remaining_usd),
    limit_reset: asNonEmptyString(raw.limit_reset),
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
    rate_limit_requests: lenientOptionalNumber(raw.rate_limit_requests),
    rate_limit_interval: asNonEmptyString(raw.rate_limit_interval),
    free_model_daily_requests: lenientOptionalNumber(raw.free_model_daily_requests),
    fetched_at_ms: Math.max(0, Math.trunc(fetchedAtMs)),
    next_allowed_poll_at_ms: Math.max(0, Math.trunc(nextAllowedPollAtMs)),
    last_error: asNonEmptyString(raw.last_error),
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
    last_error: asNonEmptyString(raw.last_error),
  };
}

const ANTIGRAVITY_WINDOW_ORDER: readonly AntigravityQuotaWindow[] = ["5h", "weekly"];

function parseAntigravityQuotaBucket(raw: unknown): AntigravityQuotaBucket | null {
  if (!isRecord(raw)) return null;
  const window = ANTIGRAVITY_WINDOW_ORDER.find((w) => w === raw.window);
  const fraction = asFiniteNumber(raw.remaining_fraction);
  if (!window || fraction === null || fraction < 0 || fraction > 1) return null;
  const resetsAtMs = asFiniteNumber(raw.resets_at_ms);
  return {
    window,
    remaining_fraction: fraction,
    resets_at_ms: resetsAtMs !== null && Number.isSafeInteger(resetsAtMs) && resetsAtMs > 0 &&
      Number.isFinite(new Date(resetsAtMs).getTime()) ? resetsAtMs : null,
    disabled: raw.disabled === true,
  };
}

function asAntigravitySubscriptionState(raw: unknown): AntigravitySubscriptionState | null {
  return raw === "loading" || raw === "ready" || raw === "unavailable" ? raw : null;
}

export function parseAntigravitySubscription(raw: unknown): AntigravitySubscription | null {
  if (!isRecord(raw)) return null;
  const tierName = asNonEmptyString(raw.tier_name);
  if (!tierName) return null;
  const email = asNonEmptyString(raw.email);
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

function parseDeepSeekCurrencyBalance(raw: unknown): DeepSeekCurrencyBalance | null {
  if (!isRecord(raw)) return null;
  const currency = asNonEmptyString(raw.currency);
  const totalBalance = asFiniteNumber(raw.total_balance);
  const grantedBalance = asFiniteNumber(raw.granted_balance);
  const toppedUpBalance = asFiniteNumber(raw.topped_up_balance);
  if (
    !currency ||
    totalBalance === null ||
    totalBalance < 0 ||
    grantedBalance === null ||
    grantedBalance < 0 ||
    toppedUpBalance === null ||
    toppedUpBalance < 0
  ) {
    return null;
  }
  return {
    currency: currency.toUpperCase(),
    total_balance: totalBalance,
    granted_balance: grantedBalance,
    topped_up_balance: toppedUpBalance,
  };
}

function parseDeepSeekBalanceSnapshot(raw: unknown): DeepSeekBalanceSnapshot | null {
  if (!isRecord(raw)) return null;
  const endpointId = asNonEmptyString(raw.endpoint_id);
  const isAvailable = asBoolean(raw.is_available);
  const fetchedAtMs = asFiniteNumber(raw.fetched_at_ms);
  if (!endpointId || isAvailable === null || fetchedAtMs === null || fetchedAtMs < 0) {
    return null;
  }
  const balanceInfos: DeepSeekCurrencyBalance[] = [];
  if (Array.isArray(raw.balance_infos)) {
    for (const item of raw.balance_infos) {
      const parsed = parseDeepSeekCurrencyBalance(item);
      if (parsed) balanceInfos.push(parsed);
    }
  }
  return {
    endpoint_id: endpointId,
    is_available: isAvailable,
    balance_infos: balanceInfos,
    fetched_at_ms: Math.trunc(fetchedAtMs),
  };
}

export function parseDeepSeekBalanceStatus(raw: unknown): DeepSeekBalanceStatus | null {
  if (!isRecord(raw)) return null;
  const snapshot =
    raw.snapshot !== undefined && raw.snapshot !== null
      ? parseDeepSeekBalanceSnapshot(raw.snapshot)
      : null;
  const lastError = asNonEmptyString(raw.last_error);
  const fetchedAtMs = lenientOptionalNumber(raw.fetched_at_ms);
  const lastAttemptAtMs = lenientOptionalNumber(raw.last_attempt_at_ms);
  const refreshing = asBoolean(raw.refreshing) ?? false;
  if (!snapshot && !lastError && !refreshing) {
    return null;
  }
  return {
    snapshot,
    last_error: lastError,
    fetched_at_ms: fetchedAtMs,
    last_attempt_at_ms: lastAttemptAtMs,
    refreshing,
  };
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
  const hostSurface = normalizeHostSurface(raw.host_surface);
  const accountPlan = parseAccountPlanStatus(raw.account_plan);
  const topRss = lenientOptionalNumber(raw.proxy_rss_bytes);
  const proxyRssBytes = topRss !== null ? topRss : (stats?.proxy_rss_bytes ?? null);
  const lsTelemetryActive = asBoolean(raw.ls_telemetry_active) ?? false;
  const reopenPending = asBoolean(raw.reopen_pending) ?? false;
  const lsCatalogRefreshed = asBoolean(raw.ls_catalog_refreshed) ?? false;
  const lastCatalogRefreshAtMs = lenientOptionalNumber(raw.last_catalog_refresh_at_ms);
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
    custom_endpoint_presets: decodeCustomEndpointPresets(raw.custom_endpoint_presets),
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
    opencode_go_usage: parseOpenCodeGoUsageSnapshot(raw.opencode_go_usage),
    deepseek_balance: parseDeepSeekBalanceStatus(raw.deepseek_balance),
    antigravity_subscription: parseAntigravitySubscription(raw.antigravity_subscription),
    antigravity_subscription_state: asAntigravitySubscriptionState(raw.antigravity_subscription_state),
    platform,
    host_surface: hostSurface,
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
  const currentVersion = asNonEmptyString(raw.current_version);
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
    latest_version: lenientOptionalString(raw.latest_version),
    can_one_click_upgrade: canOneClickUpgrade,
    fallback_command: fallbackCommand,
    checked_at_ms: lenientOptionalNumber(raw.checked_at_ms),
    error: lenientOptionalString(raw.error),
    checking: asBoolean(raw.checking) ?? false,
    check_error: lenientOptionalString(raw.check_error),
    last_attempt_at_ms: lenientOptionalNumber(raw.last_attempt_at_ms),
    manual_cooldown_remaining_secs: lenientOptionalNumber(raw.manual_cooldown_remaining_secs),
    auto_check_enabled: asBoolean(raw.auto_check_enabled) ?? true,
    auto_check_disabled_by_env: asBoolean(raw.auto_check_disabled_by_env) ?? false,
  };
}

export function parseTestConnectionPayload(raw: unknown): TestConnectionPayload | null {
  if (!isRecord(raw)) return null;
  const ok = asBoolean(raw.ok);
  const message = asString(raw.message);
  if (ok === null || message === null) return null;
  return { ok, message };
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
