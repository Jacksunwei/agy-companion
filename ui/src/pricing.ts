import { safeNonNeg, safeNonNegSum } from "./breakdown.ts";
import {
  CURATED_CODEX_MODEL_CATALOG,
  CURATED_MODEL_CATALOG,
  CURATED_OLLAMA_MODEL_CATALOG,
  CURATED_OPENCODE_GO_MODELS,
  CURATED_OPENROUTER_MODEL_CATALOG,
  OPENCODE_GO_MODEL_PREFIX,
} from "./catalogs.ts";
import type {
  LocalOllamaModelInfo,
  ModelPreset,
  ModelSessionStats,
  OpenRouterModelInfo,
  RedactedCustomEndpointConfig,
  UsageBreakdownRow,
  UsageBucket,
  UsageSummary,
} from "./types.ts";
import {
  EXTRA_MODEL_DISPLAY_NAMES,
  lookupStaticPlaceholder,
  resolveDeepSeekV41FlashPricingId,
  stripPickerProviderSuffix,
} from "./placeholder_models.ts";
import {
  MODEL_LIST_PRICES,
  OPENCODE_GO_LIST_PRICES,
  type ModelListPrice,
} from "./model_prices.ts";

export { MODEL_LIST_PRICES, stripPickerProviderSuffix, type ModelListPrice };

export interface TokenUsageInput {
  inputTokens: number;
  cachedTokens: number;
  cacheWriteTokens?: number;
  outputTokens: number;
  reasoningTokens?: number;
}

export interface CostBreakdown {
  totalUsd: number;
  cachedReadUsd: number;
  cacheWriteUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
}

export interface SessionCostSummary {
  hasPricedModels: boolean;
  totalUsd: number;
  cachedReadUsd: number;
  cacheWriteUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
  byModelKey: Map<string, CostBreakdown | null>;
}

export interface UsageCostSummary {
  hasPricedModels: boolean;
  totalUsd: number;
  cachedReadUsd: number;
  cacheWriteUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
  byModelKey: Map<string, CostBreakdown | null>;
  byProviderKey: Map<string, number | null>;
  byProjectKey: Map<string, number | null>;
  bucketCosts: Array<CostBreakdown | null>;
}

const liveOpenCodeGoPrices = new Map<string, ModelListPrice>();
let liveOpenCodeGoPriceRevision = 0;

export function setLiveOpenCodeGoModelPrices(
  models: ReadonlyArray<{
    id: string;
    context_window?: number;
    input_per_m?: number;
    cached_per_m?: number;
    cache_write_per_m?: number;
    output_per_m?: number;
  }>,
): void {
  const next = new Map<string, ModelListPrice>();
  for (const model of models) {
    const id = normalizeModelId(model.id);
    if (!id) continue;
    const inputPerM = model.input_per_m;
    const outputPerM = model.output_per_m;
    if (
      inputPerM == null ||
      outputPerM == null ||
      !Number.isFinite(inputPerM) ||
      !Number.isFinite(outputPerM) ||
      inputPerM < 0 ||
      outputPerM < 0
    ) {
      continue;
    }
    const rawCached = model.cached_per_m;
    const cachedPerM =
      rawCached != null && Number.isFinite(rawCached) && rawCached >= 0 ? rawCached : inputPerM;
    const rawCacheWrite = model.cache_write_per_m;
    const cacheWritePerM =
      rawCacheWrite != null && Number.isFinite(rawCacheWrite) && rawCacheWrite >= 0
        ? rawCacheWrite
        : OPENCODE_GO_LIST_PRICES[id]?.cacheWritePerM;
    const contextWindow =
      model.context_window != null && Number.isFinite(model.context_window) && model.context_window > 0
        ? model.context_window
        : (CURATED_OPENCODE_GO_MODELS[id]?.contextWindow ?? 200_000);
    next.set(id, {
      inputPerM,
      cachedPerM,
      ...(cacheWritePerM !== undefined ? { cacheWritePerM } : {}),
      outputPerM,
      contextWindow,
    });
  }
  if (next.size === 0) return;
  let changed = next.size !== liveOpenCodeGoPrices.size;
  if (!changed) {
    for (const [id, rate] of next) {
      const prev = liveOpenCodeGoPrices.get(id);
      if (
        !prev ||
        prev.inputPerM !== rate.inputPerM ||
        prev.cachedPerM !== rate.cachedPerM ||
        prev.cacheWritePerM !== rate.cacheWritePerM ||
        prev.outputPerM !== rate.outputPerM ||
        prev.contextWindow !== rate.contextWindow
      ) {
        changed = true;
        break;
      }
    }
  }
  if (!changed) return;
  liveOpenCodeGoPrices.clear();
  for (const [id, rate] of next) {
    liveOpenCodeGoPrices.set(id, rate);
  }
  liveOpenCodeGoPriceRevision += 1;
}

export function getLiveOpenCodeGoPriceRevision(): number {
  return liveOpenCodeGoPriceRevision;
}

export function resetLiveOpenCodeGoModelPrices(): void {
  if (liveOpenCodeGoPrices.size === 0) return;
  liveOpenCodeGoPrices.clear();
  liveOpenCodeGoPriceRevision += 1;
}

const liveOpenRouterPrices = new Map<string, ModelListPrice>();
let liveOpenRouterPriceRevision = 0;

export function setLiveOpenRouterModelPrices(
  models: ReadonlyArray<OpenRouterModelInfo>,
): void {
  const next = new Map<string, ModelListPrice>();
  for (const model of models) {
    const id = normalizeModelId(model.id);
    if (!id) continue;
    const prompt = model.pricing.prompt;
    const completion = model.pricing.completion;
    if (
      prompt == null ||
      completion == null ||
      !Number.isFinite(prompt) ||
      !Number.isFinite(completion) ||
      prompt < 0 ||
      completion < 0
    ) {
      continue;
    }
    const inputPerM = prompt * 1_000_000;
    const outputPerM = completion * 1_000_000;
    const rawCache = model.pricing.input_cache_read;
    const cachedPerM =
      rawCache != null && Number.isFinite(rawCache) && rawCache >= 0
        ? rawCache * 1_000_000
        : inputPerM;
    const contextWindow =
      model.context_length != null &&
      Number.isFinite(model.context_length) &&
      model.context_length > 0
        ? model.context_length
        : 128_000;
    next.set(id, {
      inputPerM,
      cachedPerM,
      outputPerM,
      contextWindow,
    });
  }

  let changed = next.size !== liveOpenRouterPrices.size;
  if (!changed) {
    for (const [id, rate] of next) {
      const prev = liveOpenRouterPrices.get(id);
      if (
        !prev ||
        prev.inputPerM !== rate.inputPerM ||
        prev.cachedPerM !== rate.cachedPerM ||
        prev.outputPerM !== rate.outputPerM ||
        prev.contextWindow !== rate.contextWindow
      ) {
        changed = true;
        break;
      }
    }
  }
  if (!changed) return;

  liveOpenRouterPrices.clear();
  for (const [id, rate] of next) {
    liveOpenRouterPrices.set(id, rate);
  }
  liveOpenRouterPriceRevision += 1;
}

export function getLiveOpenRouterPriceRevision(): number {
  return liveOpenRouterPriceRevision;
}

const DEFAULT_OLLAMA_LOCAL_CONTEXT_WINDOW = 32_768;
const liveOllamaLocalMetadata = new Map<
  string,
  { displayName: string; contextWindow: number | null }
>();
let liveOllamaLocalNumCtxOverride: number | null = null;

export function setLiveOllamaLocalModels(
  models: ReadonlyArray<LocalOllamaModelInfo>,
  numCtxOverride?: number | null,
): void {
  liveOllamaLocalMetadata.clear();
  for (const model of models) {
    const id = normalizeModelId(model.id);
    if (!id) continue;
    const ctx =
      model.context_window != null &&
      Number.isFinite(model.context_window) &&
      model.context_window > 0
        ? Math.trunc(model.context_window)
        : null;
    liveOllamaLocalMetadata.set(id, {
      displayName: model.display_name.trim() || model.id,
      contextWindow: ctx,
    });
  }
  if (numCtxOverride !== undefined) {
    liveOllamaLocalNumCtxOverride =
      numCtxOverride !== null && Number.isFinite(numCtxOverride) && numCtxOverride > 0
        ? Math.trunc(numCtxOverride)
        : null;
  }
}

export function setLiveOllamaLocalNumCtxOverride(numCtx: number | null): void {
  liveOllamaLocalNumCtxOverride =
    numCtx !== null && Number.isFinite(numCtx) && numCtx > 0 ? Math.trunc(numCtx) : null;
}

export function resetLiveOllamaLocalModels(): void {
  liveOllamaLocalMetadata.clear();
  liveOllamaLocalNumCtxOverride = null;
}

function resolveOllamaLocalContextWindow(upstream: string): number {
  if (liveOllamaLocalNumCtxOverride !== null) {
    return liveOllamaLocalNumCtxOverride;
  }
  const meta = liveOllamaLocalMetadata.get(upstream);
  if (meta?.contextWindow) {
    return meta.contextWindow;
  }
  return DEFAULT_OLLAMA_LOCAL_CONTEXT_WINDOW;
}

interface LiveCustomEndpointMeta {
  id: string;
  name: string;
  manualModels: Map<string, string>;
}

const liveCustomEndpointsMeta = new Map<string, LiveCustomEndpointMeta>();

export function setLiveCustomEndpointsMeta(
  endpoints: ReadonlyArray<RedactedCustomEndpointConfig>,
): void {
  liveCustomEndpointsMeta.clear();
  for (const ep of endpoints) {
    const id = ep.id.trim().toLowerCase();
    if (!id) continue;
    const manualModels = new Map<string, string>();
    for (const [mIdRaw, meta] of Object.entries(ep.model_metadata ?? {})) {
      const mId = mIdRaw.trim();
      const display = meta?.display_name?.trim();
      if (mId && display) {
        manualModels.set(mId, display);
        manualModels.set(mId.toLowerCase(), display);
      }
    }
    for (const m of ep.manual_models ?? []) {
      const mId = m.id.trim();
      const display = m.display_name?.trim();
      if (mId && display) {
        manualModels.set(mId, display);
        manualModels.set(mId.toLowerCase(), display);
      }
    }
    liveCustomEndpointsMeta.set(id, {
      id,
      name: ep.name.trim() || "Custom",
      manualModels,
    });
  }
}

export function resetLiveCustomEndpointsMeta(): void {
  liveCustomEndpointsMeta.clear();
}


const ROUTING_WIRE_PREFIXES: ReadonlyArray<readonly [string, string]> = [
  ["gemini--", "gemini"],
  ["codex--", "openai-codex"],
  ["ollama--", "ollama"],
  ["olocal--", "ollama-local"],
  ["or--", "openrouter"],
  ["ocgo--", "opencode-go"],
];

const VALID_ROUTING_EFFORTS: ReadonlySet<string> = new Set([
  "off",
  "on",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
]);

function decodeCanonicalBody(rest: string): string | null {
  if (!rest || rest.includes(":")) return null;
  let decoded = "";
  for (let i = 0; i < rest.length; ) {
    const ch = rest[i];
    if (ch === "~") {
      if (i + 1 >= rest.length) return null;
      const next = rest[i + 1];
      if (next === "0") {
        decoded += "~";
        i += 2;
      } else if (next === "s") {
        decoded += "/";
        i += 2;
      } else if (next === "c") {
        decoded += ":";
        i += 2;
      } else if (next === "e") {
        const eff = rest.slice(i + 2).toLowerCase();
        if (!VALID_ROUTING_EFFORTS.has(eff)) return null;
        break;
      } else {
        return null;
      }
    } else {
      decoded += ch;
      i += 1;
    }
  }
  return decoded.length > 0 ? decoded : null;
}

function stripRoutingWrappers(rawInput: string): string {
  let out = rawInput.trim();
  while (true) {
    const next = out.replace(/^(?:gemini-api:\/\/|companion\/|models\/)\/*/i, "");
    if (next === out) break;
    out = next;
  }
  return out;
}

export function unwrapRoutingSlug(modelId: string): {
  providerFromSlug: string | null;
  upstream: string;
} {
  const raw = stripRoutingWrappers(modelId);
  const norm = raw.toLowerCase();
  if (norm.startsWith("custom--")) {
    const rest = raw.slice("custom--".length);
    const sepIdx = rest.indexOf("--");
    if (sepIdx > 0) {
      const endpointId = rest.slice(0, sepIdx).toLowerCase();
      if (
        endpointId.length <= 32 &&
        /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/.test(endpointId) &&
        !endpointId.includes("--")
      ) {
        const decoded = decodeCanonicalBody(rest.slice(sepIdx + 2));
        if (decoded !== null) {
          return { providerFromSlug: `custom:${endpointId}`, upstream: decoded };
        }
      }
    }
    return { providerFromSlug: null, upstream: norm };
  }
  for (const [prefix, provider] of ROUTING_WIRE_PREFIXES) {
    if (norm.startsWith(prefix)) {
      const decoded = decodeCanonicalBody(norm.slice(prefix.length));
      if (decoded !== null) {
        return { providerFromSlug: provider, upstream: decoded };
      }
      return { providerFromSlug: null, upstream: norm };
    }
  }
  return { providerFromSlug: null, upstream: norm };
}

function normalizeModelId(modelId: string): string {
  return unwrapRoutingSlug(modelId).upstream.toLowerCase();
}

/** Bare upstream ID of a namespaced OpenCode Go model (`ocgo-<id>`), else `null`. */
function openCodeGoUpstreamId(norm: string): string | null {
  return norm.startsWith(OPENCODE_GO_MODEL_PREFIX) && norm.length > OPENCODE_GO_MODEL_PREFIX.length
    ? norm.slice(OPENCODE_GO_MODEL_PREFIX.length)
    : null;
}

function isCustomProviderId(provider: string): boolean {
  return provider === "custom" || provider.startsWith("custom:");
}

function resolveModelContext(
  modelId: string,
  provider?: string,
): {
  isOpenCodeGo: boolean;
  isOllamaLocal: boolean;
  isCustom: boolean;
  providerFromSlug: string | null;
  effectiveProvider: string;
  upstream: string;
} {
  const { providerFromSlug, upstream: slugUpstream } = unwrapRoutingSlug(modelId);
  const normProvider = provider?.trim().toLowerCase() ?? "";
  const effectiveProvider = normProvider || providerFromSlug || "";
  const isOllamaLocal = effectiveProvider === "ollama-local";
  const isCustom = isCustomProviderId(effectiveProvider);
  const legacyOcgo = isOllamaLocal || isCustom ? null : openCodeGoUpstreamId(slugUpstream);
  const isOpenCodeGo =
    !isOllamaLocal &&
    !isCustom &&
    (effectiveProvider === "opencode-go" || legacyOcgo !== null);
  return {
    isOpenCodeGo,
    isOllamaLocal,
    isCustom,
    providerFromSlug,
    effectiveProvider,
    upstream: isOpenCodeGo ? (legacyOcgo ?? slugUpstream) : slugUpstream,
  };
}

const CURATED_BOOL_OLLAMA_IDS: ReadonlySet<string> = new Set([
  "hy4",
  "mimo-v2.6-pro",
  "gemma4:31b",
]);

const CURATED_LEVELS_OFF_OLLAMA_IDS: ReadonlySet<string> = new Set([
  "kimi-k3.1-pro",
  "deepseek-v4.1-flash",
  "deepseek-v4-pro:0813",
  "muse-spark-open",
]);

function canonicalizeForPricing(norm: string, allowOffOn = false): string {
  let s = norm.replace(/@\d{8}$/, "");
  const boolOllama = /^(.+)-(?:on|off)$/.exec(s);
  if (boolOllama && CURATED_BOOL_OLLAMA_IDS.has(boolOllama[1])) {
    return boolOllama[1];
  }
  const levelsOffOllama = /^(.+)-off$/.exec(s);
  if (levelsOffOllama && CURATED_LEVELS_OFF_OLLAMA_IDS.has(levelsOffOllama[1])) {
    return levelsOffOllama[1];
  }
  s = s.replace(
    allowOffOn ? /-(?:off|on|low|medium|high|max|xhigh)$/ : /-(?:low|medium|high|max|xhigh)$/,
    "",
  );
  s = s.replace(/-tiered$/, "");
  s = s.replace(/-(?:\d{8}|\d{4}-\d{2}-\d{2})$/, "");
  s = s.replace(/-(?:preview|latest|thinking)$/, "");
  return s;
}

export function getModelListPrice(modelId: string, provider?: string): ModelListPrice | null {
  const { isOpenCodeGo, isOllamaLocal, isCustom, effectiveProvider, upstream } = resolveModelContext(
    modelId,
    provider,
  );
  const lowerUpstream = upstream.toLowerCase();
  if (!lowerUpstream) return null;
  if (isCustom) return null;
  if (isOllamaLocal) {
    return {
      inputPerM: 0,
      cachedPerM: 0,
      outputPerM: 0,
      contextWindow: resolveOllamaLocalContextWindow(canonicalizeForPricing(lowerUpstream, true)),
    };
  }
  if (isOpenCodeGo) {
    const liveExact = liveOpenCodeGoPrices.get(lowerUpstream);
    if (liveExact) return liveExact;
    const exact = OPENCODE_GO_LIST_PRICES[lowerUpstream];
    if (exact) return exact;
    const canonical = canonicalizeForPricing(lowerUpstream, true);
    const liveCanonical = liveOpenCodeGoPrices.get(canonical);
    if (liveCanonical) return liveCanonical;
    const canonicalMatch = OPENCODE_GO_LIST_PRICES[canonical];
    if (canonicalMatch) return canonicalMatch;
    return null;
  }
  const placeholderNorm = lookupStaticPlaceholder(lowerUpstream)?.id ?? lowerUpstream;
  const norm = resolveDeepSeekV41FlashPricingId(placeholderNorm, effectiveProvider) ?? placeholderNorm;

  const liveExact = liveOpenRouterPrices.get(norm);
  if (liveExact) return liveExact;

  const exact = MODEL_LIST_PRICES[norm];
  if (exact) return exact;

  const strippedCanonical = canonicalizeForPricing(norm, effectiveProvider === "ollama");
  const canonical =
    resolveDeepSeekV41FlashPricingId(strippedCanonical, effectiveProvider) ?? strippedCanonical;
  const liveCanonical = liveOpenRouterPrices.get(canonical);
  if (liveCanonical) return liveCanonical;

  const canonicalMatch = MODEL_LIST_PRICES[canonical];
  if (canonicalMatch) return canonicalMatch;

  // Claude family fallback for future/versioned Claude IDs
  if (canonical.startsWith("claude-")) {
    if (canonical.includes("opus")) return MODEL_LIST_PRICES["claude-opus-5-5"];
    if (canonical.includes("sonnet")) return MODEL_LIST_PRICES["claude-sonnet-5-5"];
    if (canonical.includes("haiku")) return MODEL_LIST_PRICES["claude-haiku-4-5"];
  }

  return null;
}

/**
 * Formats a published per-1M-token rate for the model tooltip rate card.
 * Rounds half-up on the decimal rate (so `0.435` prints `$0.44`, not the binary
 * float's `$0.43`), keeps significant digits for sub-cent rates (`$0.0036`) so
 * they never collapse to `$0.00`, and floors the smallest rate at `<$0.0001`.
 */
export function formatListRatePerM(usdPerM: number): string {
  if (!Number.isFinite(usdPerM) || usdPerM <= 0) return "$0.00";
  const roundTo = (value: number, decimals: number): number => {
    const factor = 10 ** decimals;
    return Math.round((value + Number.EPSILON) * factor) / factor;
  };
  if (usdPerM >= 0.01) return `$${roundTo(usdPerM, 2).toFixed(2)}`;
  const fixed = roundTo(usdPerM, 4).toFixed(4).replace(/0+$/, "");
  if (fixed.endsWith(".") || Number(fixed) === 0) return "<$0.0001";
  return `$${fixed}`;
}

export function getModelContextWindow(modelId: string, provider?: string): number {
  const priced = getModelListPrice(modelId, provider);
  if (priced) return priced.contextWindow;

  const { isOpenCodeGo, effectiveProvider, upstream } = resolveModelContext(modelId, provider);
  const lowerUpstream = upstream.toLowerCase();
  if (isOpenCodeGo) {
    const curatedCtx =
      CURATED_OPENCODE_GO_MODELS[lowerUpstream]?.contextWindow ??
      CURATED_OPENCODE_GO_MODELS[canonicalizeForPricing(lowerUpstream, true)]?.contextWindow;
    if (curatedCtx !== undefined) return curatedCtx;
  }
  const norm = lookupStaticPlaceholder(lowerUpstream)?.id ?? lowerUpstream;
  const strippedCanonical = canonicalizeForPricing(norm, effectiveProvider === "ollama");
  const canonical =
    resolveDeepSeekV41FlashPricingId(strippedCanonical, effectiveProvider) ?? strippedCanonical;

  if (canonical.startsWith("gpt-oss")) {
    return 131_072;
  }
  if (canonical.startsWith("gemma4")) {
    return 262_144;
  }

  if (canonical.startsWith("claude-") || canonical === "claude") {
    return 200_000;
  }
  if (canonical.startsWith("gemini-")) {
    return 1_000_000;
  }
  if (canonical.startsWith("gpt-6")) {
    return 1_050_000;
  }
  if (canonical.startsWith("gpt-5")) {
    return 400_000;
  }
  if (canonical.startsWith("gpt-4.1")) {
    return 1_000_000;
  }
  if (
    canonical === "o3" ||
    canonical.startsWith("o3-") ||
    canonical === "o4-mini" ||
    canonical.startsWith("o4-")
  ) {
    return 200_000;
  }
  if (canonical.startsWith("gpt-4o") || canonical.startsWith("gpt-4")) {
    return 128_000;
  }
  return 1_000_000;
}

export function estimateTokensCost(
  modelId: string,
  usage: TokenUsageInput,
  provider?: string,
): CostBreakdown | null {
  const rate = getModelListPrice(modelId, provider);
  if (!rate) return null;

  const input = safeNonNeg(usage.inputTokens);
  const cached = Math.min(input, safeNonNeg(usage.cachedTokens));
  const cacheWrite = Math.min(Math.max(0, input - cached), Math.max(0, safeNonNeg(usage.cacheWriteTokens ?? 0)));
  const newInput = Math.max(0, input - cached - cacheWrite);
  const output = safeNonNegSum(usage.outputTokens, usage.reasoningTokens ?? 0);

  const cachedReadUsd = (cached / 1_000_000) * rate.cachedPerM;
  const cacheWriteUsd = (cacheWrite / 1_000_000) * (rate.cacheWritePerM ?? rate.inputPerM);
  const newInputUsd = (newInput / 1_000_000) * rate.inputPerM;
  const outputUsd = (output / 1_000_000) * rate.outputPerM;
  const totalUsd = cachedReadUsd + cacheWriteUsd + newInputUsd + outputUsd;
  const cacheSavingsUsd = (cached / 1_000_000) * Math.max(0, rate.inputPerM - rate.cachedPerM);

  return {
    totalUsd,
    cachedReadUsd,
    cacheWriteUsd,
    newInputUsd,
    outputUsd,
    cacheSavingsUsd,
  };
}

export function sessionModelKey(row: Pick<ModelSessionStats, "provider" | "source" | "model">): string {
  return `${row.provider}:${row.source}:${row.model}`;
}

export function usageModelKey(row: Pick<UsageBreakdownRow, "provider" | "source" | "key">): string {
  return `${row.provider}:${row.source ?? ""}:${row.key}`;
}

export function estimateSessionSummary(
  byModel: ReadonlyArray<ModelSessionStats>,
): SessionCostSummary {
  let hasPricedModels = false;
  let totalUsd = 0;
  let cachedReadUsd = 0;
  let cacheWriteUsd = 0;
  let newInputUsd = 0;
  let outputUsd = 0;
  let cacheSavingsUsd = 0;
  const byModelKey = new Map<string, CostBreakdown | null>();

  for (const row of byModel) {
    const cost = estimateTokensCost(
      row.model,
      {
        inputTokens: row.input_tokens,
        cachedTokens: row.cached_tokens,
        cacheWriteTokens: row.cache_write_tokens,
        outputTokens: row.output_tokens,
        reasoningTokens: row.reasoning_tokens,
      },
      row.provider,
    );
    byModelKey.set(sessionModelKey(row), cost);
    if (cost) {
      hasPricedModels = true;
      totalUsd += cost.totalUsd;
      cachedReadUsd += cost.cachedReadUsd;
      cacheWriteUsd += cost.cacheWriteUsd;
      newInputUsd += cost.newInputUsd;
      outputUsd += cost.outputUsd;
      cacheSavingsUsd += cost.cacheSavingsUsd;
    }
  }

  return {
    hasPricedModels,
    totalUsd,
    cachedReadUsd,
    cacheWriteUsd,
    newInputUsd,
    outputUsd,
    cacheSavingsUsd,
    byModelKey,
  };
}

export function estimateUsageSummaryCosts(summary: UsageSummary): UsageCostSummary {
  let hasPricedModels = false;
  let totalUsd = 0;
  let cachedReadUsd = 0;
  let cacheWriteUsd = 0;
  let newInputUsd = 0;
  let outputUsd = 0;
  let cacheSavingsUsd = 0;

  let pricedCachedTokens = 0;
  let pricedCacheWriteTokens = 0;
  let pricedNewInputTokens = 0;
  let pricedOutputTokens = 0;

  const byModelKey = new Map<string, CostBreakdown | null>();
  const byProviderKey = new Map<string, number | null>();
  const byProjectKey = new Map<string, number | null>();

  for (const row of summary.by_model) {
    const rowId = usageModelKey(row);
    const cost = estimateTokensCost(
      row.key,
      {
        inputTokens: row.input_tokens,
        cachedTokens: row.cached_tokens,
        cacheWriteTokens: row.cache_write_tokens,
        outputTokens: row.output_tokens,
        reasoningTokens: row.reasoning_tokens,
      },
      row.provider,
    );
    byModelKey.set(rowId, cost);

    if (cost) {
      hasPricedModels = true;
      totalUsd += cost.totalUsd;
      cachedReadUsd += cost.cachedReadUsd;
      cacheWriteUsd += cost.cacheWriteUsd;
      newInputUsd += cost.newInputUsd;
      outputUsd += cost.outputUsd;
      cacheSavingsUsd += cost.cacheSavingsUsd;

      const input = safeNonNeg(row.input_tokens);
      const cached = Math.min(input, safeNonNeg(row.cached_tokens));
      const cacheWrite = Math.min(Math.max(0, input - cached), Math.max(0, safeNonNeg(row.cache_write_tokens ?? 0)));
      const newIn = Math.max(0, input - cached - cacheWrite);
      const out = safeNonNegSum(row.output_tokens, row.reasoning_tokens);
      pricedCachedTokens += cached;
      pricedCacheWriteTokens += cacheWrite;
      pricedNewInputTokens += newIn;
      pricedOutputTokens += out;

      const prevProv = byProviderKey.get(row.provider);
      byProviderKey.set(row.provider, (prevProv ?? 0) + cost.totalUsd);
    } else if (!byProviderKey.has(row.provider)) {
      byProviderKey.set(row.provider, null);
    }
  }

  for (const row of summary.by_project_models ?? []) {
    const cost = estimateTokensCost(
      row.model,
      {
        inputTokens: row.input_tokens,
        cachedTokens: row.cached_tokens,
        cacheWriteTokens: row.cache_write_tokens,
        outputTokens: row.output_tokens,
        reasoningTokens: row.reasoning_tokens,
      },
      row.provider,
    );
    if (cost) {
      const prevProj = byProjectKey.get(row.project);
      byProjectKey.set(row.project, (prevProj ?? 0) + cost.totalUsd);
    } else if (!byProjectKey.has(row.project)) {
      byProjectKey.set(row.project, null);
    }
  }

  // Derive weighted effective USD-per-token rates for stacked bucket bars
  const effCachedRate = pricedCachedTokens > 0 ? cachedReadUsd / pricedCachedTokens : 0;
  const effCacheWriteRate = pricedCacheWriteTokens > 0 ? cacheWriteUsd / pricedCacheWriteTokens : 0;
  const effNewRate = pricedNewInputTokens > 0 ? newInputUsd / pricedNewInputTokens : 0;
  const effOutRate = pricedOutputTokens > 0 ? outputUsd / pricedOutputTokens : 0;
  const effCacheSavingsRate = pricedCachedTokens > 0 ? cacheSavingsUsd / pricedCachedTokens : 0;

  const bucketCosts = summary.buckets.map((b: UsageBucket): CostBreakdown | null => {
    if (!hasPricedModels) return null;
    const input = safeNonNeg(b.input_tokens);
    const cached = Math.min(input, safeNonNeg(b.cached_tokens));
    const cacheWrite = Math.min(Math.max(0, input - cached), Math.max(0, safeNonNeg(b.cache_write_tokens ?? 0)));
    const newIn = Math.max(0, input - cached - cacheWrite);
    const out = safeNonNegSum(b.output_tokens, b.reasoning_tokens);

    const bCachedUsd = cached * effCachedRate;
    const bCacheWriteUsd = cacheWrite * effCacheWriteRate;
    const bNewUsd = newIn * effNewRate;
    const bOutUsd = out * effOutRate;
    return {
      totalUsd: bCachedUsd + bCacheWriteUsd + bNewUsd + bOutUsd,
      cachedReadUsd: bCachedUsd,
      cacheWriteUsd: bCacheWriteUsd,
      newInputUsd: bNewUsd,
      outputUsd: bOutUsd,
      cacheSavingsUsd: cached * effCacheSavingsRate,
    };
  });

  return {
    hasPricedModels,
    totalUsd,
    cachedReadUsd,
    cacheWriteUsd,
    newInputUsd,
    outputUsd,
    cacheSavingsUsd,
    byModelKey,
    byProviderKey,
    byProjectKey,
    bucketCosts,
  };
}

function findKnownModelDisplayName(
  candidate: string,
  presets: ReadonlyArray<ModelPreset>,
): string | null {
  const curatedOpenRouter = CURATED_OPENROUTER_MODEL_CATALOG.find((m) => m.id === candidate);
  if (curatedOpenRouter) return curatedOpenRouter.displayName;

  const preset = presets.find((p) => normalizeModelId(p.id) === candidate);
  if (preset) return preset.display_name;

  const curated = CURATED_MODEL_CATALOG.find((m) => m.id === candidate);
  if (curated) return curated.displayName;

  const curatedCodex = CURATED_CODEX_MODEL_CATALOG.find((m) => m.id === candidate);
  if (curatedCodex) return curatedCodex.displayName;

  const curatedOllama = CURATED_OLLAMA_MODEL_CATALOG.find((m) => m.id === candidate);
  if (curatedOllama) return curatedOllama.displayName;

  if (candidate === "antigravity-builtin") return "Antigravity Built-in";
  return EXTRA_MODEL_DISPLAY_NAMES[candidate] ?? null;
}

function stripCustomEndpointSuffix(raw: string, endpointName?: string): string {
  const clean = stripPickerProviderSuffix(raw);
  if (!clean || !endpointName) return clean;
  const suffix = ` (${endpointName})`;
  if (clean.toLowerCase().endsWith(suffix.toLowerCase())) {
    return clean.slice(0, -suffix.length).trimEnd();
  }
  if (clean.toLowerCase() === suffix.trimStart().toLowerCase()) {
    return "";
  }
  return clean;
}

export function formatModelLabel(
  modelId: string,
  presets: ReadonlyArray<ModelPreset>,
  displayName?: string | null,
  provider?: string,
): string {
  const { isOpenCodeGo, isOllamaLocal, isCustom, providerFromSlug, effectiveProvider, upstream } =
    resolveModelContext(modelId, provider);
  if (isCustom) {
    const endpointId = effectiveProvider.startsWith("custom:")
      ? effectiveProvider.slice("custom:".length)
      : "";
    const endpointMeta = endpointId ? liveCustomEndpointsMeta.get(endpointId) : undefined;
    const rawUpstream =
      providerFromSlug !== null ? upstream : stripRoutingWrappers(modelId);
    const cleanDisplay = stripCustomEndpointSuffix(displayName ?? "", endpointMeta?.name);
    if (cleanDisplay) return cleanDisplay;
    const manualDisplay =
      endpointMeta?.manualModels.get(rawUpstream) ??
      endpointMeta?.manualModels.get(rawUpstream.toLowerCase());
    if (manualDisplay) {
      const cleanManual = stripCustomEndpointSuffix(manualDisplay, endpointMeta?.name);
      if (cleanManual) return cleanManual;
    }
    return rawUpstream || stripCustomEndpointSuffix(modelId, endpointMeta?.name) || "Unknown model";
  }
  if (isOllamaLocal) {
    const cleanDisplay = stripPickerProviderSuffix(displayName ?? "");
    if (cleanDisplay) return cleanDisplay;
    const liveDisplay = stripPickerProviderSuffix(
      liveOllamaLocalMetadata.get(upstream)?.displayName ??
        liveOllamaLocalMetadata.get(canonicalizeForPricing(upstream, true))?.displayName ??
        "",
    );
    if (liveDisplay) return liveDisplay;
    return upstream || modelId.trim() || "Unknown model";
  }
  if (isOpenCodeGo) {
    const cleanDisplay = stripPickerProviderSuffix(displayName ?? "");
    const rawLabel =
      CURATED_OPENCODE_GO_MODELS[upstream]?.displayName ??
      CURATED_OPENCODE_GO_MODELS[canonicalizeForPricing(upstream, true)]?.displayName ??
      (cleanDisplay || upstream || "Unknown model");
    return stripPickerProviderSuffix(rawLabel) || "Unknown model";
  }
  const norm = upstream;
  const exactKnown = findKnownModelDisplayName(norm, presets);
  if (exactKnown) {
    const clean = stripPickerProviderSuffix(exactKnown);
    if (clean) return clean;
  }

  const strippedCanonical = canonicalizeForPricing(norm, effectiveProvider === "ollama");
  const canonical =
    resolveDeepSeekV41FlashPricingId(strippedCanonical, effectiveProvider) ?? strippedCanonical;
  if (canonical !== norm) {
    const canonicalKnown = findKnownModelDisplayName(canonical, presets);
    if (canonicalKnown) {
      const clean = stripPickerProviderSuffix(canonicalKnown);
      if (clean) return clean;
    }
  }

  const staticEntry = lookupStaticPlaceholder(norm);
  if (staticEntry) {
    const clean = stripPickerProviderSuffix(
      findKnownModelDisplayName(staticEntry.id, presets) ?? staticEntry.displayName,
    );
    if (clean) return clean;
  }

  const trimmedDisplay = stripPickerProviderSuffix(displayName ?? "");
  if (trimmedDisplay) return trimmedDisplay;

  return stripPickerProviderSuffix(modelId) || "Unknown model";
}

export function formatProviderBadge(provider: string, source: string | null): string {
  const p = provider.trim().toLowerCase();
  const s = (source ?? "").trim().toLowerCase();
  if (isBuiltinProvider(p, s)) return "Antigravity";
  if (p === "gemini" && s === "direct") return "AI Studio (Direct)";
  if (p === "gemini") return "AI Studio";
  if (p === "openai-codex" || p === "codex") return "OpenAI Codex";
  if (p === "ollama") return "Ollama";
  if (p === "ollama-local") return "Ollama Local";
  if (p === "openrouter") return "OpenRouter";
  if (p === "opencode-go") return "OpenCode Go";
  if (p === "custom" || p.startsWith("custom:")) {
    const endpointId = p.startsWith("custom:") ? p.slice("custom:".length) : "";
    return (endpointId && liveCustomEndpointsMeta.get(endpointId)?.name) || "Custom";
  }
  if (!p) return "Antigravity";
  return p.charAt(0).toUpperCase() + p.slice(1);
}

export function isBuiltinProvider(provider: string, source: string | null): boolean {
  const p = provider.trim().toLowerCase();
  const s = (source ?? "").trim().toLowerCase();
  return (
    s === "builtin" ||
    p === "antigravity" ||
    p === "vertex_claude" ||
    p === "vertex_openai"
  );
}

export function formatProviderFullName(provider: string, source?: string | null): string {
  const p = provider.trim().toLowerCase();
  const s = (source ?? "").trim().toLowerCase();
  if (isBuiltinProvider(p, s)) return "Antigravity";
  if (p === "gemini" && s === "direct") return "Google AI Studio (Direct)";
  if (p === "gemini") return "Google AI Studio";
  if (p === "openai-codex" || p === "codex") return "OpenAI Codex";
  if (p === "ollama") return "Ollama Cloud";
  if (p === "ollama-local") return "Ollama Local";
  if (p === "openrouter") return "OpenRouter";
  if (p === "opencode-go") return "OpenCode Go";
  if (p === "custom" || p.startsWith("custom:")) {
    const endpointId = p.startsWith("custom:") ? p.slice("custom:".length) : "";
    return (endpointId && liveCustomEndpointsMeta.get(endpointId)?.name) || "Custom";
  }
  if (!p) return "Antigravity";
  return p.charAt(0).toUpperCase() + p.slice(1);
}
