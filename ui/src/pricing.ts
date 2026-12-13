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
  ModelPreset,
  ModelSessionStats,
  OpenRouterModelInfo,
  UsageBreakdownRow,
  UsageBucket,
  UsageSummary,
} from "./types.ts";

export interface ModelListPrice {
  inputPerM: number;
  cachedPerM: number;
  outputPerM: number;
  contextWindow: number;
}

export interface TokenUsageInput {
  inputTokens: number;
  cachedTokens: number;
  outputTokens: number;
  reasoningTokens?: number;
}

export interface CostBreakdown {
  totalUsd: number;
  cachedReadUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
}

export interface SessionCostSummary {
  hasPricedModels: boolean;
  totalUsd: number;
  cachedReadUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
  byModelKey: Map<string, CostBreakdown | null>;
}

export interface UsageCostSummary {
  hasPricedModels: boolean;
  totalUsd: number;
  cachedReadUsd: number;
  newInputUsd: number;
  outputUsd: number;
  cacheSavingsUsd: number;
  byModelKey: Map<string, CostBreakdown | null>;
  byProviderKey: Map<string, number | null>;
  byProjectKey: Map<string, number | null>;
  bucketCosts: Array<CostBreakdown | null>;
}

/**
 * Official list prices (USD per 1M tokens) for Gemini Developer API, Vertex Gemini,
 * Vertex Claude, Vertex OpenAI, and Ollama Cloud (https://ollama.com/pricing) models.
 * Spend figures (a token count multiplied by these rates) are prefixed with
 * approximately and labeled "est. list price"; the model tooltip rate card shows the
 * published rates themselves and is labeled "list price".
 */
export const MODEL_LIST_PRICES: Readonly<Record<string, ModelListPrice>> = {
  // Gemini Developer API & Vertex Gemini (1M context window)
  "gemini-4-carbon": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "gemini-4-neon": {
    inputPerM: 3.0,
    cachedPerM: 0.15,
    outputPerM: 15.0,
    contextWindow: 1_000_000,
  },
  "gemini-4-hydrogen": {
    inputPerM: 1.5,
    cachedPerM: 0.075,
    outputPerM: 7.5,
    contextWindow: 1_000_000,
  },
  "gemini-4-argon": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.8-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 12.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.8-flash": {
    // Introductory rate through Dec 31, 2026 (standard $1.50 / $0.15 / $7.50 starting Jan 1, 2027)
    inputPerM: 0.75,
    cachedPerM: 0.075,
    outputPerM: 3.75,
    contextWindow: 1_000_000,
  },
  "gemini-3.1-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 12.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.1-flash": {
    inputPerM: 0.5,
    cachedPerM: 0.05,
    outputPerM: 3.0,
    contextWindow: 1_000_000,
  },
  "gemini-2.5-pro": {
    inputPerM: 1.25,
    cachedPerM: 0.125,
    outputPerM: 10.0,
    contextWindow: 1_000_000,
  },
  "gemini-2.5-flash": {
    inputPerM: 0.3,
    cachedPerM: 0.03,
    outputPerM: 2.5,
    contextWindow: 1_000_000,
  },

  // Vertex Claude (200K context window)
  "claude-opus-5-5": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-5-5": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 200_000,
  },
  "claude-opus-4-6": {
    inputPerM: 5.0,
    cachedPerM: 0.5,
    outputPerM: 25.0,
    contextWindow: 200_000,
  },
  "claude-opus-4-5": {
    inputPerM: 5.0,
    cachedPerM: 0.5,
    outputPerM: 25.0,
    contextWindow: 200_000,
  },
  "claude-opus-4": {
    inputPerM: 15.0,
    cachedPerM: 1.5,
    outputPerM: 75.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4-6": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4-5": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-haiku-4-5": {
    inputPerM: 1.0,
    cachedPerM: 0.1,
    outputPerM: 5.0,
    contextWindow: 200_000,
  },
  "claude-3-5-haiku": {
    inputPerM: 0.8,
    cachedPerM: 0.08,
    outputPerM: 4.0,
    contextWindow: 200_000,
  },

  // OpenAI & Vertex OpenAI
  "gpt-6.3-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.2-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.2-sol": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.1-terra": {
    inputPerM: 1.0,
    cachedPerM: 0.05,
    outputPerM: 5.0,
    contextWindow: 1_050_000,
  },
  "gpt-6-luna": {
    inputPerM: 0.1,
    cachedPerM: 0.01,
    outputPerM: 0.5,
    contextWindow: 1_050_000,
  },
  "gpt-5.4": {
    inputPerM: 2.5,
    cachedPerM: 0.25,
    outputPerM: 15.0,
    contextWindow: 1_050_000,
  },
  "gpt-5.3-codex": {
    inputPerM: 1.75,
    cachedPerM: 0.175,
    outputPerM: 14.0,
    contextWindow: 400_000,
  },
  "gpt-5": {
    inputPerM: 1.25,
    cachedPerM: 0.125,
    outputPerM: 10.0,
    contextWindow: 400_000,
  },
  "gpt-4.1": {
    inputPerM: 2.0,
    cachedPerM: 0.5,
    outputPerM: 8.0,
    contextWindow: 1_000_000,
  },
  "gpt-4o": {
    inputPerM: 2.5,
    cachedPerM: 1.25,
    outputPerM: 10.0,
    contextWindow: 128_000,
  },
  o3: {
    inputPerM: 2.0,
    cachedPerM: 0.5,
    outputPerM: 8.0,
    contextWindow: 200_000,
  },
  "o4-mini": {
    inputPerM: 1.1,
    cachedPerM: 0.275,
    outputPerM: 4.4,
    contextWindow: 200_000,
  },

  // Ollama Cloud (https://ollama.com/pricing standard published list rates)
  "kimi-k3.1-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 10.0,
    contextWindow: 1_048_576,
  },
  "glm-5.3": {
    inputPerM: 1.4,
    cachedPerM: 0.26,
    outputPerM: 4.4,
    contextWindow: 1_048_576,
  },
  "deepseek-v4-pro:0813": {
    inputPerM: 1.32,
    cachedPerM: 0.044,
    outputPerM: 3.96,
    contextWindow: 1_048_576,
  },
  hy4: {
    inputPerM: 0.834,
    cachedPerM: 0.042,
    outputPerM: 2.501,
    contextWindow: 1_048_576,
  },
  "muse-spark-open": {
    inputPerM: 1.25,
    cachedPerM: 0.15,
    outputPerM: 4.25,
    contextWindow: 1_048_576,
  },
  "mimo-v2.6-pro": {
    inputPerM: 0.435,
    cachedPerM: 0.0036,
    outputPerM: 0.87,
    contextWindow: 1_048_576,
  },
  "mistral-large-4": {
    inputPerM: 0.7,
    cachedPerM: 0.07,
    outputPerM: 2.1,
    contextWindow: 1_048_576,
  },
  "deepseek-v4.1-flash:1017": {
    inputPerM: 0.3,
    cachedPerM: 0.006,
    outputPerM: 1.2,
    contextWindow: 1_048_576,
  },
  "glm-5.3-flash": {
    inputPerM: 0.15,
    cachedPerM: 0.03,
    outputPerM: 0.5,
    contextWindow: 1_048_576,
  },
  "minimax-m3.1-flash": {
    inputPerM: 0.15,
    cachedPerM: 0.015,
    outputPerM: 0.6,
    contextWindow: 1_000_000,
  },
  "gemma4:31b": {
    inputPerM: 0.14,
    cachedPerM: 0.05,
    outputPerM: 0.4,
    contextWindow: 262_144,
  },
  "gpt-oss:120b": {
    inputPerM: 0.15,
    cachedPerM: 0.014,
    outputPerM: 0.6,
    contextWindow: 131_072,
  },

  // OpenRouter curated models (overridden by live /api/v1/models rates when loaded)
  "anthropic/claude-opus-5.5": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "anthropic/claude-sonnet-5.5": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 1_000_000,
  },
  "openai/gpt-6.3-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "openai/gpt-6.2-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "google/gemini-4-neon": {
    inputPerM: 3.0,
    cachedPerM: 0.15,
    outputPerM: 15.0,
    contextWindow: 1_048_576,
  },
  "moonshotai/kimi-k3.1-pro": {
    inputPerM: 0.25,
    cachedPerM: 0.025,
    outputPerM: 8.1,
    contextWindow: 1_048_576,
  },
  "deepseek/deepseek-v4.1-flash": {
    inputPerM: 0.05,
    cachedPerM: 0.005,
    outputPerM: 0.48,
    contextWindow: 1_048_576,
  },
  "z-ai/glm-5.4": {
    inputPerM: 1.4,
    cachedPerM: 0.26,
    outputPerM: 4.4,
    contextWindow: 1_048_576,
  },
  "qwen/qwen4-max": {
    inputPerM: 1.42,
    cachedPerM: 0.142,
    outputPerM: 4.27,
    contextWindow: 1_000_000,
  },
};

const OPENCODE_GO_LIST_PRICES: Readonly<Record<string, ModelListPrice>> = {
  "deepseek-v4.1-flash": { inputPerM: 0.15, cachedPerM: 0.003, outputPerM: 0.6, contextWindow: 1_000_000 },
  "deepseek-v4-pro": { inputPerM: 0.66, cachedPerM: 0.022, outputPerM: 1.98, contextWindow: 1_000_000 },
  "glm-5.4": { inputPerM: 1.4, cachedPerM: 0.26, outputPerM: 4.4, contextWindow: 1_000_000 },
  "glm-5.3": { inputPerM: 1.4, cachedPerM: 0.26, outputPerM: 4.4, contextWindow: 1_000_000 },
  "glm-5.3-flash": { inputPerM: 0.15, cachedPerM: 0.03, outputPerM: 0.5, contextWindow: 1_000_000 },
  "grok-4.7": { inputPerM: 2.0, cachedPerM: 0.5, outputPerM: 6.0, contextWindow: 500_000 },
  "gpt-6-luna": { inputPerM: 0.1, cachedPerM: 0.01, outputPerM: 0.5, contextWindow: 1_050_000 },
  "gpt-5.6-luna": { inputPerM: 0.2, cachedPerM: 0.02, outputPerM: 1.2, contextWindow: 1_050_000 },
  "kimi-k3.1-pro": { inputPerM: 2.0, cachedPerM: 0.2, outputPerM: 10.0, contextWindow: 1_048_576 },
  "kimi-k3": { inputPerM: 3.0, cachedPerM: 0.3, outputPerM: 15.0, contextWindow: 1_048_576 },
  "mimo-v2.6-pro": { inputPerM: 0.435, cachedPerM: 0.003625, outputPerM: 0.87, contextWindow: 1_048_576 },
  "mimo-v2.6-flash": { inputPerM: 0.14, cachedPerM: 0.0028, outputPerM: 0.28, contextWindow: 1_048_576 },
  "minimax-m4": { inputPerM: 0.8, cachedPerM: 0.05, outputPerM: 3.1, contextWindow: 1_000_000 },
  "minimax-m3.1-flash": { inputPerM: 0.15, cachedPerM: 0.015, outputPerM: 0.6, contextWindow: 1_000_000 },
  "hy4": { inputPerM: 0.834, cachedPerM: 0.042, outputPerM: 2.501, contextWindow: 1_048_576 },
  "hy4-flash": { inputPerM: 0.07, cachedPerM: 0.003, outputPerM: 0.281, contextWindow: 1_048_576 },
  "longcat-2.5": { inputPerM: 0.3, cachedPerM: 0.006, outputPerM: 1.2, contextWindow: 1_000_000 },
  "step-5": { inputPerM: 1.0, cachedPerM: 0.1, outputPerM: 2.7, contextWindow: 1_000_000 },
  "muse-spark-1.3-contributor": { inputPerM: 0.1, cachedPerM: 0.002, outputPerM: 0.2, contextWindow: 1_048_576 },
  "muse-spark-1.2-contributor": { inputPerM: 0.1, cachedPerM: 0.002, outputPerM: 0.2, contextWindow: 1_048_576 },
  "muse-ember-1.1-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 1_048_576 },
  "subq-savant-1.4-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 4_194_304 },
  "iceman-contributor-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 262_144 },
  "beam-contributor": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 1_048_576 },
};

const liveOpenCodeGoPrices = new Map<string, ModelListPrice>();
let liveOpenCodeGoPriceRevision = 0;

export function setLiveOpenCodeGoModelPrices(
  models: ReadonlyArray<{
    id: string;
    context_window?: number;
    input_per_m?: number;
    cached_per_m?: number;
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
    const contextWindow =
      model.context_window != null && Number.isFinite(model.context_window) && model.context_window > 0
        ? model.context_window
        : (CURATED_OPENCODE_GO_MODELS[id]?.contextWindow ?? 200_000);
    next.set(id, { inputPerM, cachedPerM, outputPerM, contextWindow });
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

const STATIC_PLACEHOLDER_MAP: Readonly<
  Record<number, { id: string; displayName: string }>
> = {
  // Gemini 4 Hydrogen
  432: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  433: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  434: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  525: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  526: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  527: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  528: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  529: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  530: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  531: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  669: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  // Gemini 4 Neon
  465: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  466: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  467: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  468: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  532: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  533: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  534: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  535: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  536: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  // Gemini 4 Carbon
  427: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  437: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  438: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  // Gemini 4 Argon
  417: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  418: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  419: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  420: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  421: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  670: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  // Gemini 3.8 Flash
  318: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  319: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  320: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  322: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  // Claude Opus 5.5 / Sonnet 5.5
  400: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  401: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  402: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  403: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  404: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  405: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  // Gemini 2.5 Flash & Orchestrators
  50: { id: "gemini-2.5-flash", displayName: "Gemini 2.5 Flash" },
  198: { id: "gemini-2.5-flash", displayName: "Gemini 2.5 Flash" },
  537: { id: "gemini-pro-orchestrator-neon", displayName: "Orchestrator (Neon)" },
  667: { id: "gemini-pro-orchestrator", displayName: "Orchestrator (Carbon)" },
  668: { id: "gemini-pro-orchestrator", displayName: "Orchestrator (Carbon)" },
  681: { id: "gemini-pro-orchestrator-argon", displayName: "Orchestrator (Argon)" },
};

const EXTRA_MODEL_DISPLAY_NAMES: Readonly<Record<string, string>> = {
  "claude-opus-5-5": "Claude Opus 5.5",
  "claude-sonnet-5-5": "Claude Sonnet 5.5",
  "gpt-6.2-astra": "GPT-6.2 Astra",
  "gemini-2.5-flash": "Gemini 2.5 Flash",
  "gemini-pro-orchestrator": "Orchestrator (Carbon)",
  "gemini-pro-orchestrator-neon": "Orchestrator (Neon)",
  "gemini-pro-orchestrator-argon": "Orchestrator (Argon)",
};

function lookupStaticPlaceholder(norm: string): { id: string; displayName: string } | null {
  const m = /^(?:model_placeholder_m)?(\d+)$/i.exec(norm.trim());
  if (!m) return null;
  const num = Number.parseInt(m[1], 10);
  return STATIC_PLACEHOLDER_MAP[num] ?? null;
}

const ROUTING_WIRE_PREFIXES: ReadonlyArray<readonly [string, string]> = [
  ["gemini--", "gemini"],
  ["codex--", "openai-codex"],
  ["ollama--", "ollama"],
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
        const eff = rest.slice(i + 2);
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

function unwrapRoutingSlug(modelId: string): {
  providerFromSlug: string | null;
  upstream: string;
} {
  const norm = modelId
    .trim()
    .replace(/^gemini-api:\/\//i, "")
    .replace(/^companion\//i, "")
    .replace(/^models\//i, "")
    .toLowerCase();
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
  return unwrapRoutingSlug(modelId).upstream;
}

/** Bare upstream ID of a namespaced OpenCode Go model (`ocgo-<id>`), else `null`. */
function openCodeGoUpstreamId(norm: string): string | null {
  return norm.startsWith(OPENCODE_GO_MODEL_PREFIX) && norm.length > OPENCODE_GO_MODEL_PREFIX.length
    ? norm.slice(OPENCODE_GO_MODEL_PREFIX.length)
    : null;
}

function resolveModelContext(
  modelId: string,
  provider?: string,
): { isOpenCodeGo: boolean; upstream: string } {
  const { providerFromSlug, upstream: slugUpstream } = unwrapRoutingSlug(modelId);
  const normProvider = provider?.trim().toLowerCase() ?? "";
  const legacyOcgo = openCodeGoUpstreamId(slugUpstream);
  const isOpenCodeGo =
    normProvider === "opencode-go" ||
    providerFromSlug === "opencode-go" ||
    legacyOcgo !== null;
  return {
    isOpenCodeGo,
    upstream: isOpenCodeGo ? (legacyOcgo ?? slugUpstream) : slugUpstream,
  };
}

const CURATED_BOOL_OLLAMA_IDS: ReadonlySet<string> = new Set([
  "hy4",
  "mimo-v2.6-pro",
  "gemma4:31b",
]);

function canonicalizeForPricing(norm: string): string {
  let s = norm.replace(/@\d{8}$/, "");
  const boolOllama = /^(.+)-(?:on|off)$/.exec(s);
  if (boolOllama && CURATED_BOOL_OLLAMA_IDS.has(boolOllama[1])) {
    return boolOllama[1];
  }
  s = s.replace(/-(?:low|medium|high|max|xhigh)$/, "");
  s = s.replace(/-tiered$/, "");
  s = s.replace(/-(?:\d{8}|\d{4}-\d{2}-\d{2})$/, "");
  s = s.replace(/-(?:preview|latest|thinking)$/, "");
  return s;
}

export function getModelListPrice(modelId: string, provider?: string): ModelListPrice | null {
  const { isOpenCodeGo, upstream } = resolveModelContext(modelId, provider);
  if (!upstream) return null;
  if (isOpenCodeGo) {
    const liveExact = liveOpenCodeGoPrices.get(upstream);
    if (liveExact) return liveExact;
    const exact = OPENCODE_GO_LIST_PRICES[upstream];
    if (exact) return exact;
    const canonical = canonicalizeForPricing(upstream);
    const liveCanonical = liveOpenCodeGoPrices.get(canonical);
    if (liveCanonical) return liveCanonical;
    const canonicalMatch = OPENCODE_GO_LIST_PRICES[canonical];
    if (canonicalMatch) return canonicalMatch;
  }
  const norm = lookupStaticPlaceholder(upstream)?.id ?? upstream;

  const liveExact = liveOpenRouterPrices.get(norm);
  if (liveExact) return liveExact;

  const exact = MODEL_LIST_PRICES[norm];
  if (exact) return exact;

  const canonical = canonicalizeForPricing(norm);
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

  const { isOpenCodeGo, upstream } = resolveModelContext(modelId, provider);
  if (isOpenCodeGo) {
    const curatedCtx = CURATED_OPENCODE_GO_MODELS[upstream]?.contextWindow;
    if (curatedCtx !== undefined) return curatedCtx;
  }
  const norm = lookupStaticPlaceholder(upstream)?.id ?? upstream;
  const canonical = canonicalizeForPricing(norm);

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
  const newInput = Math.max(0, input - cached);
  const output = safeNonNegSum(usage.outputTokens, usage.reasoningTokens ?? 0);

  const cachedReadUsd = (cached / 1_000_000) * rate.cachedPerM;
  const newInputUsd = (newInput / 1_000_000) * rate.inputPerM;
  const outputUsd = (output / 1_000_000) * rate.outputPerM;
  const totalUsd = cachedReadUsd + newInputUsd + outputUsd;
  const cacheSavingsUsd = (cached / 1_000_000) * Math.max(0, rate.inputPerM - rate.cachedPerM);

  return {
    totalUsd,
    cachedReadUsd,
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
      newInputUsd += cost.newInputUsd;
      outputUsd += cost.outputUsd;
      cacheSavingsUsd += cost.cacheSavingsUsd;
    }
  }

  return {
    hasPricedModels,
    totalUsd,
    cachedReadUsd,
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
  let newInputUsd = 0;
  let outputUsd = 0;
  let cacheSavingsUsd = 0;

  let pricedCachedTokens = 0;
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
      newInputUsd += cost.newInputUsd;
      outputUsd += cost.outputUsd;
      cacheSavingsUsd += cost.cacheSavingsUsd;

      const input = safeNonNeg(row.input_tokens);
      const cached = Math.min(input, safeNonNeg(row.cached_tokens));
      const newIn = Math.max(0, input - cached);
      const out = safeNonNegSum(row.output_tokens, row.reasoning_tokens);
      pricedCachedTokens += cached;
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
  const effNewRate = pricedNewInputTokens > 0 ? newInputUsd / pricedNewInputTokens : 0;
  const effOutRate = pricedOutputTokens > 0 ? outputUsd / pricedOutputTokens : 0;
  const effCacheSavingsRate = pricedCachedTokens > 0 ? cacheSavingsUsd / pricedCachedTokens : 0;

  const bucketCosts = summary.buckets.map((b: UsageBucket): CostBreakdown | null => {
    if (!hasPricedModels) return null;
    const input = safeNonNeg(b.input_tokens);
    const cached = Math.min(input, safeNonNeg(b.cached_tokens));
    const newIn = Math.max(0, input - cached);
    const out = safeNonNegSum(b.output_tokens, b.reasoning_tokens);

    const bCachedUsd = cached * effCachedRate;
    const bNewUsd = newIn * effNewRate;
    const bOutUsd = out * effOutRate;
    return {
      totalUsd: bCachedUsd + bNewUsd + bOutUsd,
      cachedReadUsd: bCachedUsd,
      newInputUsd: bNewUsd,
      outputUsd: bOutUsd,
      cacheSavingsUsd: cached * effCacheSavingsRate,
    };
  });

  return {
    hasPricedModels,
    totalUsd,
    cachedReadUsd,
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

export function formatModelLabel(
  modelId: string,
  presets: ReadonlyArray<ModelPreset>,
  displayName?: string | null,
  provider?: string,
): string {
  const { isOpenCodeGo, upstream } = resolveModelContext(modelId, provider);
  if (isOpenCodeGo) {
    return (
      CURATED_OPENCODE_GO_MODELS[upstream]?.displayName ??
      ((displayName ?? "").trim() || upstream || "Unknown model")
    );
  }
  const norm = upstream;
  const exactKnown = findKnownModelDisplayName(norm, presets);
  if (exactKnown) return exactKnown;

  const canonical = canonicalizeForPricing(norm);
  if (canonical !== norm) {
    const canonicalKnown = findKnownModelDisplayName(canonical, presets);
    if (canonicalKnown) return canonicalKnown;
  }

  const staticEntry = lookupStaticPlaceholder(norm);
  if (staticEntry) {
    return findKnownModelDisplayName(staticEntry.id, presets) ?? staticEntry.displayName;
  }

  const trimmedDisplay = (displayName ?? "").trim();
  if (trimmedDisplay) return trimmedDisplay;

  return modelId.trim() || "Unknown model";
}

export function formatProviderBadge(provider: string, source: string | null): string {
  const p = provider.trim().toLowerCase();
  const s = (source ?? "").trim().toLowerCase();
  if (isBuiltinProvider(p, s)) return "Antigravity";
  if (p === "gemini" && s === "direct") return "AI Studio (Direct)";
  if (p === "gemini") return "AI Studio";
  if (p === "openai-codex" || p === "codex") return "OpenAI Codex";
  if (p === "ollama") return "Ollama";
  if (p === "openrouter") return "OpenRouter";
  if (p === "opencode-go") return "OpenCode Go";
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
  if (p === "openrouter") return "OpenRouter";
  if (p === "opencode-go") return "OpenCode Go";
  if (!p) return "Antigravity";
  return p.charAt(0).toUpperCase() + p.slice(1);
}
