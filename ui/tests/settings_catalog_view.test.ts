import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import {
  CURATED_CODEX_MODEL_CATALOG,
  CURATED_MODEL_CATALOG,
  CURATED_OLLAMA_MODEL_CATALOG,
} from "../src/catalogs.ts";
import { createTooltipController } from "../src/dom.ts";
import { buildMonitorView } from "../src/monitor.ts";
import { getModelListPrice } from "../src/pricing.ts";
import type { SettingsSnapshot, UsageSummary } from "../src/types.ts";
import { buildUsageView } from "../src/usage.ts";
import { loadActiveSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeElement, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("Provider catalog formatting, Monitor/Usage rendering & tooltips", () => {
  it("renders Ollama Monitor and Usage views with Ollama badge, 262K context window, list price USD estimates, cache savings, and Ollama Cloud provider", () => {
    const base = loadActiveSnapshot();
    const ollamaStats = {
      usage: {
        requests: 1,
        prompt_tokens: 10_000,
        cached_tokens: 0,
        output_tokens: 500,
        reasoning_tokens: 100,
        cache_hit_ratio: 0,
      },
      proxy_rss_bytes: 25_000_000,
      max_context_tokens: null,
      recent_calls: [
        {
          timestamp_ms: 1_747_300_000_000,
          provider: "ollama",
          source: "proxy",
          model: "gemma4:31b",
          input_tokens: 10_000,
          cached_tokens: 0,
          output_tokens: 500,
          reasoning_tokens: 100,
          latency_ms: 420,
          cold_start: true,
          cache_break: false,
        },
      ],
      by_model: [
        {
          provider: "ollama",
          source: "proxy",
          model: "gemma4:31b",
          requests: 1,
          input_tokens: 10_000,
          cached_tokens: 0,
          output_tokens: 500,
          reasoning_tokens: 100,
          total_latency_ms: 420,
        },
      ],
    };
    const snap: SettingsSnapshot = {
      ...base,
      supported_ollama_models: [],
      stats: ollamaStats,
    };
    const monFrag = buildMonitorView(makeState({ snapshot: snap }));
    const monHost = env.document.createElement("div");
    monHost.append(monFrag as unknown as FakeElement);
    assert.equal(monHost.querySelector(".mon-model-hdr .tag")?.textContent, "Ollama");
    assert.equal(monHost.querySelector(".mon-model-name")?.textContent, "Gemma 4 31B");
    assert.equal(monHost.querySelector(".hero-sub")?.textContent, "of 262K");
    // 10K input ($0.14/1M) + 600 output+reasoning ($0.40/1M) = $0.00164 -> ≈ <$0.01
    assert.equal(monHost.querySelector(".cost-foot-hdr span")?.textContent, "Est. cost");
    assert.equal(monHost.querySelector(".cost-foot-val")?.textContent, "\u2248 <$0.01");

    const usageSummary: UsageSummary = {
      range: "7d",
      since_utc: "2026-05-09T00:00:00Z",
      totals: {
        label: "",
        requests: 1,
        input_tokens: 10_000,
        cached_tokens: 0,
        output_tokens: 500,
        reasoning_tokens: 100,
      },
      buckets: [],
      by_model: [
        {
          key: "gemma4:31b",
          provider: "ollama",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 1,
          input_tokens: 10_000,
          cached_tokens: 0,
          output_tokens: 500,
          reasoning_tokens: 100,
          avg_latency_ms: 420,
        },
      ],
      by_provider: [
        {
          key: "ollama",
          provider: "ollama",
          source: null,
          model_display_name: null,
          project_display_name: null,
          model_count: 1,
          requests: 1,
          input_tokens: 10_000,
          cached_tokens: 0,
          output_tokens: 500,
          reasoning_tokens: 100,
          avg_latency_ms: 420,
        },
      ],
      by_project: [],
      by_project_models: [],
    };
    const provHost = env.document.createElement("div");
    provHost.append(
      buildUsageView(
        makeState({ snapshot: snap, usageSummary, usageUnit: "usd", usageGroup: "provider" }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(provHost.querySelector(".breakdown-list .bk-name")?.textContent, "Ollama Cloud");
    assert.equal(provHost.querySelector(".breakdown-list .bk-val")?.textContent, "\u2248 <$0.01");

    const modHost = env.document.createElement("div");
    modHost.append(
      buildUsageView(
        makeState({ snapshot: snap, usageSummary, usageUnit: "tok", usageGroup: "model" }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(modHost.querySelector(".breakdown-list .tag")?.textContent, "Ollama");
    assert.equal(modHost.querySelector(".breakdown-list .bk-name-text")?.textContent, "Gemma 4 31B");

    // Richer Ollama Cloud session with thinking-effort suffix, cache savings, and project breakdown
    // kimi-k3.1-pro ($2.00 / $0.20 / $10.00): 1M input (600K cached, 400K new) + 150K out = $0.12 + $0.80 + $1.50 = $2.42; saved = $1.08
    // gemma4:31b-on ($0.14 / $0.05 / $0.40): 1M input (400K cached, 600K new) + 500K out = $0.02 + $0.084 + $0.20 = $0.304; saved = $0.036
    const richSnap: SettingsSnapshot = {
      ...base,
      stats: {
        usage: {
          requests: 3,
          prompt_tokens: 2_000_000,
          cached_tokens: 1_000_000,
          output_tokens: 600_000,
          reasoning_tokens: 50_000,
          cache_hit_ratio: 0.5,
        },
        proxy_rss_bytes: 25_000_000,
        max_context_tokens: 1_000_000,
        recent_calls: [
          {
            timestamp_ms: 1_747_300_000_000,
            provider: "ollama",
            source: "proxy",
            model: "companion/kimi-k3.1-pro-medium",
            input_tokens: 1_000_000,
            cached_tokens: 600_000,
            output_tokens: 100_000,
            reasoning_tokens: 50_000,
            latency_ms: 520,
            cold_start: false,
            cache_break: false,
          },
        ],
        by_model: [
          {
            provider: "ollama",
            source: "proxy",
            model: "companion/kimi-k3.1-pro-medium",
            requests: 2,
            input_tokens: 1_000_000,
            cached_tokens: 600_000,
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
            cached_tokens: 400_000,
            output_tokens: 500_000,
            reasoning_tokens: 0,
            total_latency_ms: 400,
          },
        ],
      },
    };
    const richMonHost = env.document.createElement("div");
    richMonHost.append(buildMonitorView(makeState({ snapshot: richSnap })) as unknown as FakeElement);
    assert.equal(richMonHost.querySelector(".cost-foot-hdr span")?.textContent, "Est. cost");
    assert.equal(richMonHost.querySelector(".cost-foot-val")?.textContent, "\u2248 $2.72");
    const richMonRows = richMonHost.querySelectorAll(".card")[1].querySelectorAll(".bk-val");
    assert.equal(richMonRows[0]?.textContent, "\u2248 $2.42 \u00b7 89%");
    assert.equal(richMonRows[1]?.textContent, "\u2248 $0.30 \u00b7 11%");

    const richUsage: UsageSummary = {
      range: "7d",
      since_utc: "2026-05-09T00:00:00Z",
      totals: {
        label: "",
        requests: 3,
        input_tokens: 2_000_000,
        cached_tokens: 1_000_000,
        output_tokens: 600_000,
        reasoning_tokens: 50_000,
      },
      buckets: [],
      by_model: [
        {
          key: "companion/kimi-k3.1-pro-medium",
          provider: "ollama",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 600_000,
          output_tokens: 100_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 450,
        },
        {
          key: "gemma4:31b-on",
          provider: "ollama",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 1,
          input_tokens: 1_000_000,
          cached_tokens: 400_000,
          output_tokens: 500_000,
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
          output_tokens: 600_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 433,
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
          output_tokens: 600_000,
          reasoning_tokens: 50_000,
          avg_latency_ms: 433,
        },
      ],
      by_project_models: [
        {
          project: "agy:proj-ollama",
          provider: "ollama",
          source: "proxy",
          model: "companion/kimi-k3.1-pro-medium",
          input_tokens: 1_000_000,
          cached_tokens: 600_000,
          output_tokens: 100_000,
          reasoning_tokens: 50_000,
        },
        {
          project: "agy:proj-ollama",
          provider: "ollama",
          source: "proxy",
          model: "gemma4:31b-on",
          input_tokens: 1_000_000,
          cached_tokens: 400_000,
          output_tokens: 500_000,
          reasoning_tokens: 0,
        },
      ],
    };

    const richProvHost = env.document.createElement("div");
    richProvHost.append(
      buildUsageView(
        makeState({
          snapshot: richSnap,
          usageSummary: richUsage,
          usageUnit: "usd",
          usageGroup: "provider",
        }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(richProvHost.querySelector(".hero-val")?.textContent, "\u2248 $2.72");
    assert.equal(richProvHost.querySelector(".hero-sub")?.textContent, "est. list price");
    assert.ok(richProvHost.querySelector(".bk-meta")?.textContent?.includes("\u2248 $1.12 saved"));
    assert.equal(richProvHost.querySelector(".breakdown-list .bk-name")?.textContent, "Ollama Cloud");
    assert.equal(richProvHost.querySelector(".breakdown-list .bk-val")?.textContent, "\u2248 $2.72");

    const richModHost = env.document.createElement("div");
    richModHost.append(
      buildUsageView(
        makeState({
          snapshot: richSnap,
          usageSummary: richUsage,
          usageUnit: "usd",
          usageGroup: "model",
        }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    const richModVals = richModHost.querySelectorAll(".breakdown-list .bk-val");
    assert.equal(richModVals[0]?.textContent, "\u2248 $2.42");
    assert.equal(richModVals[1]?.textContent, "\u2248 $0.30");

    const richProjHost = env.document.createElement("div");
    richProjHost.append(
      buildUsageView(
        makeState({
          snapshot: richSnap,
          usageSummary: richUsage,
          usageUnit: "usd",
          usageGroup: "project",
        }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(richProjHost.querySelector(".breakdown-list .bk-name")?.textContent, "proj-ollama");
    assert.equal(richProjHost.querySelector(".breakdown-list .bk-val")?.textContent, "\u2248 $2.72");
  });

  it("renders OpenRouter Monitor and Usage model labels without (OpenRouter) suffix alongside OpenRouter badge", () => {
    const base = loadActiveSnapshot();
    const orSnap: SettingsSnapshot = {
      ...base,
      stats: {
        usage: {
          requests: 1,
          prompt_tokens: 1_000,
          cached_tokens: 0,
          output_tokens: 200,
          reasoning_tokens: 0,
          cache_hit_ratio: 0,
        },
        proxy_rss_bytes: 25_000_000,
        max_context_tokens: null,
        recent_calls: [
          {
            timestamp_ms: 1_747_300_000_000,
            provider: "openrouter",
            source: "proxy",
            model: "anthropic/claude-opus-5.5",
            input_tokens: 1_000,
            cached_tokens: 0,
            output_tokens: 200,
            reasoning_tokens: 0,
            latency_ms: 350,
            cold_start: true,
            cache_break: false,
          },
        ],
        by_model: [
          {
            provider: "openrouter",
            source: "proxy",
            model: "anthropic/claude-opus-5.5",
            requests: 1,
            input_tokens: 1_000,
            cached_tokens: 0,
            output_tokens: 200,
            reasoning_tokens: 0,
            total_latency_ms: 350,
          },
        ],
      },
    };
    const monHost = env.document.createElement("div");
    monHost.append(buildMonitorView(makeState({ snapshot: orSnap })) as unknown as FakeElement);
    assert.equal(monHost.querySelector(".mon-model-hdr .tag")?.textContent, "OpenRouter");
    assert.equal(monHost.querySelector(".mon-model-name")?.textContent, "Claude Opus 5.5");

    const orUsage: UsageSummary = {
      range: "7d",
      since_utc: "2026-05-09T00:00:00Z",
      totals: {
        label: "",
        requests: 1,
        input_tokens: 1_000,
        cached_tokens: 0,
        output_tokens: 200,
        reasoning_tokens: 0,
      },
      buckets: [],
      by_model: [
        {
          key: "anthropic/claude-opus-5.5",
          provider: "openrouter",
          source: "proxy",
          model_display_name: null,
          project_display_name: null,
          model_count: null,
          requests: 1,
          input_tokens: 1_000,
          cached_tokens: 0,
          output_tokens: 200,
          reasoning_tokens: 0,
          avg_latency_ms: 350,
        },
      ],
      by_provider: [],
      by_project: [],
      by_project_models: [],
    };
    const modHost = env.document.createElement("div");
    modHost.append(
      buildUsageView(
        makeState({ snapshot: orSnap, usageSummary: orUsage, usageUnit: "tok", usageGroup: "model" }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(modHost.querySelector(".breakdown-list .tag")?.textContent, "OpenRouter");
    assert.equal(modHost.querySelector(".breakdown-list .bk-name-text")?.textContent, "Claude Opus 5.5");

    // Historical OpenRouter DeepSeek snapshot with picker suffix in model_display_name renders suffix-free
    const legacyOrUsage: UsageSummary = {
      ...orUsage,
      by_model: [
        {
          key: "deepseek/deepseek-v4.1-flash",
          provider: "openrouter",
          source: "proxy",
          model_display_name: "deepseek/deepseek-v4.1-flash (OpenRouter)",
          project_display_name: null,
          model_count: null,
          requests: 2,
          input_tokens: 10_000,
          cached_tokens: 2_000,
          output_tokens: 500,
          reasoning_tokens: 0,
          avg_latency_ms: 280,
        },
      ],
    };
    const legacyOrHost = env.document.createElement("div");
    legacyOrHost.append(
      buildUsageView(
        makeState({ snapshot: orSnap, usageSummary: legacyOrUsage, usageUnit: "tok", usageGroup: "model" }),
        { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} },
      ) as unknown as FakeElement,
    );
    assert.equal(legacyOrHost.querySelector(".breakdown-list .tag")?.textContent, "OpenRouter");
    assert.equal(legacyOrHost.querySelector(".breakdown-list .bk-name-text")?.textContent, "DeepSeek V4.1 Flash");
  });

  it("createTooltipController attaches aria-describedby dynamically only on the active chip", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const chipA = env.document.createElement("button");
    const chipB = env.document.createElement("button");
    container.append(chipA, chipB);

    const tooltip = createTooltipController(container as unknown as HTMLElement);
    assert.equal(chipA.getAttribute("aria-describedby"), null);
    assert.equal(chipB.getAttribute("aria-describedby"), null);

    tooltip.show(chipA as unknown as HTMLElement, CURATED_MODEL_CATALOG[0]);
    assert.equal(chipA.getAttribute("aria-describedby"), "model-tooltip");
    assert.equal(chipB.getAttribute("aria-describedby"), null);

    // Moving to chipB clears chipA
    tooltip.show(chipB as unknown as HTMLElement, CURATED_MODEL_CATALOG[1]);
    assert.equal(chipA.getAttribute("aria-describedby"), null);
    assert.equal(chipB.getAttribute("aria-describedby"), "model-tooltip");

    // scheduleHide clears aria-describedby when timer fires
    tooltip.scheduleHide();
    assert.equal(chipB.getAttribute("aria-describedby"), "model-tooltip");
    env.flushTimers();
    assert.equal(chipB.getAttribute("aria-describedby"), null);

    // hideNow & destroy clear aria-describedby immediately
    tooltip.show(chipA as unknown as HTMLElement, CURATED_MODEL_CATALOG[0]);
    tooltip.hideNow();
    assert.equal(chipA.getAttribute("aria-describedby"), null);

    tooltip.show(chipB as unknown as HTMLElement, CURATED_MODEL_CATALOG[1]);
    tooltip.destroy();
    assert.equal(chipB.getAttribute("aria-describedby"), null);
  });

  it("curated Ollama catalog carries verified publishers while Gemini and Codex catalogs omit publisher", () => {
    assert.deepEqual(
      CURATED_OLLAMA_MODEL_CATALOG.map((m) => [m.id, m.publisher]),
      [
        ["deepseek-v4-pro:0813", "DeepSeek"],
        ["deepseek-v4.1-flash", "DeepSeek"],
        ["gemma4:31b", "Google"],
        ["glm-5.3", "Z.ai"],
        ["glm-5.3-flash", "Z.ai"],
        ["gpt-oss:120b", "OpenAI"],
        ["hy4", "Tencent"],
        ["kimi-k3.1-pro", "Moonshot AI"],
        ["mimo-v2.6-pro", "Xiaomi"],
        ["minimax-m3.1-flash", "MiniMax"],
        ["mistral-large-4", "Mistral AI"],
        ["muse-spark-open", "Meta"],
      ],
    );
    const labels = CURATED_OLLAMA_MODEL_CATALOG.map((m) => m.label);
    const sorted = [...labels].sort((a, b) => a.localeCompare(b, "en", { sensitivity: "base" }));
    assert.deepEqual(labels, sorted, "CURATED_OLLAMA_MODEL_CATALOG must be sorted A-Z by label");
    for (const model of CURATED_OLLAMA_MODEL_CATALOG) {
      assert.ok(model.publisher && model.publisher.trim().length > 0, `${model.id} publisher`);
    }
    for (const model of [...CURATED_MODEL_CATALOG, ...CURATED_CODEX_MODEL_CATALOG]) {
      assert.equal(model.publisher, undefined, `${model.id} must omit publisher`);
    }
  });

  it("createTooltipController showInfo omits .tip-sub when publisher is absent or blank and trims valid values", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const chipA = env.document.createElement("button");
    container.append(chipA);

    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const tipEl = env.document.getElementById("model-tooltip")!;

    tooltip.showInfo(chipA as unknown as HTMLElement, { title: "No pub", desc: "Desc" });
    assert.equal(tipEl.querySelector(".tip-sub"), null);
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-desc"],
    );

    tooltip.showInfo(chipA as unknown as HTMLElement, {
      title: "Blank pub",
      publisher: "   ",
      desc: "Desc",
    });
    assert.equal(tipEl.querySelector(".tip-sub"), null);

    tooltip.showInfo(chipA as unknown as HTMLElement, {
      title: "With pub",
      publisher: "  Tencent  ",
      desc: "Desc",
    });
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Tencent");
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-sub", "tip-desc"],
    );

    tooltip.destroy();
  });

  it("createTooltipController renders a list price table only for priced models", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const chip = env.document.createElement("button");
    container.append(chip);

    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const tipEl = env.document.getElementById("model-tooltip")!;
    const cells = (): Array<[string | undefined, string | undefined]> =>
      tipEl.querySelectorAll(".tip-price-cell").map((cell) => [
        cell.querySelector(".k")?.textContent,
        cell.querySelector(".v")?.textContent,
      ]);

    const kimi = CURATED_OLLAMA_MODEL_CATALOG.find((m) => m.id === "kimi-k3.1-pro");
    assert.ok(kimi);
    tooltip.show(chip as unknown as HTMLElement, kimi);
    assert.equal(tipEl.querySelector(".tip-price-cap")?.textContent, "list price");
    assert.equal(tipEl.querySelector(".tip-price-unit")?.textContent, "USD / 1M tok");
    assert.deepEqual(cells(), [
      ["in", "$2.00"],
      ["cached", "$0.20"],
      ["out", "$10.00"],
    ]);
    assert.equal(tipEl.children.at(-1)?.className, "tip-price");

    // Sub-cent cached rates keep significant digits.
    const mimo = CURATED_OLLAMA_MODEL_CATALOG.find((m) => m.id === "mimo-v2.6-pro");
    assert.ok(mimo);
    tooltip.show(chip as unknown as HTMLElement, mimo);
    assert.deepEqual(cells(), [
      ["in", "$0.44"],
      ["cached", "$0.0036"],
      ["out", "$0.87"],
    ]);

    // Canonical Ollama DeepSeek V4.1 Flash resolves provider-scoped Ollama Cloud rates in tooltip
    const dsOllama = CURATED_OLLAMA_MODEL_CATALOG.find((m) => m.id === "deepseek-v4.1-flash");
    assert.ok(dsOllama);
    tooltip.show(chip as unknown as HTMLElement, dsOllama);
    assert.deepEqual(cells(), [
      ["in", "$0.30"],
      ["cached", "$0.006"],
      ["out", "$1.20"],
    ]);

    // Every provider with a published rate shows the card, not just Ollama.
    const gemini = CURATED_MODEL_CATALOG[0];
    assert.ok(getModelListPrice(gemini.id));
    tooltip.show(chip as unknown as HTMLElement, gemini);
    assert.deepEqual(cells(), [
      ["in", "$4.00"],
      ["cached", "$0.20"],
      ["out", "$20.00"],
    ]);

    const helium = CURATED_MODEL_CATALOG.find((m) => m.id === "gemini-helium");
    assert.ok(helium);
    tooltip.show(chip as unknown as HTMLElement, helium);
    assert.deepEqual(cells(), [
      ["in", "$1.50"],
      ["cached", "$0.08"],
      ["out", "$7.50"],
    ]);

    // A model with no list price drops the block entirely (custom base_url endpoints).
    tooltip.show(chip as unknown as HTMLElement, {
      id: "custom-endpoint-model",
      label: "Custom",
      displayName: "Custom",
      defaultOn: false,
      desc: "User-supplied endpoint.",
      meta: "128K context",
    });
    assert.equal(tipEl.querySelector(".tip-price"), null);

    // showInfo callers that pass no price keep the previous node list.
    tooltip.showInfo(chip as unknown as HTMLElement, { title: "No price", desc: "Desc" });
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-desc"],
    );

    tooltip.destroy();
  });
});
