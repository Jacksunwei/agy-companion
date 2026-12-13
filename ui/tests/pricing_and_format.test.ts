import assert from "node:assert/strict";
import fs from "node:fs";
import { describe, it } from "node:test";
import {
  formatAccountPlanSummary,
  formatBarUsd,
  formatCompactTokens,
  formatLatencyMs,
  formatMb,
  formatRamMb,
  formatResolvedPlanLabel,
  formatShortDateUtc,
  formatTimeHHMM,
  formatUsd,
  formatUsdCompact,
  formatUsdTerm,
  quitReopenCapitalized,
  quitReopenSentence,
} from "../src/dom.ts";
import {
  MODEL_LIST_PRICES,
  estimateSessionSummary,
  estimateTokensCost,
  estimateUsageSummaryCosts,
  formatListRatePerM,
  formatModelLabel,
  formatProviderBadge,
  formatProviderFullName,
  getLiveOpenCodeGoPriceRevision,
  getLiveOpenRouterPriceRevision,
  getModelContextWindow,
  getModelListPrice,
  isBuiltinProvider,
  resetLiveOpenCodeGoModelPrices,
  sessionModelKey,
  setLiveOpenCodeGoModelPrices,
  setLiveOpenRouterModelPrices,
  usageModelKey,
} from "../src/pricing.ts";
import { CURATED_OPENCODE_GO_MODELS, DEFAULT_MODEL_PRESETS } from "../src/catalogs.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import { type OpenRouterModelInfo, type UsageSummary } from "../src/types.ts";
import { parseUsageSummary } from "../src/usage_decoders.ts";

function loadFixture(name: string): unknown {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as unknown;
}

describe("pricing.ts list prices, token cost math & rollups", () => {
  it("resolves Gemini, Vertex Claude, and Vertex OpenAI models with suffix stripping, family fallback, and accurate context windows", () => {
    const geminiIds = [
      "gemini-4-carbon",
      "gemini-4-neon",
      "gemini-4-hydrogen",
      "gemini-4-argon",
      "gemini-3.8-pro",
      "gemini-3.8-flash",
      "gemini-3.1-pro",
      "gemini-3.1-flash",
      "gemini-2.5-pro",
      "gemini-2.5-flash",
    ];
    for (const id of geminiIds) {
      const rate = getModelListPrice(id);
      assert.ok(rate !== null, `expected list price for ${id}`);
      assert.equal(rate.contextWindow, 1_000_000);
      assert.equal(getModelContextWindow(id), 1_000_000);
    }

    const claudeIds = [
      "claude-opus-5-5",
      "claude-sonnet-5-5",
      "claude-opus-4-6",
      "claude-opus-4-5",
      "claude-opus-4",
      "claude-sonnet-4-6",
      "claude-sonnet-4-5",
      "claude-sonnet-4",
      "claude-haiku-4-5",
      "claude-3-5-haiku",
    ];
    for (const id of claudeIds) {
      const rate = getModelListPrice(id);
      assert.ok(rate !== null, `expected list price for ${id}`);
      assert.equal(rate.contextWindow, 200_000);
      assert.equal(getModelContextWindow(id), 200_000);
    }
    assert.equal(MODEL_LIST_PRICES["gemini-3.8-flash"].inputPerM, 0.75);
    assert.equal(MODEL_LIST_PRICES["gemini-3.8-flash"].cachedPerM, 0.075);
    assert.equal(MODEL_LIST_PRICES["gemini-3.8-flash"].outputPerM, 3.75);
    assert.equal(MODEL_LIST_PRICES["claude-opus-5-5"].inputPerM, 4.0);
    assert.equal(MODEL_LIST_PRICES["claude-opus-5-5"].cachedPerM, 0.2);
    assert.equal(MODEL_LIST_PRICES["claude-opus-5-5"].outputPerM, 20.0);
    assert.equal(MODEL_LIST_PRICES["claude-sonnet-5-5"].inputPerM, 2.0);
    assert.equal(MODEL_LIST_PRICES["claude-sonnet-5-5"].cachedPerM, 0.1);
    assert.equal(MODEL_LIST_PRICES["claude-sonnet-5-5"].outputPerM, 10.0);
    assert.equal(MODEL_LIST_PRICES["claude-opus-4-6"].inputPerM, 5.0);
    assert.equal(MODEL_LIST_PRICES["claude-opus-4-6"].cachedPerM, 0.5);
    assert.equal(MODEL_LIST_PRICES["claude-opus-4-6"].outputPerM, 25.0);
    assert.equal(MODEL_LIST_PRICES["claude-opus-4"].inputPerM, 15.0);
    assert.equal(MODEL_LIST_PRICES["claude-sonnet-4-6"].inputPerM, 3.0);
    assert.equal(MODEL_LIST_PRICES["claude-haiku-4-5"].inputPerM, 1.0);

    const openaiExpectedCtx: ReadonlyArray<[string, number]> = [
      ["gpt-6.3-astra", 1_050_000],
      ["gpt-6.2-astra", 1_050_000],
      ["gpt-6.2-sol", 1_050_000],
      ["gpt-6.1-terra", 1_050_000],
      ["gpt-6-luna", 1_050_000],
      ["gpt-5.4", 1_050_000],
      ["gpt-5.3-codex", 400_000],
      ["gpt-5", 400_000],
      ["gpt-4.1", 1_000_000],
      ["gpt-4o", 128_000],
      ["o3", 200_000],
      ["o4-mini", 200_000],
    ];
    for (const [id, ctx] of openaiExpectedCtx) {
      const rate = getModelListPrice(id);
      assert.ok(rate !== null, `expected list price for ${id}`);
      assert.equal(rate.contextWindow, ctx);
      assert.equal(getModelContextWindow(id), ctx);
    }
    assert.equal(MODEL_LIST_PRICES["gpt-6.3-astra"].inputPerM, 8.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.3-astra"].cachedPerM, 0.4);
    assert.equal(MODEL_LIST_PRICES["gpt-6.3-astra"].outputPerM, 40.0);
    assert.deepEqual(getModelListPrice("openai/gpt-6.3-astra"), {
      inputPerM: 8.0,
      cachedPerM: 0.4,
      outputPerM: 40.0,
      contextWindow: 1_050_000,
    });
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-astra"].inputPerM, 8.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-astra"].cachedPerM, 0.4);
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-astra"].outputPerM, 40.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-sol"].inputPerM, 2.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-sol"].cachedPerM, 0.1);
    assert.equal(MODEL_LIST_PRICES["gpt-6.2-sol"].outputPerM, 10.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.1-terra"].inputPerM, 1.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6.1-terra"].cachedPerM, 0.05);
    assert.equal(MODEL_LIST_PRICES["gpt-6.1-terra"].outputPerM, 5.0);
    assert.equal(MODEL_LIST_PRICES["gpt-6-luna"].inputPerM, 0.1);
    assert.equal(MODEL_LIST_PRICES["gpt-6-luna"].cachedPerM, 0.01);
    assert.equal(MODEL_LIST_PRICES["gpt-6-luna"].outputPerM, 0.5);

    // Prefix, case, effort-suffix (-low/-medium/-high/-max), date-stamp & preview normalization
    assert.deepEqual(
      getModelListPrice("  MODELS/Gemini-4-Carbon  "),
      MODEL_LIST_PRICES["gemini-4-carbon"],
    );
    assert.deepEqual(
      getModelListPrice("companion/gemini-3.8-pro-high"),
      MODEL_LIST_PRICES["gemini-3.8-pro"],
    );
    assert.deepEqual(
      getModelListPrice("gemini-3.1-pro-preview"),
      MODEL_LIST_PRICES["gemini-3.1-pro"],
    );
    assert.deepEqual(
      getModelListPrice("claude-sonnet-4-6-medium"),
      MODEL_LIST_PRICES["claude-sonnet-4-6"],
    );
    assert.deepEqual(
      getModelListPrice("claude-sonnet-4-5@20250929"),
      MODEL_LIST_PRICES["claude-sonnet-4-5"],
    );
    assert.deepEqual(
      getModelListPrice("claude-opus-4-6-max"),
      MODEL_LIST_PRICES["claude-opus-4-6"],
    );
    assert.deepEqual(
      getModelListPrice("gpt-5.3-codex-high"),
      MODEL_LIST_PRICES["gpt-5.3-codex"],
    );
    assert.deepEqual(
      getModelListPrice("o4-mini-low"),
      MODEL_LIST_PRICES["o4-mini"],
    );

    // Claude 5.5 exact match & family fallback for future/versioned IDs (always 200K, never 1M)
    assert.deepEqual(
      getModelListPrice("claude-opus-5-5-high"),
      MODEL_LIST_PRICES["claude-opus-5-5"],
    );
    assert.equal(getModelContextWindow("claude-opus-5-5-high"), 200_000);
    assert.deepEqual(
      getModelListPrice("MODEL_PLACEHOLDER_M400"),
      MODEL_LIST_PRICES["claude-opus-5-5"],
    );
    assert.deepEqual(
      getModelListPrice("MODEL_PLACEHOLDER_M403"),
      MODEL_LIST_PRICES["claude-sonnet-5-5"],
    );
    assert.deepEqual(
      getModelListPrice("claude-opus-6-0"),
      MODEL_LIST_PRICES["claude-opus-5-5"],
    );
    assert.deepEqual(
      getModelListPrice("claude-sonnet-5-0"),
      MODEL_LIST_PRICES["claude-sonnet-5-5"],
    );
    assert.deepEqual(
      getModelListPrice("claude-haiku-5-0-low"),
      MODEL_LIST_PRICES["claude-haiku-4-5"],
    );
    assert.equal(getModelListPrice("claude-future-unknown"), null);
    assert.equal(getModelContextWindow("claude-future-unknown"), 200_000);

    // Non-Claude context window fallbacks & unpriced models
    assert.equal(getModelContextWindow("gemini-5-future-pro"), 1_000_000);
    assert.equal(getModelContextWindow("gpt-6.9-preview"), 1_050_000);
    assert.equal(getModelContextWindow("gpt-5.9-preview"), 400_000);
    assert.equal(getModelContextWindow("gpt-4.1-mini"), 1_000_000);
    assert.equal(getModelContextWindow("o3-pro"), 200_000);
    assert.equal(getModelContextWindow("o4-mini-high"), 200_000);
    assert.equal(getModelContextWindow("gpt-4o-mini"), 128_000);
    assert.equal(getModelListPrice("antigravity-builtin"), null);
    assert.equal(getModelListPrice("gemini-unpriced-preview"), null);
    assert.equal(getModelListPrice(""), null);
    assert.equal(getModelContextWindow("unknown-model"), 1_000_000);

    // All 12 curated Ollama Cloud models: verified standard published list prices & context windows
    const ollamaExpected: ReadonlyArray<
      [
        string,
        { inputPerM: number; cachedPerM: number; outputPerM: number; contextWindow: number },
      ]
    > = [
      ["kimi-k3.1-pro", { inputPerM: 2.0, cachedPerM: 0.2, outputPerM: 10.0, contextWindow: 1_048_576 }],
      ["glm-5.3", { inputPerM: 1.4, cachedPerM: 0.26, outputPerM: 4.4, contextWindow: 1_048_576 }],
      [
        "deepseek-v4-pro:0813",
        { inputPerM: 1.32, cachedPerM: 0.044, outputPerM: 3.96, contextWindow: 1_048_576 },
      ],
      ["hy4", { inputPerM: 0.834, cachedPerM: 0.042, outputPerM: 2.501, contextWindow: 1_048_576 }],
      [
        "muse-spark-open",
        { inputPerM: 1.25, cachedPerM: 0.15, outputPerM: 4.25, contextWindow: 1_048_576 },
      ],
      [
        "mimo-v2.6-pro",
        { inputPerM: 0.435, cachedPerM: 0.0036, outputPerM: 0.87, contextWindow: 1_048_576 },
      ],
      [
        "mistral-large-4",
        { inputPerM: 0.7, cachedPerM: 0.07, outputPerM: 2.1, contextWindow: 1_048_576 },
      ],
      [
        "deepseek-v4.1-flash:1017",
        { inputPerM: 0.3, cachedPerM: 0.006, outputPerM: 1.2, contextWindow: 1_048_576 },
      ],
      ["glm-5.3-flash", { inputPerM: 0.15, cachedPerM: 0.03, outputPerM: 0.5, contextWindow: 1_048_576 }],
      [
        "minimax-m3.1-flash",
        { inputPerM: 0.15, cachedPerM: 0.015, outputPerM: 0.6, contextWindow: 1_000_000 },
      ],
      ["gemma4:31b", { inputPerM: 0.14, cachedPerM: 0.05, outputPerM: 0.4, contextWindow: 262_144 }],
      ["gpt-oss:120b", { inputPerM: 0.15, cachedPerM: 0.014, outputPerM: 0.6, contextWindow: 131_072 }],
    ];
    for (const [id, expected] of ollamaExpected) {
      assert.deepEqual(getModelListPrice(id), expected, `list price for Ollama ${id}`);
      assert.deepEqual(getModelListPrice(`companion/${id}`), expected);
      assert.deepEqual(getModelListPrice(`models/${id}`), expected);
      assert.deepEqual(getModelListPrice(`gemini-api://${id}`), expected);
      assert.equal(getModelContextWindow(id), expected.contextWindow, `context window for ${id}`);
      assert.equal(getModelContextWindow(`gemini-api://${id}`), expected.contextWindow);
    }

    // Levels thinking-effort suffixes (-low/-medium/-high/-xhigh/-max) resolve cleanly
    assert.deepEqual(
      getModelListPrice("companion/kimi-k3.1-pro-low"),
      MODEL_LIST_PRICES["kimi-k3.1-pro"],
    );
    assert.deepEqual(
      getModelListPrice("companion/kimi-k3.1-pro-medium"),
      MODEL_LIST_PRICES["kimi-k3.1-pro"],
    );
    assert.deepEqual(
      getModelListPrice("companion/glm-5.3-high"),
      MODEL_LIST_PRICES["glm-5.3"],
    );
    assert.deepEqual(
      getModelListPrice("companion/deepseek-v4-pro:0813-max"),
      MODEL_LIST_PRICES["deepseek-v4-pro:0813"],
    );
    assert.deepEqual(
      getModelListPrice("muse-spark-open-xhigh"),
      MODEL_LIST_PRICES["muse-spark-open"],
    );
    assert.deepEqual(
      getModelListPrice("models/deepseek-v4.1-flash:1017-max"),
      MODEL_LIST_PRICES["deepseek-v4.1-flash:1017"],
    );
    assert.deepEqual(
      getModelListPrice("glm-5.3-flash-high"),
      MODEL_LIST_PRICES["glm-5.3-flash"],
    );
    assert.deepEqual(
      getModelListPrice("companion/gpt-oss:120b-medium"),
      MODEL_LIST_PRICES["gpt-oss:120b"],
    );

    // Non-curated Ollama models remain unpriced while preserving family context windows
    assert.equal(getModelListPrice("gemma4:27b"), null);
    assert.equal(getModelListPrice("gpt-oss:20b"), null);
    assert.equal(getModelListPrice("ollama-model-unknown"), null);
    assert.equal(getModelContextWindow("gemma4:27b"), 262_144);
    assert.equal(getModelContextWindow("gpt-oss:20b"), 131_072);
    assert.equal(getModelContextWindow("ollama-model-unknown"), 1_000_000);

    // Curated boolean Ollama -on/-off variants resolve canonical prices and context windows
    assert.deepEqual(getModelListPrice("hy4-on"), MODEL_LIST_PRICES.hy4);
    assert.deepEqual(getModelListPrice("companion/hy4-off"), MODEL_LIST_PRICES.hy4);
    assert.deepEqual(getModelListPrice("mimo-v2.6-pro-on"), MODEL_LIST_PRICES["mimo-v2.6-pro"]);
    assert.deepEqual(
      getModelListPrice("companion/mimo-v2.6-pro-off"),
      MODEL_LIST_PRICES["mimo-v2.6-pro"],
    );
    assert.deepEqual(getModelListPrice("companion/gemma4:31b-on"), MODEL_LIST_PRICES["gemma4:31b"]);
    assert.deepEqual(getModelListPrice("gemma4:31b-off"), MODEL_LIST_PRICES["gemma4:31b"]);
    assert.equal(getModelContextWindow("hy4-on"), 1_048_576);
    assert.equal(getModelContextWindow("hy4-off"), 1_048_576);
    assert.equal(getModelContextWindow("mimo-v2.6-pro-on"), 1_048_576);
    assert.equal(getModelContextWindow("mimo-v2.6-pro-off"), 1_048_576);
    assert.equal(getModelContextWindow("gemma4:31b-on"), 262_144);
    assert.equal(getModelContextWindow("gemma4:31b-off"), 262_144);
    // Uncurated -on/-off names must not be stripped into unrelated priced models
    assert.equal(getModelListPrice("kimi-k3.1-pro-on"), null);
    assert.equal(getModelListPrice("kimi-k3.1-pro-off"), null);
    assert.equal(getModelListPrice("gemini-4-hydrogen-on"), null);
  });

  it("computes exact estimateTokensCost including reasoning tokens and clamps invalid inputs", () => {
    const cost = estimateTokensCost("gemini-4-carbon", {
      inputTokens: 1_000_000,
      cachedTokens: 600_000,
      outputTokens: 100_000,
      reasoningTokens: 50_000,
    });
    assert.ok(cost !== null);
    assert.ok(Math.abs(cost.cachedReadUsd - 0.12) < 1e-12);
    assert.ok(Math.abs(cost.newInputUsd - 1.6) < 1e-12);
    assert.ok(Math.abs(cost.outputUsd - 3.0) < 1e-12);
    assert.ok(Math.abs(cost.totalUsd - 4.72) < 1e-12);
    assert.ok(Math.abs(cost.cacheSavingsUsd - 2.28) < 1e-12);

    // Vertex Claude cost math (Opus 4.6: $5 / $0.50 / $25 per 1M)
    const claudeCost = estimateTokensCost("claude-opus-4-6-high", {
      inputTokens: 200_000,
      cachedTokens: 100_000,
      outputTokens: 10_000,
      reasoningTokens: 10_000,
    });
    assert.ok(claudeCost !== null);
    assert.ok(Math.abs(claudeCost.cachedReadUsd - 0.05) < 1e-12);
    assert.ok(Math.abs(claudeCost.newInputUsd - 0.5) < 1e-12);
    assert.ok(Math.abs(claudeCost.outputUsd - 0.5) < 1e-12);
    assert.ok(Math.abs(claudeCost.totalUsd - 1.05) < 1e-12);

    // Ollama Cloud cost math with cached input savings & reasoning tokens
    // kimi-k3.1-pro ($2.00 / $0.20 / $10.00): 1M input (600K cached, 400K new) + 150K output (100K + 50K reasoning)
    const kimiCost = estimateTokensCost("companion/kimi-k3.1-pro-medium", {
      inputTokens: 1_000_000,
      cachedTokens: 600_000,
      outputTokens: 100_000,
      reasoningTokens: 50_000,
    });
    assert.ok(kimiCost !== null);
    assert.ok(Math.abs(kimiCost.cachedReadUsd - 0.12) < 1e-12);
    assert.ok(Math.abs(kimiCost.newInputUsd - 0.8) < 1e-12);
    assert.ok(Math.abs(kimiCost.outputUsd - 1.5) < 1e-12);
    assert.ok(Math.abs(kimiCost.totalUsd - 2.42) < 1e-12);
    assert.ok(Math.abs(kimiCost.cacheSavingsUsd - 1.08) < 1e-12);

    // mimo-v2.6-pro ($0.435 / $0.0036 / $0.87) with -on suffix
    const mimoCost = estimateTokensCost("mimo-v2.6-pro-on", {
      inputTokens: 2_000_000,
      cachedTokens: 1_000_000,
      outputTokens: 500_000,
    });
    assert.ok(mimoCost !== null);
    assert.ok(Math.abs(mimoCost.cachedReadUsd - 0.0036) < 1e-12);
    assert.ok(Math.abs(mimoCost.newInputUsd - 0.435) < 1e-12);
    assert.ok(Math.abs(mimoCost.outputUsd - 0.435) < 1e-12);
    assert.ok(Math.abs(mimoCost.totalUsd - 0.8736) < 1e-12);
    assert.ok(Math.abs(mimoCost.cacheSavingsUsd - 0.4314) < 1e-12);

    // cachedTokens > inputTokens clamps newInput to 0 (no negative cost)
    const clampedCache = estimateTokensCost("gemini-4-carbon", {
      inputTokens: 500_000,
      cachedTokens: 900_000,
      outputTokens: 0,
    });
    assert.ok(clampedCache !== null);
    assert.equal(clampedCache.newInputUsd, 0);
    assert.ok(Math.abs(clampedCache.cachedReadUsd - 0.1) < 1e-12);

    // Negative tokens clamp to 0
    const negative = estimateTokensCost("gemini-4-hydrogen", {
      inputTokens: -100,
      cachedTokens: -50,
      outputTokens: -25,
      reasoningTokens: -10,
    });
    assert.deepEqual(negative, {
      totalUsd: 0,
      cachedReadUsd: 0,
      cacheWriteUsd: 0,
      newInputUsd: 0,
      outputUsd: 0,
      cacheSavingsUsd: 0,
    });

    // NaN and Infinity tokens clamp to 0 (never propagate NaN/Infinity into cost breakdown)
    const nonFinite = estimateTokensCost("gemini-4-carbon", {
      inputTokens: Number.NaN,
      cachedTokens: Number.POSITIVE_INFINITY,
      outputTokens: Number.NEGATIVE_INFINITY,
      reasoningTokens: Number.NaN,
    });
    assert.deepEqual(nonFinite, {
      totalUsd: 0,
      cachedReadUsd: 0,
      cacheWriteUsd: 0,
      newInputUsd: 0,
      outputUsd: 0,
      cacheSavingsUsd: 0,
    });

    const partialNonFinite = estimateTokensCost("gemini-4-carbon", {
      inputTokens: 1_000_000,
      cachedTokens: Number.NaN,
      outputTokens: Number.POSITIVE_INFINITY,
      reasoningTokens: 0,
    });
    assert.ok(partialNonFinite !== null);
    assert.ok(Math.abs(partialNonFinite.totalUsd - 4.0) < 1e-12);
    assert.equal(partialNonFinite.cachedReadUsd, 0);
    assert.equal(partialNonFinite.outputUsd, 0);

    assert.equal(
      estimateTokensCost("antigravity-builtin", {
        inputTokens: 1000,
        cachedTokens: 0,
        outputTokens: 100,
      }),
      null,
    );
  });

  it("computes sessionModelKey and estimateSessionSummary on priced, mixed, and unpriced rows", () => {
    assert.equal(
      sessionModelKey({ provider: "gemini", source: "proxy", model: "gemini-4-carbon" }),
      "gemini:proxy:gemini-4-carbon",
    );

    const active = parseSettingsSnapshot(loadFixture("settings_snapshot_active.json"));
    assert.ok(active?.stats);

    const summary = estimateSessionSummary(active.stats.by_model);
    assert.equal(summary.hasPricedModels, true);
    const carbonCost = summary.byModelKey.get("gemini:proxy:gemini-4-carbon");
    const builtinCost = summary.byModelKey.get("antigravity:builtin:gemini-3.8-pro");
    assert.ok(carbonCost !== null && carbonCost !== undefined);
    assert.ok(builtinCost !== null && builtinCost !== undefined);
    assert.ok(Math.abs(summary.totalUsd - (carbonCost.totalUsd + builtinCost.totalUsd)) < 1e-12);

    const empty = estimateSessionSummary([]);
    assert.equal(empty.hasPricedModels, false);
    assert.equal(empty.totalUsd, 0);

    const unpricedRow = {
      ...active.stats.by_model[1],
      model: "antigravity-builtin",
    };
    const unpricedOnly = estimateSessionSummary([unpricedRow]);
    assert.equal(unpricedOnly.hasPricedModels, false);
    assert.equal(unpricedOnly.totalUsd, 0);

    const mixed = estimateSessionSummary([active.stats.by_model[0], unpricedRow]);
    assert.equal(mixed.hasPricedModels, true);
    assert.equal(mixed.byModelKey.get("antigravity:builtin:antigravity-builtin"), null);
    assert.ok(Math.abs(mixed.totalUsd - carbonCost.totalUsd) < 1e-12);

    // Ollama Cloud session rollup across colon-tagged and effort-suffixed models
    const ollamaSession = estimateSessionSummary([
      {
        provider: "ollama",
        source: "proxy",
        model: "companion/kimi-k3.1-pro-medium",
        requests: 2,
        input_tokens: 1_000_000,
        cached_tokens: 500_000,
        output_tokens: 100_000,
        reasoning_tokens: 50_000,
        total_latency_ms: 900,
      },
      {
        provider: "ollama",
        source: "proxy",
        model: "gemma4:31b-on",
        requests: 1,
        input_tokens: 1_000_000,
        cached_tokens: 500_000,
        output_tokens: 500_000,
        reasoning_tokens: 0,
        total_latency_ms: 400,
      },
    ]);
    assert.equal(ollamaSession.hasPricedModels, true);
    // kimi: 0.5*0.2 + 0.5*2.0 + 0.15*10 = 0.1 + 1.0 + 1.5 = 2.60; savings = 0.5*(2.0-0.2) = 0.90
    // gemma4:31b: 0.5*0.05 + 0.5*0.14 + 0.5*0.4 = 0.025 + 0.07 + 0.2 = 0.295; savings = 0.5*(0.14-0.05) = 0.045
    assert.ok(Math.abs(ollamaSession.totalUsd - 2.895) < 1e-12);
    assert.ok(Math.abs(ollamaSession.cacheSavingsUsd - 0.945) < 1e-12);
  });

  it("computes usageModelKey and estimateUsageSummaryCosts on usage_summary_7d.json, all-unpriced, mixed same-provider, and non-finite inputs", () => {
    assert.equal(
      usageModelKey({ provider: "gemini", source: "proxy", key: "gemini-4-carbon" }),
      "gemini:proxy:gemini-4-carbon",
    );
    assert.equal(
      usageModelKey({ provider: "antigravity", source: null, key: "gemini-3.8-pro" }),
      "antigravity::gemini-3.8-pro",
    );

    const usage = parseUsageSummary(loadFixture("usage_summary_7d.json"));
    assert.ok(usage !== null);

    const costs = estimateUsageSummaryCosts(usage);
    assert.equal(costs.hasPricedModels, true);

    const carbon = costs.byModelKey.get("gemini:proxy:gemini-4-carbon");
    const neon = costs.byModelKey.get("gemini:proxy:gemini-4-neon");
    const builtin = costs.byModelKey.get("antigravity:builtin:gemini-3.8-pro");
    assert.ok(carbon !== null && carbon !== undefined);
    assert.ok(neon !== null && neon !== undefined);
    assert.ok(builtin !== null && builtin !== undefined);

    const geminiProv = costs.byProviderKey.get("gemini");
    assert.ok(typeof geminiProv === "number");
    assert.ok(Math.abs(geminiProv - (carbon.totalUsd + neon.totalUsd)) < 1e-12);
    const agyProv = costs.byProviderKey.get("antigravity");
    assert.ok(typeof agyProv === "number");
    assert.ok(Math.abs(agyProv - builtin.totalUsd) < 1e-12);

    // Per-project USD pricing from by_project_models matches model-level costs exactly
    const webProj = costs.byProjectKey.get("agy:proj-acme-web");
    const cloudProj = costs.byProjectKey.get("agy:proj-acme-cloud");
    const unattrProj = costs.byProjectKey.get("");
    assert.ok(typeof webProj === "number");
    assert.ok(typeof cloudProj === "number");
    assert.ok(typeof unattrProj === "number");
    assert.ok(Math.abs(webProj - carbon.totalUsd) < 1e-12);
    assert.ok(Math.abs(cloudProj - builtin.totalUsd) < 1e-12);
    assert.ok(Math.abs(unattrProj - neon.totalUsd) < 1e-12);

    assert.equal(costs.bucketCosts.length, 7);
    assert.equal(costs.bucketCosts[0]?.totalUsd, 0);
    assert.equal(costs.bucketCosts[0]?.cacheSavingsUsd, 0);
    // Bucket cacheSavingsUsd is proportional to cached_tokens and conserves total cacheSavingsUsd
    const expectedBucket3Savings = costs.cacheSavingsUsd * (100 / 2000);
    const expectedBucket6Savings = costs.cacheSavingsUsd * (1900 / 2000);
    assert.ok(
      Math.abs((costs.bucketCosts[3]?.cacheSavingsUsd ?? -1) - expectedBucket3Savings) < 1e-12,
    );
    assert.ok(
      Math.abs((costs.bucketCosts[6]?.cacheSavingsUsd ?? -1) - expectedBucket6Savings) < 1e-12,
    );
    const bucketSavingsSum = costs.bucketCosts.reduce(
      (acc, b) => acc + (b?.cacheSavingsUsd ?? 0),
      0,
    );
    assert.ok(Math.abs(bucketSavingsSum - costs.cacheSavingsUsd) < 1e-12);
    assert.ok((costs.bucketCosts[3]?.totalUsd ?? 0) > 0);
    assert.ok((costs.bucketCosts[6]?.totalUsd ?? 0) > (costs.bucketCosts[3]?.totalUsd ?? 0));

    // All-unpriced summary yields null bucketCosts, null provider totals, and null project totals
    const unpricedSummary: UsageSummary = {
      ...usage,
      by_model: [{ ...usage.by_model[1], key: "antigravity-builtin" }],
      by_provider: [usage.by_provider[1]],
      by_project_models: [
        {
          project: "agy:proj-acme-cloud",
          provider: "antigravity",
          source: "builtin",
          model: "antigravity-builtin",
          input_tokens: 1000,
          cached_tokens: 400,
          output_tokens: 200,
          reasoning_tokens: 50,
        },
      ],
    };
    const unpricedCosts = estimateUsageSummaryCosts(unpricedSummary);
    assert.equal(unpricedCosts.hasPricedModels, false);
    assert.equal(unpricedCosts.byProviderKey.get("antigravity"), null);
    assert.equal(unpricedCosts.byProjectKey.get("agy:proj-acme-cloud"), null);
    assert.ok(unpricedCosts.bucketCosts.every((b) => b === null));

    // Mixed priced + unpriced under the SAME provider / project does not clobber numeric total
    const mixedSameProvider: UsageSummary = {
      ...usage,
      by_model: [
        usage.by_model[0], // gemini / gemini-4-carbon (priced)
        {
          ...usage.by_model[1],
          key: "gemini-unpriced-preview",
          provider: "gemini",
          source: "proxy",
        },
      ],
      by_project_models: [
        usage.by_project_models[0], // agy:proj-acme-web / gemini-4-carbon (priced)
        {
          project: "agy:proj-acme-web",
          provider: "gemini",
          source: "proxy",
          model: "gemini-unpriced-preview",
          input_tokens: 1000,
          cached_tokens: 0,
          output_tokens: 200,
          reasoning_tokens: 0,
        },
        {
          project: "agy:proj-acme-web",
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-neon",
          input_tokens: 500,
          cached_tokens: 100,
          output_tokens: 150,
          reasoning_tokens: 20,
        },
      ],
    };
    const mixedCosts = estimateUsageSummaryCosts(mixedSameProvider);
    assert.equal(mixedCosts.hasPricedModels, true);
    assert.ok(Math.abs((mixedCosts.byProviderKey.get("gemini") ?? 0) - carbon.totalUsd) < 1e-12);
    assert.ok(
      Math.abs((mixedCosts.byProjectKey.get("agy:proj-acme-web") ?? 0) - (carbon.totalUsd + neon.totalUsd)) <
        1e-12,
    );

    // Non-finite inputs in by_model and buckets clamp to 0 without NaN propagation
    const nonFiniteSummary: UsageSummary = {
      ...usage,
      by_model: [
        {
          ...usage.by_model[0],
          input_tokens: 1_000_000,
          cached_tokens: Number.NaN,
          output_tokens: Number.POSITIVE_INFINITY,
          reasoning_tokens: Number.NaN,
        },
      ],
      buckets: [
        {
          ...usage.buckets[0],
          input_tokens: Number.NaN,
          cached_tokens: Number.POSITIVE_INFINITY,
          output_tokens: -5,
          reasoning_tokens: Number.NaN,
        },
      ],
    };
    const nonFiniteCosts = estimateUsageSummaryCosts(nonFiniteSummary);
    assert.equal(nonFiniteCosts.hasPricedModels, true);
    assert.ok(Number.isFinite(nonFiniteCosts.totalUsd));
    assert.ok(Math.abs(nonFiniteCosts.totalUsd - 4.0) < 1e-12);
    assert.ok(Number.isFinite(nonFiniteCosts.bucketCosts[0]?.totalUsd ?? Number.NaN));
    assert.equal(nonFiniteCosts.bucketCosts[0]?.totalUsd, 0);
    assert.ok(Number.isFinite(nonFiniteCosts.bucketCosts[0]?.cacheSavingsUsd ?? Number.NaN));
    assert.equal(nonFiniteCosts.bucketCosts[0]?.cacheSavingsUsd, 0);

    // Ollama Cloud usage rollup across model, provider, and project breakdowns
    const ollamaUsage: UsageSummary = {
      range: "7d",
      since_utc: "2026-05-09T00:00:00Z",
      totals: {
        label: "",
        requests: 3,
        input_tokens: 2_000_000,
        cached_tokens: 1_000_000,
        output_tokens: 300_000,
        reasoning_tokens: 50_000,
      },
      buckets: [
        {
          label: "2026-05-15",
          requests: 3,
          input_tokens: 2_000_000,
          cached_tokens: 1_000_000,
          output_tokens: 300_000,
          reasoning_tokens: 50_000,
        },
      ],
      by_model: [
        {
          key: "companion/glm-5.3-high",
          provider: "ollama",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 500_000,
          output_tokens: 200_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 500,
        },
        {
          key: "deepseek-v4-pro:0813",
          provider: "ollama",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 1,
          input_tokens: 1_000_000,
          cached_tokens: 500_000,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 400,
        },
      ],
      by_provider: [
        {
          key: "ollama",
          provider: "ollama",
          source: null,
          model_display_name: null,
          project_display_name: null,
          model_count: 2,
          requests: 3,
          input_tokens: 2_000_000,
          cached_tokens: 1_000_000,
          output_tokens: 300_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 467,
        },
      ],
      by_project: [
        {
          key: "agy:proj-ollama",
          provider: "ollama",
          source: null,
          model_display_name: null,
          project_display_name: "proj-ollama",
          model_count: 2,
          requests: 3,
          input_tokens: 2_000_000,
          cached_tokens: 1_000_000,
          output_tokens: 300_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 467,
        },
      ],
      by_project_models: [
        {
          project: "agy:proj-ollama",
          provider: "ollama",
          source: "proxy",
          model: "companion/glm-5.3-high",
          input_tokens: 1_000_000,
          cached_tokens: 500_000,
          output_tokens: 200_000,
          reasoning_tokens: 50_000,
        },
        {
          project: "agy:proj-ollama",
          provider: "ollama",
          source: "proxy",
          model: "deepseek-v4-pro:0813",
          input_tokens: 1_000_000,
          cached_tokens: 500_000,
          output_tokens: 100_000,
          reasoning_tokens: 0,
        },
      ],
    };
    const ollamaCosts = estimateUsageSummaryCosts(ollamaUsage);
    assert.equal(ollamaCosts.hasPricedModels, true);
    // glm-5.3: 0.5*0.26 + 0.5*1.4 + 0.25*4.4 = 0.13 + 0.70 + 1.10 = 1.93; savings = 0.5*(1.4-0.26) = 0.57
    // deepseek-v4-pro:0813: 0.5*0.044 + 0.5*1.32 + 0.1*3.96 = 0.022 + 0.66 + 0.396 = 1.078; savings = 0.5*(1.32-0.044) = 0.638
    assert.ok(Math.abs(ollamaCosts.totalUsd - 3.008) < 1e-12);
    assert.ok(Math.abs(ollamaCosts.cacheSavingsUsd - 1.208) < 1e-12);
    assert.ok(Math.abs((ollamaCosts.byProviderKey.get("ollama") ?? 0) - 3.008) < 1e-12);
    assert.ok(Math.abs((ollamaCosts.byProjectKey.get("agy:proj-ollama") ?? 0) - 3.008) < 1e-12);
    assert.ok(Math.abs((ollamaCosts.bucketCosts[0]?.totalUsd ?? 0) - 3.008) < 1e-12);
    assert.ok(Math.abs((ollamaCosts.bucketCosts[0]?.cacheSavingsUsd ?? 0) - 1.208) < 1e-12);

    // 100% cache-hit (pricedNewInputTokens === 0): effCacheSavingsRate still computes exact savings
    const fullCacheHitSummary: UsageSummary = {
      ...usage,
      buckets: [
        {
          label: "2026-05-14",
          requests: 1,
          input_tokens: 400_000,
          cached_tokens: 400_000,
          output_tokens: 10_000,
          reasoning_tokens: 0,
        },
        {
          label: "2026-05-15",
          requests: 2,
          input_tokens: 600_000,
          cached_tokens: 900_000, // clamped to input_tokens (600K)
          output_tokens: 20_000,
          reasoning_tokens: 0,
        },
        {
          label: "2026-05-16",
          requests: 1,
          input_tokens: 0,
          cached_tokens: 0,
          output_tokens: 5_000,
          reasoning_tokens: 0,
        },
      ],
      by_model: [
        {
          key: "gemini-4-carbon",
          provider: "gemini",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 4,
          input_tokens: 1_000_000,
          cached_tokens: 1_000_000,
          output_tokens: 35_000,
          reasoning_tokens: 0,
          avg_latency_ms: 200,
        },
      ],
    };
    const fullCacheCosts = estimateUsageSummaryCosts(fullCacheHitSummary);
    assert.equal(fullCacheCosts.hasPricedModels, true);
    assert.equal(fullCacheCosts.newInputUsd, 0);
    // gemini-4-carbon: inputPerM = $4.00, cachedPerM = $0.20 => $3.80 saved per 1M cached tokens
    assert.ok(Math.abs(fullCacheCosts.cacheSavingsUsd - 3.8) < 1e-12);
    assert.ok(Math.abs((fullCacheCosts.bucketCosts[0]?.cacheSavingsUsd ?? -1) - 1.52) < 1e-12);
    assert.ok(Math.abs((fullCacheCosts.bucketCosts[1]?.cacheSavingsUsd ?? -1) - 2.28) < 1e-12);
    assert.equal(fullCacheCosts.bucketCosts[2]?.cacheSavingsUsd, 0);
    const fullCacheSum = fullCacheCosts.bucketCosts.reduce(
      (acc, b) => acc + (b?.cacheSavingsUsd ?? 0),
      0,
    );
    assert.ok(Math.abs(fullCacheSum - fullCacheCosts.cacheSavingsUsd) < 1e-12);

    // Zero priced cached tokens across summary yields 0 per-bucket cacheSavingsUsd without NaN
    const zeroCacheSummary: UsageSummary = {
      ...usage,
      buckets: [
        {
          label: "2026-05-15",
          requests: 1,
          input_tokens: 500_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
        },
      ],
      by_model: [
        {
          ...usage.by_model[0],
          input_tokens: 500_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
        },
      ],
    };
    const zeroCacheCosts = estimateUsageSummaryCosts(zeroCacheSummary);
    assert.equal(zeroCacheCosts.hasPricedModels, true);
    assert.equal(zeroCacheCosts.cacheSavingsUsd, 0);
    assert.equal(zeroCacheCosts.bucketCosts[0]?.cacheSavingsUsd, 0);
  });

  it("formats model labels and provider names/badges accurately", () => {
    const customPresets = [
      { id: "gemini-4-carbon", display_name: "Carbon Override", short_label: "Carbon" },
    ];
    assert.equal(formatModelLabel("models/GEMINI-4-CARBON", customPresets), "Carbon Override");
    assert.equal(formatModelLabel("gemini-4-neon", []), "Gemini 4 Neon");
    assert.equal(formatModelLabel("gemini-4-hydrogen", DEFAULT_MODEL_PRESETS), "Gemini 4 Hydrogen");
    assert.equal(formatModelLabel("gpt-6.3-astra", []), "GPT-6.3 Astra");
    assert.equal(formatModelLabel("gpt-6.2-astra", []), "GPT-6.2 Astra");
    assert.equal(formatModelLabel("gpt-6.2-sol", []), "GPT-6.2 Sol");
    assert.equal(formatModelLabel("gpt-6.1-terra", []), "GPT-6.1 Terra");
    assert.equal(formatModelLabel("gpt-6-luna", []), "GPT-6 Luna");
    assert.equal(formatModelLabel("gemini-4-hydrogen-tiered-high", DEFAULT_MODEL_PRESETS), "Gemini 4 Hydrogen");
    assert.equal(formatModelLabel("MODEL_PLACEHOLDER_M530", DEFAULT_MODEL_PRESETS), "Gemini 4 Hydrogen");
    assert.equal(formatModelLabel("MODEL_PLACEHOLDER_M400", []), "Claude Opus 5.5");
    assert.equal(formatModelLabel("gemini-5-nova", [], "Gemini 5 Nova (High)"), "Gemini 5 Nova (High)");
    assert.equal(formatModelLabel("antigravity-builtin", []), "Antigravity Built-in");
    assert.equal(formatModelLabel("gemma4:31b", []), "Gemma 4 31B");
    assert.equal(formatModelLabel("hy4", []), "Hunyuan 4");
    assert.equal(formatModelLabel("hy4-on", []), "Hunyuan 4");
    assert.equal(formatModelLabel("companion/hy4-off", []), "Hunyuan 4");
    assert.equal(formatModelLabel("gemini-api://mimo-v2.6-pro-off", []), "MiMo V2.6 Pro");
    assert.equal(formatModelLabel("gemma4:31b-off", []), "Gemma 4 31B");
    assert.equal(formatModelLabel("custom-model-on", []), "custom-model-on");
    assert.equal(formatModelLabel("kimi-k3.1-pro-on", []), "kimi-k3.1-pro-on");
    assert.equal(formatModelLabel("gemini-4-hydrogen-on", []), "gemini-4-hydrogen-on");
    assert.equal(formatModelLabel("gpt-oss:120b", []), "GPT-OSS 120B");
    assert.equal(formatModelLabel("models/kimi-k3.1-pro", []), "Kimi K3.1 Pro");
    assert.equal(formatModelLabel("  custom-model-v1  ", []), "custom-model-v1");
    assert.equal(formatModelLabel("   ", []), "Unknown model");

    assert.ok(getModelListPrice("gemini-4-hydrogen-tiered-high") !== null);
    assert.ok(getModelListPrice("MODEL_PLACEHOLDER_M530") !== null);

    assert.equal(formatProviderBadge("vertex_claude", "builtin"), "Antigravity");
    assert.equal(formatProviderBadge("vertex_claude", null), "Antigravity");
    assert.equal(formatProviderBadge("vertex_openai", "builtin"), "Antigravity");
    assert.equal(formatProviderBadge("vertex_openai", null), "Antigravity");
    assert.equal(formatProviderBadge("gemini", "direct"), "AI Studio (Direct)");
    assert.equal(formatProviderBadge("antigravity", "builtin"), "Antigravity");
    assert.equal(formatProviderBadge("antigravity", null), "Antigravity");
    assert.equal(formatProviderBadge("gemini", "builtin"), "Antigravity");
    assert.equal(formatProviderBadge("", null), "Antigravity");
    assert.equal(formatProviderBadge("gemini", "proxy"), "AI Studio");
    assert.equal(formatProviderBadge("openai-codex", "proxy"), "OpenAI Codex");
    assert.equal(formatProviderBadge("codex", "proxy"), "OpenAI Codex");
    assert.equal(formatProviderBadge("ollama", "proxy"), "Ollama");
    assert.equal(formatProviderBadge("openai", "proxy"), "Openai");

    assert.equal(isBuiltinProvider("vertex_claude", "builtin"), true);
    assert.equal(isBuiltinProvider("vertex_claude", null), true);
    assert.equal(isBuiltinProvider("vertex_openai", "builtin"), true);
    assert.equal(isBuiltinProvider("vertex_openai", null), true);
    assert.equal(isBuiltinProvider("antigravity", "proxy"), true);
    assert.equal(isBuiltinProvider(" Antigravity ", null), true);
    assert.equal(isBuiltinProvider("gemini", "BUILTIN"), true);
    assert.equal(isBuiltinProvider("gemini", "proxy"), false);
    assert.equal(isBuiltinProvider("openai-codex", "proxy"), false);
    assert.equal(isBuiltinProvider("gemini", "direct"), false);
    assert.equal(isBuiltinProvider("codex", "proxy"), false);
    assert.equal(isBuiltinProvider("ollama", "proxy"), false);
    assert.equal(isBuiltinProvider("", null), false);

    assert.equal(formatProviderFullName("vertex_claude"), "Antigravity");
    assert.equal(formatProviderFullName("vertex_claude", "builtin"), "Antigravity");
    assert.equal(formatProviderFullName("vertex_openai"), "Antigravity");
    assert.equal(formatProviderFullName("vertex_openai", "builtin"), "Antigravity");
    assert.equal(formatProviderFullName("gemini", "builtin"), "Antigravity");
    assert.equal(formatProviderFullName("gemini", "direct"), "Google AI Studio (Direct)");
    assert.equal(formatProviderFullName("gemini", "proxy"), "Google AI Studio");
    assert.equal(formatProviderFullName("antigravity"), "Antigravity");
    assert.equal(formatProviderFullName("antigravity", "builtin"), "Antigravity");
    assert.equal(formatProviderFullName(""), "Antigravity");
    assert.equal(formatProviderFullName("gemini"), "Google AI Studio");
    assert.equal(formatProviderFullName("openai-codex"), "OpenAI Codex");
    assert.equal(formatProviderFullName("codex"), "OpenAI Codex");
    assert.equal(formatProviderFullName("ollama", "proxy"), "Ollama Cloud");
    assert.equal(formatProviderFullName("ollama"), "Ollama Cloud");
    assert.equal(formatProviderFullName("anthropic"), "Anthropic");
  });
});

describe("dom.ts pure formatters", () => {
  it("formats compact token counts across boundaries", () => {
    assert.equal(formatCompactTokens(0), "0");
    assert.equal(formatCompactTokens(-5), "0");
    assert.equal(formatCompactTokens(Number.NaN), "0");
    assert.equal(formatCompactTokens(Number.POSITIVE_INFINITY), "0");
    assert.equal(formatCompactTokens(42), "42");
    assert.equal(formatCompactTokens(999), "999");
    assert.equal(formatCompactTokens(1_000), "1K");
    assert.equal(formatCompactTokens(1_500), "1.5K");
    assert.equal(formatCompactTokens(10_000), "10K");
    assert.equal(formatCompactTokens(148_200), "148K");
    assert.equal(formatCompactTokens(1_000_000), "1M");
    assert.equal(formatCompactTokens(2_250_000), "2.3M");
    assert.equal(formatCompactTokens(1_000_000_000), "1B");
    assert.equal(formatCompactTokens(1_250_000_000), "1.3B");
  });

  it("formats MB and RAM MB with 1 MB floor and latency ms/s", () => {
    assert.equal(formatMb(0), "1 MB");
    assert.equal(formatMb(100), "1 MB");
    assert.equal(formatMb(512_000), "1 MB");
    assert.equal(formatMb(18_874_368), "18 MB");
    assert.equal(formatMb(25_165_824), "24 MB");

    assert.equal(formatRamMb(0), "1 MB RAM");
    assert.equal(formatRamMb(100), "1 MB RAM");
    assert.equal(formatRamMb(512_000), "1 MB RAM");
    assert.equal(formatRamMb(18_874_368), "18 MB RAM");
    assert.equal(formatRamMb(25_165_824), "24 MB RAM");

    assert.equal(formatLatencyMs(-1), "0ms");
    assert.equal(formatLatencyMs(Number.NaN), "0ms");
    assert.equal(formatLatencyMs(0), "0ms");
    assert.equal(formatLatencyMs(420), "420ms");
    assert.equal(formatLatencyMs(999), "999ms");
    assert.equal(formatLatencyMs(1000), "1.0s");
    assert.equal(formatLatencyMs(1550), "1.6s");
  });

  it("formats USD and compact USD", () => {
    assert.equal(formatUsd(0), "\u2248 $0.00");
    assert.equal(formatUsd(-1), "\u2248 $0.00");
    assert.equal(formatUsd(Number.NaN), "\u2248 $0.00");
    assert.equal(formatUsd(0.004), "\u2248 <$0.01");
    assert.equal(formatUsd(0.01), "\u2248 $0.01");
    assert.equal(formatUsd(38.4), "\u2248 $38.40");

    assert.equal(formatUsdCompact(0), "\u2248 $0");
    assert.equal(formatUsdCompact(Number.NaN), "\u2248 $0");
    assert.equal(formatUsdCompact(0.003), "\u2248 <$0.01");
    assert.equal(formatUsdCompact(4.25), "\u2248 $4.25");
    assert.equal(formatUsdCompact(10), "\u2248 $10");
    assert.equal(formatUsdCompact(29.6), "\u2248 $30");

    assert.equal(formatUsdTerm(Number.NaN), "$0.00");
    assert.equal(formatUsdTerm(Number.POSITIVE_INFINITY), "$0.00");
    assert.equal(formatUsdTerm(-1), "$0.00");
    assert.equal(formatUsdTerm(0), "$0.00");
    assert.equal(formatUsdTerm(0.004), "<$0.01");
    assert.equal(formatUsdTerm(0.01), "$0.01");
    assert.equal(formatUsdTerm(25.55), "$25.55");
  });

  it("formats compact bar-top USD labels across boundaries within 6 chars", () => {
    const cases: ReadonlyArray<[number, string]> = [
      [Number.NaN, "$0"],
      [Number.POSITIVE_INFINITY, "$0"],
      [Number.NEGATIVE_INFINITY, "$0"],
      [-1, "$0"],
      [0, "$0"],
      [0.0001, "<$0.01"],
      [0.009, "<$0.01"],
      [0.01, "$0.01"],
      [1.9, "$1.90"],
      [9.99, "$9.99"],
      [9.994, "$9.99"],
      [9.995, "$10"],
      [10, "$10"],
      [117.88, "$118"],
      [999.4, "$999"],
      [999.5, "$1K"],
      [1_000, "$1K"],
      [1_240, "$1.2K"],
      [9_949, "$9.9K"],
      [9_950, "$10K"],
      [10_000, "$10K"],
      [12_400, "$12K"],
      [450_000, "$450K"],
      [999_499, "$999K"],
      [999_500, "$1M"],
      [1_250_000, "$1.3M"],
      [2_000_000, "$2M"],
    ];
    for (const [input, expected] of cases) {
      const actual = formatBarUsd(input);
      assert.equal(actual, expected, `formatBarUsd(${String(input)})`);
      assert.ok(actual.length <= 6, `formatBarUsd(${String(input)}) = ${actual} exceeds 6 chars`);
    }
  });

  it("formats per-1M list rates without collapsing sub-cent prices to $0.00", () => {
    assert.equal(formatListRatePerM(2), "$2.00");
    assert.equal(formatListRatePerM(10), "$10.00");
    assert.equal(formatListRatePerM(1.4), "$1.40");
    assert.equal(formatListRatePerM(0.2), "$0.20");
    assert.equal(formatListRatePerM(0.26), "$0.26");

    // Below one cent, keep significant digits instead of rounding to zero.
    assert.equal(formatListRatePerM(0.044), "$0.04");
    assert.equal(formatListRatePerM(0.006), "$0.006");
    assert.equal(formatListRatePerM(0.0036), "$0.0036");
    assert.equal(formatListRatePerM(0.00004), "<$0.0001");

    assert.equal(formatListRatePerM(0), "$0.00");
    assert.equal(formatListRatePerM(-1), "$0.00");
    assert.equal(formatListRatePerM(Number.NaN), "$0.00");
  });

  it("formats UTC short dates and timezone-safe local HH:MM timestamps", () => {
    assert.equal(formatShortDateUtc("2026-11-19"), "Nov 19");
    assert.equal(formatShortDateUtc("2026-01-05T12:34:56Z"), "Jan 5");
    assert.equal(formatShortDateUtc("2026-13-01"), "2026-13-01");
    assert.equal(formatShortDateUtc("14:00"), "14:00");

    assert.equal(formatTimeHHMM(0), "");
    assert.equal(formatTimeHHMM(-1), "");
    assert.equal(formatTimeHHMM(Number.NaN), "");

    const ts = 1747300060000;
    const d = new Date(ts);
    const expected = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
    assert.equal(formatTimeHHMM(ts), expected);
    assert.match(formatTimeHHMM(ts), /^\d{2}:\d{2}$/);
  });

  it("formats platform reopen copy and account plan summaries", () => {
    assert.equal(quitReopenSentence("macos"), "quit (\u2318Q) and reopen Antigravity");
    assert.equal(quitReopenSentence("linux"), "quit and reopen Antigravity");
    assert.equal(quitReopenSentence("windows"), 'quit Antigravity (File \u2192 Exit) and reopen it from the "Antigravity (Companion)" Start Menu shortcut');

    assert.equal(quitReopenCapitalized("macos"), "Quit (\u2318Q) and reopen Antigravity");
    assert.equal(quitReopenCapitalized("linux"), "Quit and reopen Antigravity");
    assert.equal(
      quitReopenCapitalized("windows"),
      'Quit Antigravity (File \u2192 Exit) and reopen it from the "Antigravity (Companion)" Start Menu shortcut',
    );

    assert.equal(
      formatAccountPlanSummary({ mode: "auto", resolved: "organization" }),
      "Organization (Auto)",
    );
    assert.equal(
      formatAccountPlanSummary({ mode: "auto", resolved: "personal" }),
      "Personal (Auto)",
    );
    assert.equal(formatAccountPlanSummary({ mode: "auto", resolved: null }), "Auto-detect");
    assert.equal(formatAccountPlanSummary({ mode: "personal", resolved: null }), "Personal");
    assert.equal(formatAccountPlanSummary({ mode: "organization", resolved: null }), "Organization");
    assert.equal(formatAccountPlanSummary({ mode: "custom", resolved: null }), "Custom");

    assert.equal(formatResolvedPlanLabel("organization"), "Organization");
    assert.equal(formatResolvedPlanLabel("personal"), "Personal");
    assert.equal(formatResolvedPlanLabel(null), null);
  });

  it("formats OpenRouter provider badges/labels and applies live per-token -> per-1M pricing overlay", () => {
    assert.equal(formatProviderBadge("openrouter", "proxy"), "OpenRouter");
    assert.equal(formatProviderFullName("openrouter", "proxy"), "OpenRouter");
    assert.equal(isBuiltinProvider("openrouter", "proxy"), false);

    assert.equal(formatModelLabel("anthropic/claude-opus-5.5", []), "Claude Opus 5.5");
    assert.equal(formatModelLabel("moonshotai/kimi-k3.1-pro", []), "Kimi K3.1 Pro");
    assert.equal(formatModelLabel("deepseek/deepseek-v4.1-flash", []), "DeepSeek V4.1 Flash");
    assert.equal(formatModelLabel("z-ai/glm-5.4", []), "GLM-5.4");
    assert.equal(formatModelLabel("qwen/qwen4-max", []), "Qwen4 Max");

    // Static curated OpenRouter pricing resolves before live overlay loads
    const staticOpus = getModelListPrice("anthropic/claude-opus-5.5");
    assert.ok(staticOpus !== null);
    assert.equal(staticOpus.inputPerM, 4.0);
    assert.equal(staticOpus.outputPerM, 20.0);

    const revBefore = getLiveOpenRouterPriceRevision();
    const sampleLiveModels: OpenRouterModelInfo[] = [
      {
        id: "anthropic/claude-opus-5.5",
        name: "Claude Opus 5.5",
        context_length: 1_000_000,
        max_output_tokens: 128_000,
        pricing: {
          prompt: 0.0000045,
          completion: 0.000022,
          input_cache_read: 0.00000045,
          input_cache_write: null,
          request: null,
          image: null,
        },
        supports_reasoning: true,
        supports_vision: true,
        supports_tools: true,
        supports_structured_outputs: true,
        coding_ready: true,
        coding_filter_reasons: [],
        zdr_supported: true,
        zdr_strict: true,
      },
      {
        id: "x-ai/grok-4.7",
        name: "Grok 4.7",
        context_length: 1_000_000,
        max_output_tokens: 65_536,
        pricing: {
          prompt: 0.0000025,
          completion: 0.00001,
          input_cache_read: null, // must default to prompt, never $0
          input_cache_write: null,
          request: null,
          image: null,
        },
        supports_reasoning: true,
        supports_vision: true,
        supports_tools: true,
        supports_structured_outputs: true,
        coding_ready: true,
        coding_filter_reasons: [],
        zdr_supported: true,
        zdr_strict: true,
      },
      {
        id: "google/gemma-4-31b-it:free",
        name: "Gemma 4 31B (Free)",
        context_length: 262_144,
        max_output_tokens: 32_768,
        pricing: {
          prompt: 0,
          completion: 0,
          input_cache_read: null,
          input_cache_write: null,
          request: null,
          image: null,
        },
        supports_reasoning: true,
        supports_vision: true,
        supports_tools: true,
        supports_structured_outputs: true,
        coding_ready: true,
        coding_filter_reasons: [],
        zdr_supported: false,
        zdr_strict: false,
      },
      {
        id: "openrouter/auto",
        name: "OpenRouter Auto",
        context_length: 2_000_000,
        max_output_tokens: 128_000,
        pricing: {
          prompt: null,
          completion: null,
          input_cache_read: null,
          input_cache_write: null,
          request: null,
          image: null,
        },
        supports_reasoning: true,
        supports_vision: true,
        supports_tools: true,
        supports_structured_outputs: true,
        coding_ready: false,
        coding_filter_reasons: ["dynamic_router"],
        zdr_supported: false,
        zdr_strict: false,
      },
    ];
    try {
      setLiveOpenRouterModelPrices(sampleLiveModels);

      assert.equal(getLiveOpenRouterPriceRevision(), revBefore + 1);

      // Identical refresh is a no-op and must not bump revision
      setLiveOpenRouterModelPrices(sampleLiveModels.map((m) => ({ ...m, pricing: { ...m.pricing } })));
      assert.equal(getLiveOpenRouterPriceRevision(), revBefore + 1);

      // Changing any priced field (e.g. context_length) increments revision
      setLiveOpenRouterModelPrices(
        sampleLiveModels.map((m) =>
          m.id === "x-ai/grok-4.7" ? { ...m, context_length: 2_000_000 } : m,
        ),
      );
      assert.equal(getLiveOpenRouterPriceRevision(), revBefore + 2);
      // Restore original sample for assertions below
      setLiveOpenRouterModelPrices(sampleLiveModels);
      assert.equal(getLiveOpenRouterPriceRevision(), revBefore + 3);

      // Live overlay overrides static curated rate
      const liveOpus = getModelListPrice("anthropic/claude-opus-5.5");
      assert.ok(liveOpus !== null);
      assert.ok(Math.abs(liveOpus.inputPerM - 4.5) < 1e-9);
      assert.ok(Math.abs(liveOpus.cachedPerM - 0.45) < 1e-9);
      assert.ok(Math.abs(liveOpus.outputPerM - 22.0) < 1e-9);

      // Missing input_cache_read defaults to prompt (never 0)
      const grok = getModelListPrice("x-ai/grok-4.7");
      assert.ok(grok !== null);
      assert.ok(Math.abs(grok.inputPerM - 2.5) < 1e-9);
      assert.ok(Math.abs(grok.cachedPerM - 2.5) < 1e-9);
      assert.ok(Math.abs(grok.outputPerM - 10.0) < 1e-9);

      // :free resolves to $0/$0/$0 (priced at $0.00, not unpriced null)
      const freeRate = getModelListPrice("google/gemma-4-31b-it:free");
      assert.deepEqual(freeRate, {
        inputPerM: 0,
        cachedPerM: 0,
        outputPerM: 0,
        contextWindow: 262_144,
      });
      const freeCost = estimateTokensCost("google/gemma-4-31b-it:free", {
        inputTokens: 100_000,
        cachedTokens: 50_000,
        outputTokens: 10_000,
      });
      assert.ok(freeCost !== null);
      assert.equal(freeCost.totalUsd, 0);

      // Dynamic router with null prompt/completion stays unpriced null
      assert.equal(getModelListPrice("openrouter/auto"), null);
    } finally {
      setLiveOpenRouterModelPrices([]);
    }
  });
});

describe("OpenCode Go usage labels", () => {
  it("names the provider and resolves namespaced ocgo- models", () => {
    assert.equal(formatProviderBadge("opencode-go", "proxy"), "OpenCode Go");
    assert.equal(formatProviderFullName("opencode-go", "proxy"), "OpenCode Go");
    assert.equal(formatModelLabel("ocgo-deepseek-v4.1-flash", []), "DeepSeek V4.1 Flash");
    assert.equal(formatModelLabel("companion/ocgo-grok-4.7", []), "Grok 4.7");
    assert.equal(formatModelLabel("ocgo-future-model", []), "future-model");
    assert.equal(formatModelLabel("ocgo-future-model", [], "Future Model"), "Future Model");
    assert.equal(formatModelLabel("ocgo-future-model", [], "   "), "future-model");
    assert.equal(getModelContextWindow("ocgo-iceman-contributor-free"), 262_144);
    assert.equal(formatModelLabel("ocgo-grok-4.7", []), "Grok 4.7");
    assert.equal(formatModelLabel("ocgo-gpt-6-luna", []), "GPT-6 Luna");
    assert.equal(formatModelLabel("ocgo-gpt-5.6-luna", []), "GPT-5.6 Luna");
    assert.deepEqual(CURATED_OPENCODE_GO_MODELS["grok-4.7"], {
      displayName: "Grok 4.7",
      contextWindow: 500_000,
    });
    assert.deepEqual(CURATED_OPENCODE_GO_MODELS["gpt-6-luna"], {
      displayName: "GPT-6 Luna",
      contextWindow: 1_050_000,
    });
    assert.deepEqual(CURATED_OPENCODE_GO_MODELS["gpt-5.6-luna"], {
      displayName: "GPT-5.6 Luna",
      contextWindow: 1_050_000,
    });
    assert.equal(CURATED_OPENCODE_GO_MODELS["hy4-preview"], undefined);
    assert.equal(CURATED_OPENCODE_GO_MODELS["hy3"], undefined);
    assert.equal(CURATED_OPENCODE_GO_MODELS["muse-spark-1.3-contributor"], undefined);
    assert.equal(formatModelLabel("ocgo-subq-savant-1.4-free", []), "SubQ Savant 1.4 (Free)");
    assert.equal(getModelContextWindow("ocgo-subq-savant-1.4-free"), 4_194_304);
    assert.equal(getModelContextWindow("ocgo-claude-haiku-5-5"), 1_000_000);
    assert.equal(formatModelLabel("ocgo-qwen4-max", []), "Qwen4 Max");
    assert.equal(formatModelLabel("ocgo-minimax-m3", []), "MiniMax-M3");
    assert.deepEqual(CURATED_OPENCODE_GO_MODELS["claude-haiku-5-5"], {
      displayName: "Claude Haiku 5.5",
      contextWindow: 1_000_000,
    });
    // Live probe: haiku cold (20 + 5983 written) and warm (5983 read) costs.
    const probeCold = estimateTokensCost("ocgo-claude-haiku-5-5", {
      inputTokens: 6003,
      cachedTokens: 0,
      cacheWriteTokens: 5983,
      outputTokens: 79,
      reasoningTokens: 20,
    });
    assert.ok(probeCold !== null);
    assert.ok(Math.abs(probeCold.totalUsd - 0.00079938) < 1e-8, `cold ${probeCold.totalUsd}`);
    assert.ok(Math.abs(probeCold.cacheWriteUsd - 0.000747875) < 1e-12);
    assert.ok(Math.abs(probeCold.newInputUsd - 0.000002) < 1e-12);
    const probeWarm = estimateTokensCost("ocgo-claude-haiku-5-5", {
      inputTokens: 6003,
      cachedTokens: 5983,
      cacheWriteTokens: 0,
      outputTokens: 79,
      reasoningTokens: 20,
    });
    assert.ok(probeWarm !== null);
    assert.ok(Math.abs(probeWarm.totalUsd - 0.00011133) < 1e-12, `warm ${probeWarm.totalUsd}`);
    assert.ok(Math.abs(probeWarm.cachedReadUsd - 0.00005983) < 1e-12);
    assert.equal(probeWarm.cacheWriteUsd, 0);
    // Fallback: models without cacheWritePerM bill writes at input rate.
    const fallback = estimateTokensCost("ocgo-minimax-m3", {
      inputTokens: 1000,
      cachedTokens: 0,
      cacheWriteTokens: 1000,
      outputTokens: 0,
    });
    assert.ok(fallback !== null);
    assert.ok(Math.abs(fallback.cacheWriteUsd - 0.0003) < 1e-12);
    assert.equal(fallback.newInputUsd, 0);
    assert.equal(getModelListPrice("ocgo-minimax-m3")?.cacheWritePerM, undefined);
    assert.equal(getModelListPrice("ocgo-claude-haiku-5-5")?.cacheWritePerM, 0.125);
    // Session summary forwards cache_write_tokens so totals agree with call cost.
    const sessionCache = estimateSessionSummary([
      {
        provider: "opencode-go",
        source: "proxy",
        model: "ocgo-claude-haiku-5-5",
        requests: 1,
        input_tokens: 6003,
        cached_tokens: 0,
        cache_write_tokens: 5983,
        output_tokens: 79,
        reasoning_tokens: 20,
        total_latency_ms: 100,
      },
    ]);
    assert.ok(Math.abs(sessionCache.totalUsd - 0.00079938) < 1e-8);
    assert.ok(Math.abs(sessionCache.cacheWriteUsd - 0.000747875) < 1e-12);
    // OpenCode Go models resolve list-price USD estimates (with effort-suffix stripping & live overrides).
    assert.deepEqual(getModelListPrice("ocgo-deepseek-v4.1-flash"), {
      inputPerM: 0.15,
      cachedPerM: 0.003,
      outputPerM: 0.6,
      contextWindow: 1_000_000,
    });
    assert.deepEqual(getModelListPrice("ocgo-deepseek-v4.1-flash-high"), {
      inputPerM: 0.15,
      cachedPerM: 0.003,
      outputPerM: 0.6,
      contextWindow: 1_000_000,
    });
    const ocgoRevBefore = getLiveOpenCodeGoPriceRevision();
    try {
      setLiveOpenCodeGoModelPrices([
        {
          id: "future-ocgo-model",
          context_window: 512_000,
          input_per_m: 1.25,
          cached_per_m: 0.125,
          cache_write_per_m: 1.5625,
          output_per_m: 5.0,
        },
      ]);
      assert.equal(getLiveOpenCodeGoPriceRevision(), ocgoRevBefore + 1);
      // Identical refresh is a no-op and must not bump revision
      setLiveOpenCodeGoModelPrices([
        {
          id: "future-ocgo-model",
          context_window: 512_000,
          input_per_m: 1.25,
          cached_per_m: 0.125,
          cache_write_per_m: 1.5625,
          output_per_m: 5.0,
        },
      ]);
      assert.equal(getLiveOpenCodeGoPriceRevision(), ocgoRevBefore + 1);
      // Changing a rate bumps revision again
      setLiveOpenCodeGoModelPrices([
        {
          id: "future-ocgo-model",
          context_window: 512_000,
          input_per_m: 1.25,
          cached_per_m: 0.125,
          cache_write_per_m: 1.5625,
          output_per_m: 6.0,
        },
      ]);
      assert.equal(getLiveOpenCodeGoPriceRevision(), ocgoRevBefore + 2);
      assert.deepEqual(getModelListPrice("ocgo-future-ocgo-model"), {
        inputPerM: 1.25,
        cachedPerM: 0.125,
        cacheWritePerM: 1.5625,
        outputPerM: 6.0,
        contextWindow: 512_000,
      });
      // Changing ONLY cache_write_per_m must also bump revision and swap the rate
      setLiveOpenCodeGoModelPrices([
        {
          id: "future-ocgo-model",
          context_window: 512_000,
          input_per_m: 1.25,
          cached_per_m: 0.125,
          cache_write_per_m: 2.0,
          output_per_m: 6.0,
        },
      ]);
      assert.equal(getLiveOpenCodeGoPriceRevision(), ocgoRevBefore + 3);
      assert.equal(getModelListPrice("ocgo-future-ocgo-model")?.cacheWritePerM, 2.0);
    } finally {
      resetLiveOpenCodeGoModelPrices();
    }
    assert.equal(getModelListPrice("ocgo-future-ocgo-model"), null);
  });

  it("resolves bare OpenCode Go IDs with provider='opencode-go', legacy ocgo-* with/without provider, and canonical routing slugs", () => {
    // Bare OpenCode Go IDs with provider = "opencode-go"
    assert.deepEqual(getModelListPrice("deepseek-v4.1-flash", "opencode-go"), {
      inputPerM: 0.15,
      cachedPerM: 0.003,
      outputPerM: 0.6,
      contextWindow: 1_000_000,
    });
    // Provider-scoped lookup prefers OpenCode Go list rates/labels over shared Ollama rates/labels
    assert.deepEqual(getModelListPrice("mimo-v2.6-pro", "opencode-go"), {
      inputPerM: 0.435,
      cachedPerM: 0.003625,
      outputPerM: 0.87,
      contextWindow: 1_048_576,
    });
    assert.deepEqual(getModelListPrice("mimo-v2.6-pro", "ollama"), {
      inputPerM: 0.435,
      cachedPerM: 0.0036,
      outputPerM: 0.87,
      contextWindow: 1_048_576,
    });
    assert.equal(formatModelLabel("deepseek-v4.1-flash", [], null, "opencode-go"), "DeepSeek V4.1 Flash");
    assert.equal(formatModelLabel("hy4", [], null, "opencode-go"), "Hy4");
    assert.equal(formatModelLabel("hy4", [], null, "ollama"), "Hunyuan 4");
    assert.equal(formatModelLabel("future-ocgo-live", [], "Future Ocgo Live", "opencode-go"), "Future Ocgo Live");
    assert.equal(formatModelLabel("future-ocgo-live", [], null, "opencode-go"), "future-ocgo-live");
    assert.equal(getModelContextWindow("iceman-contributor-free", "opencode-go"), 262_144);
    assert.equal(getModelContextWindow("subq-savant-1.4-free", "opencode-go"), 4_194_304);

    // Legacy ocgo-* with and without explicit provider
    for (const prov of [undefined, "opencode-go"] as const) {
      assert.deepEqual(getModelListPrice("ocgo-deepseek-v4.1-flash", prov), {
        inputPerM: 0.15,
        cachedPerM: 0.003,
        outputPerM: 0.6,
        contextWindow: 1_000_000,
      });
      assert.equal(formatModelLabel("ocgo-deepseek-v4.1-flash", [], null, prov), "DeepSeek V4.1 Flash");
      assert.equal(getModelContextWindow("ocgo-iceman-contributor-free", prov), 262_144);
    }

    // Live OpenCode Go pricing resolves for bare future-ocgo-live with provider="opencode-go"
    try {
      setLiveOpenCodeGoModelPrices([
        {
          id: "future-ocgo-live",
          context_window: 512_000,
          input_per_m: 2.0,
          cached_per_m: 0.2,
          output_per_m: 8.0,
        },
      ]);
      assert.deepEqual(getModelListPrice("future-ocgo-live", "opencode-go"), {
        inputPerM: 2.0,
        cachedPerM: 0.2,
        outputPerM: 8.0,
        contextWindow: 512_000,
      });
      assert.equal(getModelContextWindow("future-ocgo-live", "opencode-go"), 512_000);
      const liveCost = estimateTokensCost(
        "future-ocgo-live",
        { inputTokens: 1_000_000, cachedTokens: 0, outputTokens: 100_000 },
        "opencode-go",
      );
      assert.ok(liveCost !== null);
      assert.ok(Math.abs(liveCost.totalUsd - 2.8) < 1e-12);

      // Session and Usage rollups pass row.provider to estimateTokensCost
      const sess = estimateSessionSummary([
        {
          provider: "opencode-go",
          source: "proxy",
          model: "future-ocgo-live",
          requests: 1,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          total_latency_ms: 100,
        },
      ]);
      assert.equal(sess.hasPricedModels, true);
      assert.ok(Math.abs(sess.totalUsd - 2.8) < 1e-12);

      const ocgoUsage: UsageSummary = {
        range: "7d",
        since_utc: "2026-05-09T00:00:00Z",
        totals: {
          label: "",
          requests: 1,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
        },
        buckets: [
          {
            label: "2026-05-15",
            requests: 1,
            input_tokens: 1_000_000,
            cached_tokens: 0,
            output_tokens: 100_000,
            reasoning_tokens: 0,
          },
        ],
        by_model: [
          {
            key: "future-ocgo-live",
            provider: "opencode-go",
            source: "proxy",
            model_display_name: "Future Ocgo Live",
            project_display_name: null,
            model_count: null,
            requests: 1,
            input_tokens: 1_000_000,
            cached_tokens: 0,
            output_tokens: 100_000,
            reasoning_tokens: 0,
            avg_latency_ms: 100,
          },
        ],
        by_provider: [],
        by_project: [],
        by_project_models: [
          {
            project: "agy:proj-ocgo",
            provider: "opencode-go",
            source: "proxy",
            model: "future-ocgo-live",
            input_tokens: 1_000_000,
            cached_tokens: 0,
            output_tokens: 100_000,
            reasoning_tokens: 0,
          },
        ],
      };
      const usageCosts = estimateUsageSummaryCosts(ocgoUsage);
      assert.equal(usageCosts.hasPricedModels, true);
      assert.ok(Math.abs(usageCosts.totalUsd - 2.8) < 1e-12);
      assert.ok(Math.abs((usageCosts.byProjectKey.get("agy:proj-ocgo") ?? 0) - 2.8) < 1e-12);
    } finally {
      resetLiveOpenCodeGoModelPrices();
    }

    // Canonical routing slugs (bare and gemini-api:// prefixed)
    for (const slug of ["ollama--gemma4~c31b~eon", "gemini-api://ollama--gemma4~c31b~eon"]) {
      assert.deepEqual(getModelListPrice(slug), MODEL_LIST_PRICES["gemma4:31b"]);
      assert.equal(getModelContextWindow(slug), 262_144);
      assert.equal(formatModelLabel(slug, []), "Gemma 4 31B");
    }
    for (const slug of ["ocgo--deepseek-v4.1-flash~emax", "gemini-api://ocgo--deepseek-v4.1-flash~emax"]) {
      assert.deepEqual(getModelListPrice(slug), {
        inputPerM: 0.15,
        cachedPerM: 0.003,
        outputPerM: 0.6,
        contextWindow: 1_000_000,
      });
      assert.equal(getModelContextWindow(slug), 1_000_000);
      assert.equal(formatModelLabel(slug, []), "DeepSeek V4.1 Flash");
    }
    assert.deepEqual(getModelListPrice("gemini--gemini-4-hydrogen~ehigh"), MODEL_LIST_PRICES["gemini-4-hydrogen"]);
    assert.deepEqual(getModelListPrice("codex--gpt-6.2-sol~exhigh"), MODEL_LIST_PRICES["gpt-6.2-sol"]);
    assert.deepEqual(getModelListPrice("or--anthropic~sclaude-opus-5.5~ehigh"), MODEL_LIST_PRICES["anthropic/claude-opus-5.5"]);
    assert.equal(formatModelLabel("or--anthropic~sclaude-opus-5.5~ehigh", []), "Claude Opus 5.5");
    assert.equal(getModelListPrice("ollama--bad~z"), null);
    assert.equal(getModelListPrice("ocgo--~emax"), null);

    // Additional ~eoff / ~eon / ~emax / ~0 canonical slug & colliding provider checks
    assert.deepEqual(getModelListPrice("ollama--gemma4~c31b~eoff"), MODEL_LIST_PRICES["gemma4:31b"]);
    assert.deepEqual(getModelListPrice("gemini-api://ocgo--hy4~eon"), {
      inputPerM: 0.834,
      cachedPerM: 0.042,
      outputPerM: 2.501,
      contextWindow: 1_048_576,
    });
    assert.equal(formatModelLabel("ocgo--hy4~eon", []), "Hy4");
    assert.deepEqual(getModelListPrice("glm-5.3", "opencode-go")?.contextWindow, 1_000_000);
    assert.deepEqual(getModelListPrice("glm-5.3", "ollama")?.contextWindow, 1_048_576);
    assert.equal(getModelListPrice("deepseek-v4.1-flash", "ollama"), null);
    assert.equal(getModelListPrice("deepseek-v4.1-flash", "openrouter"), null);
    assert.equal(formatModelLabel("or--z-ai~sglm-5.4~0v1~ehigh", [], "GLM-5.4~v1"), "GLM-5.4~v1");
  });
});

describe("estimateUsageSummaryCosts with cache writes & live price fallback", () => {
  it("bills cache_write_tokens across totals, buckets, by_model, provider, project and project-models", () => {
    const summary: UsageSummary = {
      range: "7d",
      since_utc: "2026-05-09T00:00:00Z",
      totals: { label: "", requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000 },
      buckets: [
        { label: "2026-05-15", requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000 },
      ],
      by_model: [{
        key: "ocgo-claude-haiku-5-5", provider: "opencode-go", source: "proxy", model_display_name: null, project_display_name: null, model_count: null,
        requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000, avg_latency_ms: 100,
      }],
      by_provider: [{
        key: "opencode-go", provider: "opencode-go", source: "proxy", model_display_name: null, project_display_name: null, model_count: 1,
        requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000, avg_latency_ms: 100,
      }],
      by_project: [{
        key: "agy:proj-cw", provider: "opencode-go", source: "proxy", model_display_name: null, project_display_name: "proj-cw", model_count: 1,
        requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000, avg_latency_ms: 100,
      }],
      by_project_models: [{
        project: "agy:proj-cw", provider: "opencode-go", source: "proxy", model: "ocgo-claude-haiku-5-5",
        input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000,
      }],
    };
    const costs = estimateUsageSummaryCosts(summary);
    assert.equal(costs.hasPricedModels, true);
    // ocgo-claude-haiku-5-5: in $0.10/M, cached $0.01/M, cacheWrite $0.125/M, out $0.50/M
    // cached 11.966M*0.01=0.11966; new = 24.012-11.966-11.966=0.08M*0.10=0.008; write 11.966*0.125=1.49575; out 0.476M*0.50=0.238
    assert.ok(Math.abs(costs.cachedReadUsd - 0.11966) < 1e-9, `cachedRead ${costs.cachedReadUsd}`);
    assert.ok(Math.abs(costs.cacheWriteUsd - 1.49575) < 1e-9, `cacheWrite ${costs.cacheWriteUsd}`);
    assert.ok(Math.abs(costs.newInputUsd - 0.008) < 1e-9, `newInput ${costs.newInputUsd}`);
    assert.ok(Math.abs(costs.outputUsd - 0.238) < 1e-9);
    assert.ok(Math.abs(costs.totalUsd - 1.86141) < 1e-9, `total ${costs.totalUsd}`);
    const modelCost = costs.byModelKey.get("opencode-go:proxy:ocgo-claude-haiku-5-5");
    assert.ok(modelCost !== null && modelCost !== undefined);
    assert.ok(Math.abs(modelCost.cacheWriteUsd - 1.49575) < 1e-9);
    assert.ok(Math.abs(modelCost.totalUsd - 1.86141) < 1e-9);
    assert.ok(Math.abs((costs.byProviderKey.get("opencode-go") ?? -1) - 1.86141) < 1e-9);
    assert.ok(Math.abs((costs.byProjectKey.get("agy:proj-cw") ?? -1) - 1.86141) < 1e-9);
    const bucket = costs.bucketCosts[0];
    assert.ok(bucket !== null && bucket !== undefined);
    assert.ok(Math.abs(bucket.cacheWriteUsd - 1.49575) < 1e-9, `bucket write ${bucket.cacheWriteUsd}`);
    assert.ok(Math.abs(bucket.totalUsd - 1.86141) < 1e-9);
    assert.ok(Math.abs(bucket.cachedReadUsd + bucket.cacheWriteUsd + bucket.newInputUsd + bucket.outputUsd - bucket.totalUsd) < 1e-12);
  });

  it("falls back to curated cacheWritePerM when live payload omits cache_write_per_m, respecting explicit 0", () => {
    try {
      setLiveOpenCodeGoModelPrices([{
        id: "claude-haiku-5-5", context_window: 1_000_000, input_per_m: 0.2, cached_per_m: 0.02, output_per_m: 1.0,
      }]);
      assert.equal(getModelListPrice("ocgo-claude-haiku-5-5")?.cacheWritePerM, 0.125);
      assert.equal(getModelListPrice("ocgo-claude-haiku-5-5")?.inputPerM, 0.2);
      const billed = estimateTokensCost("ocgo-claude-haiku-5-5", { inputTokens: 1_000_000, cachedTokens: 0, cacheWriteTokens: 1_000_000, outputTokens: 0 });
      assert.ok(billed !== null);
      assert.ok(Math.abs(billed.cacheWriteUsd - 0.125) < 1e-12);
      // Explicit numeric 0 must be respected, not replaced by fallback
      setLiveOpenCodeGoModelPrices([{
        id: "claude-haiku-5-5", context_window: 1_000_000, input_per_m: 0.2, cached_per_m: 0.02, cache_write_per_m: 0, output_per_m: 1.0,
      }]);
      assert.equal(getModelListPrice("ocgo-claude-haiku-5-5")?.cacheWritePerM, 0);
      const free = estimateTokensCost("ocgo-claude-haiku-5-5", { inputTokens: 1_000_000, cachedTokens: 0, cacheWriteTokens: 1_000_000, outputTokens: 0 });
      assert.ok(free !== null);
      assert.equal(free.cacheWriteUsd, 0);
    } finally {
      resetLiveOpenCodeGoModelPrices();
    }
    assert.equal(getModelListPrice("ocgo-claude-haiku-5-5")?.cacheWritePerM, 0.125);
  });
});
