import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { CURATED_OPENCODE_GO_MODELS } from "../src/catalogs.ts";
import {
  MODEL_LIST_PRICES,
  estimateSessionSummary,
  estimateTokensCost,
  estimateUsageSummaryCosts,
  formatModelLabel,
  formatProviderBadge,
  formatProviderFullName,
  getLiveOpenCodeGoPriceRevision,
  getModelContextWindow,
  getModelListPrice,
  resetLiveOpenCodeGoModelPrices,
  setLiveOpenCodeGoModelPrices,
} from "../src/pricing.ts";
import { type UsageSummary } from "../src/types.ts";

describe("OpenCode Go usage labels & pricing", () => {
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
    assert.equal(formatModelLabel("ocgo-subq-savant-1.5", []), "SubQ Savant 1.5");
    assert.equal(getModelContextWindow("ocgo-subq-savant-1.5"), 4_194_304);
    assert.equal(formatModelLabel("ocgo-subq-savant-1.4", []), "SubQ Savant 1.4");
    assert.equal(getModelContextWindow("ocgo-subq-savant-1.4"), 4_194_304);
    assert.equal(getModelContextWindow("ocgo-claude-haiku-5-5"), 1_000_000);
    assert.equal(formatModelLabel("ocgo-qwen4-max", []), "Qwen4 Max");
    assert.equal(formatModelLabel("ocgo-minimax-m3", []), "MiniMax-M3");
    assert.deepEqual(CURATED_OPENCODE_GO_MODELS["claude-haiku-5-5"], {
      displayName: "Claude Haiku 5.5",
      contextWindow: 1_000_000,
    });
    const curatedKeys = Object.keys(CURATED_OPENCODE_GO_MODELS);
    assert.ok(curatedKeys.indexOf("gpt-6-luna") < 8);
    assert.ok(curatedKeys.indexOf("grok-4.7") < 8);
    assert.ok(curatedKeys.indexOf("gpt-5.6-luna") < curatedKeys.indexOf("beam-contributor"));
    assert.deepEqual(curatedKeys.slice(-6), [
      "claude-haiku-5-5",
      "qwen4-max",
      "qwen3.8-max",
      "qwen3.8-flash",
      "qwen3.7-plus",
      "minimax-m3",
    ]);

    // C2-1: Legacy effort-suffixed OpenCode Go IDs strip effort for display name & context window,
    // while exact literal -max IDs (qwen4-max) match directly before suffix stripping.
    assert.equal(formatModelLabel("ocgo-claude-haiku-5-5-high", []), "Claude Haiku 5.5");
    assert.equal(getModelContextWindow("ocgo-claude-haiku-5-5-high"), 1_000_000);
    assert.equal(formatModelLabel("ocgo-qwen4-max-high", []), "Qwen4 Max");
    assert.equal(getModelContextWindow("ocgo-qwen4-max-high"), 1_000_000);
    assert.equal(formatModelLabel("ocgo-grok-4.7-high", []), "Grok 4.7");
    assert.equal(getModelContextWindow("ocgo-grok-4.7-high"), 500_000);
    assert.equal(formatModelLabel("qwen4-max-high", [], null, "opencode-go"), "Qwen4 Max");

    // Picker/legacy `-off` variants for OpenCode Go `"none"`-capable models (hy4-flash, gpt-6-luna, gpt-5.6-luna)
    // must strip `-off` for pricing, context window, and display label just like `-high` variants.
    assert.deepEqual(getModelListPrice("companion/ocgo-hy4-flash-off"), getModelListPrice("ocgo-hy4-flash-high"));
    assert.equal(getModelContextWindow("companion/ocgo-hy4-flash-off"), 1_048_576);
    assert.equal(formatModelLabel("companion/ocgo-hy4-flash-off", []), "Hy4 Flash");
    assert.deepEqual(getModelListPrice("ocgo-hy4-flash-off"), getModelListPrice("hy4-flash", "opencode-go"));
    assert.equal(formatModelLabel("hy4-flash-off", [], null, "opencode-go"), "Hy4 Flash");
    assert.deepEqual(getModelListPrice("ocgo-gpt-6-luna-off"), getModelListPrice("gpt-6-luna", "opencode-go"));
    assert.equal(formatModelLabel("companion/ocgo-gpt-6-luna-off", []), "GPT-6 Luna");
    assert.deepEqual(getModelListPrice("ocgo-gpt-5.6-luna-off"), getModelListPrice("gpt-5.6-luna", "opencode-go"));
    assert.equal(getModelContextWindow("companion/ocgo-gpt-5.6-luna-off"), 1_050_000);
    assert.equal(formatModelLabel("companion/ocgo-gpt-5.6-luna-off", []), "GPT-5.6 Luna");
    // Non-OpenCode-Go, non-curated `-off`/`-on` IDs must remain unaffected, while curated Ollama bool IDs still strip `-off`.
    assert.equal(getModelListPrice("gemini-helium-off", "gemini"), null);
    assert.equal(formatModelLabel("gemini-helium-off", [], null, "gemini"), "gemini-helium-off");
    assert.equal(getModelListPrice("gemini-helium-on", "gemini"), null);
    assert.equal(formatModelLabel("gemini-helium-on", [], null, "gemini"), "gemini-helium-on");
    assert.deepEqual(getModelListPrice("hy4-off", "ollama"), MODEL_LIST_PRICES["hy4"]);
    assert.deepEqual(getModelListPrice("companion/kimi-k3.1-pro-off"), getModelListPrice("kimi-k3.1-pro"));
    assert.equal(formatModelLabel("companion/kimi-k3.1-pro-off", []), "Kimi K3.1 Pro");
    assert.deepEqual(getModelListPrice("deepseek-v4.1-flash-off", "ollama"), getModelListPrice("deepseek-v4.1-flash", "ollama"));
    assert.equal(formatModelLabel("deepseek-v4.1-flash-off", [], null, "ollama"), "DeepSeek V4.1 Flash");
    assert.deepEqual(getModelListPrice("muse-spark-open-off", "ollama"), getModelListPrice("muse-spark-open", "ollama"));
    assert.equal(formatModelLabel("muse-spark-open-off", [], null, "ollama"), "Muse Spark Open");
    assert.deepEqual(getModelListPrice("deepseek-v4-pro:0813-off", "ollama"), getModelListPrice("deepseek-v4-pro:0813", "ollama"));
    assert.equal(formatModelLabel("deepseek-v4-pro:0813-off", [], null, "ollama"), "DeepSeek V4 Pro");

    // Messages toggle/effort `-off` and `-on` variants for OpenCode Go must also strip suffixes.
    assert.deepEqual(getModelListPrice("companion/ocgo-minimax-m3-off"), getModelListPrice("minimax-m3", "opencode-go"));
    assert.deepEqual(getModelListPrice("companion/ocgo-minimax-m3-on"), getModelListPrice("minimax-m3", "opencode-go"));
    assert.equal(getModelContextWindow("companion/ocgo-minimax-m3-off"), 1_000_000);
    assert.equal(getModelContextWindow("companion/ocgo-minimax-m3-on"), 1_000_000);
    assert.equal(formatModelLabel("companion/ocgo-minimax-m3-off", []), "MiniMax-M3");
    assert.equal(formatModelLabel("companion/ocgo-minimax-m3-on", []), "MiniMax-M3");
    assert.deepEqual(getModelListPrice("companion/ocgo-qwen3.7-plus-off"), getModelListPrice("qwen3.7-plus", "opencode-go"));
    assert.deepEqual(getModelListPrice("companion/ocgo-qwen3.7-plus-on"), getModelListPrice("qwen3.7-plus", "opencode-go"));
    assert.equal(formatModelLabel("companion/ocgo-qwen3.7-plus-off", []), "Qwen3.7 Plus");
    assert.equal(formatModelLabel("companion/ocgo-qwen3.7-plus-on", []), "Qwen3.7 Plus");
    assert.deepEqual(getModelListPrice("companion/ocgo-claude-haiku-5-5-off"), getModelListPrice("claude-haiku-5-5", "opencode-go"));
    assert.equal(getModelContextWindow("companion/ocgo-claude-haiku-5-5-off"), 1_000_000);
    assert.equal(formatModelLabel("companion/ocgo-claude-haiku-5-5-off", []), "Claude Haiku 5.5");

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
        model: "claude-haiku-5-5",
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
    assert.equal(formatModelLabel("hy4", [], null, "ollama"), "Hy4");
    assert.equal(formatModelLabel("mimo-v2.6-pro", [], null, "opencode-go"), "MiMo-V2.6 Pro");
    assert.equal(formatModelLabel("mimo-v2.6-pro", [], null, "ollama"), "MiMo V2.6 Pro");
    assert.equal(formatModelLabel("future-ocgo-live", [], "Future Ocgo Live", "opencode-go"), "Future Ocgo Live");
    assert.equal(formatModelLabel("future-ocgo-live", [], null, "opencode-go"), "future-ocgo-live");
    assert.equal(getModelContextWindow("iceman-contributor-free", "opencode-go"), 262_144);
    assert.equal(getModelContextWindow("subq-savant-1.4-free", "opencode-go"), 4_194_304);
    assert.equal(getModelContextWindow("subq-savant-1.5", "opencode-go"), 4_194_304);
    assert.equal(getModelContextWindow("subq-savant-1.4", "opencode-go"), 4_194_304);
    assert.deepEqual(getModelListPrice("subq-savant-1.5", "opencode-go"), {
      inputPerM: 0.1,
      cachedPerM: 0.01,
      outputPerM: 0.5,
      contextWindow: 4_194_304,
    });

    // C2-2: Unpriced OpenCode Go IDs must never fall through to MODEL_LIST_PRICES or Claude family fallback.
    assert.equal(getModelListPrice("claude-opus-5-5", "opencode-go"), null);
    assert.equal(getModelListPrice("gemini-4-carbon", "opencode-go"), null);
    assert.equal(getModelListPrice("ocgo-claude-opus-5-5"), null);
    assert.equal(getModelListPrice("ocgo--claude-sonnet-99~ehigh"), null);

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

    // Canonical routing slugs (bare, gemini-api://, and C2-3 chained wrapper prefixes)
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
    assert.deepEqual(getModelListPrice("gemini--gemini-helium~ehigh"), MODEL_LIST_PRICES["gemini-helium"]);
    assert.equal(formatModelLabel("gemini--gemini-helium~ehigh", []), "Gemini Helium");
    assert.deepEqual(getModelListPrice("gemini--gemini-4-hydrogen~ehigh"), MODEL_LIST_PRICES["gemini-4-hydrogen"]);
    assert.deepEqual(getModelListPrice("codex--gpt-6.2-sol~exhigh"), MODEL_LIST_PRICES["gpt-6.2-sol"]);
    assert.deepEqual(getModelListPrice("or--anthropic~sclaude-opus-5.5~ehigh"), MODEL_LIST_PRICES["anthropic/claude-opus-5.5"]);
    assert.equal(formatModelLabel("or--anthropic~sclaude-opus-5.5~ehigh", []), "Claude Opus 5.5");
    assert.equal(getModelListPrice("ollama--bad~z"), null);
    assert.equal(getModelListPrice("ocgo--~emax"), null);

    // C2-3: Chained wrapper prefixes strip repeatedly until stable
    assert.equal(
      getModelListPrice("gemini-api://companion/models/ocgo--claude-haiku-5-5~ehigh")?.cacheWritePerM,
      0.125,
    );
    assert.equal(formatModelLabel("models/companion/ocgo--qwen4-max", []), "Qwen4 Max");
    assert.deepEqual(
      getModelListPrice("gemini-api:///models/ollama--gemma4~c31b~eon"),
      MODEL_LIST_PRICES["gemma4:31b"],
    );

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
    assert.deepEqual(getModelListPrice("deepseek-v4.1-flash", "ollama"), MODEL_LIST_PRICES["deepseek-v4.1-flash:1214"]);
    assert.deepEqual(getModelListPrice("deepseek-v4.1-flash", "openrouter"), MODEL_LIST_PRICES["deepseek/deepseek-v4.1-flash-1214"]);
    assert.deepEqual(getModelListPrice("ollama--deepseek-v4.1-flash~ehigh"), MODEL_LIST_PRICES["deepseek-v4.1-flash:1214"]);
    assert.deepEqual(getModelListPrice("or--deepseek-v4.1-flash~ehigh"), MODEL_LIST_PRICES["deepseek/deepseek-v4.1-flash-1214"]);
    assert.equal(getModelContextWindow("ollama--deepseek-v4.1-flash~ehigh"), 1_048_576);
    assert.equal(getModelContextWindow("or--deepseek-v4.1-flash~ehigh"), 1_048_576);
    assert.equal(getModelContextWindow("ocgo--deepseek-v4.1-flash~emax"), 1_000_000);
    assert.equal(getModelListPrice("deepseek-v4.1-flash"), null);
    assert.equal(formatModelLabel("or--z-ai~sglm-5.4~0v1~ehigh", [], "GLM-5.4~v1"), "GLM-5.4~v1");

    // Canonical routing slugs for Messages models (preserving literal -max on ocgo--qwen4-max)
    assert.equal(getModelListPrice("ocgo--claude-haiku-5-5~ehigh")?.cacheWritePerM, 0.125);
    assert.equal(formatModelLabel("ocgo--claude-haiku-5-5~ehigh", []), "Claude Haiku 5.5");
    assert.equal(getModelListPrice("ocgo--qwen4-max")?.cacheWritePerM, 1.875);
    assert.equal(formatModelLabel("ocgo--qwen4-max", []), "Qwen4 Max");
    assert.equal(getModelListPrice("claude-haiku-5-5", "opencode-go")?.cacheWritePerM, 0.125);
    assert.equal(formatModelLabel("minimax-m3", [], null, "opencode-go"), "MiniMax-M3");
    const bareFallback = estimateTokensCost(
      "minimax-m3",
      { inputTokens: 1000, cachedTokens: 0, cacheWriteTokens: 1000, outputTokens: 0 },
      "opencode-go",
    );
    assert.ok(bareFallback !== null);
    assert.ok(Math.abs(bareFallback.cacheWriteUsd - 0.0003) < 1e-12);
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
        key: "claude-haiku-5-5", provider: "opencode-go", source: "proxy", model_display_name: null, project_display_name: null, model_count: null,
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
        project: "agy:proj-cw", provider: "opencode-go", source: "proxy", model: "claude-haiku-5-5",
        input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 396_000, reasoning_tokens: 80_000,
      }],
    };
    const costs = estimateUsageSummaryCosts(summary);
    assert.equal(costs.hasPricedModels, true);
    // claude-haiku-5-5: in $0.10/M, cached $0.01/M, cacheWrite $0.125/M, out $0.50/M
    // cached 11.966M*0.01=0.11966; new = 24.012-11.966-11.966=0.08M*0.10=0.008; write 11.966*0.125=1.49575; out 0.476M*0.50=0.238
    assert.ok(Math.abs(costs.cachedReadUsd - 0.11966) < 1e-9, `cachedRead ${costs.cachedReadUsd}`);
    assert.ok(Math.abs(costs.cacheWriteUsd - 1.49575) < 1e-9, `cacheWrite ${costs.cacheWriteUsd}`);
    assert.ok(Math.abs(costs.newInputUsd - 0.008) < 1e-9, `newInput ${costs.newInputUsd}`);
    assert.ok(Math.abs(costs.outputUsd - 0.238) < 1e-9);
    assert.ok(Math.abs(costs.totalUsd - 1.86141) < 1e-9, `total ${costs.totalUsd}`);
    const modelCost = costs.byModelKey.get("opencode-go:proxy:claude-haiku-5-5");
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
