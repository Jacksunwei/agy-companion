import fs from "node:fs";
import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import type { UsageSummary } from "../src/types.ts";
import { buildUsageView, computeUsageSignature } from "../src/usage.ts";
import { createInitialAppState } from "../src/state.ts";
import { createTooltipController } from "../src/dom.ts";
import { estimateUsageSummaryCosts } from "../src/pricing.ts";
import { loadUsage7d, makeState } from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("buildUsageView filters, states & breakdowns", () => {
  const makeActions = () => {
    const events: string[] = [];
    return {
      events,
      actions: {
        onSelectRange: (r: string) => events.push(`range:${r}`),
        onSelectUnit: (u: string) => events.push(`unit:${u}`),
        onSelectGroup: (g: string) => events.push(`group:${g}`),
      },
    };
  };

  it("renders loading, error, and range-specific empty states and wires filter callbacks", () => {
    const { actions, events } = makeActions();

    const loadingHost = env.document.createElement("div");
    loadingHost.append(
      buildUsageView(makeState({ usageLoading: true, usageSummary: null }), actions) as unknown as FakeElement,
    );
    assert.ok(loadingHost.textContent.includes("Loading usage history"));

    // Click Today and Tokens filters
    const filterButtons = loadingHost.querySelectorAll(".usage-filters button");
    assert.equal(filterButtons.length, 5);
    filterButtons[0].click(); // Today -> 1d
    filterButtons[2].click(); // 30 days -> 30d
    filterButtons[4].click(); // Tokens -> tok
    assert.deepEqual(events, ["range:1d", "range:30d", "unit:tok"]);

    const errHost = env.document.createElement("div");
    errHost.append(
      buildUsageView(makeState({ usageError: "DB locked", usageSummary: null }), actions) as unknown as FakeElement,
    );
    assert.ok(errHost.textContent.includes("Unable to load usage history"));
    assert.ok(errHost.textContent.includes("DB locked"));

    for (const [range, phrase] of [
      ["1d", "today"],
      ["7d", "in the last 7 days"],
      ["30d", "in the last 30 days"],
    ] as const) {
      const emptyHost = env.document.createElement("div");
      emptyHost.append(
        buildUsageView(makeState({ usageRange: range, usageSummary: null }), actions) as unknown as FakeElement,
      );
      assert.ok(emptyHost.textContent.includes("No usage recorded yet"));
      assert.ok(emptyHost.textContent.includes(phrase));
    }

    // Populated cold-miss: keep previous summary cards visible while usageLoading is true
    const keptHost = env.document.createElement("div");
    keptHost.append(
      buildUsageView(
        makeState({ usageRange: "30d", usageLoading: true, usageSummary: loadUsage7d() }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.equal(keptHost.textContent.includes("Loading usage history"), false);
    assert.ok(keptHost.querySelector(".hero-val")?.textContent.startsWith("\u2248 $"));
    assert.equal(
      keptHost.querySelector('button[data-usage-ctrl="range:30d"]')?.getAttribute("aria-pressed"),
      "true",
    );

    // Guardrail 2: empty summary kept from 1d while switching to 30d must describe "today", not "in the last 30 days"
    const empty1d = {
      ...loadUsage7d(),
      range: "1d" as const,
      totals: {
        label: "",
        requests: 0,
        input_tokens: 0,
        cached_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
      },
    };
    const emptyKeptHost = env.document.createElement("div");
    emptyKeptHost.append(
      buildUsageView(
        makeState({ usageRange: "30d", usageLoading: true, usageSummary: empty1d }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.ok(emptyKeptHost.textContent.includes("No requests logged today."));
    assert.equal(emptyKeptHost.textContent.includes("in the last 30 days"), false);
  });

  it("renders populated $ vs Tokens hero, 7 daily bars, and Model vs Provider breakdown", () => {
    const usage = loadUsage7d();
    const { actions, events } = makeActions();

    // $ + Model view
    const usdHost = env.document.createElement("div");
    usdHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: usage }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.ok(usdHost.querySelector(".hero-val")?.textContent.startsWith("\u2248 $"));
    assert.equal(usdHost.querySelector(".hero-sub")?.textContent, "est. list price");
    assert.equal(usdHost.querySelectorAll(".daily-bars .dbar-col").length, 7);
    assert.equal(usdHost.querySelectorAll(".daily-bars .dbar-stack.is-empty").length, 5);
    assert.ok(usdHost.querySelector(".daily-chart-hdr")?.textContent.includes("Peak May 15"));
    assert.ok(usdHost.querySelectorAll(".daily-axis span").length >= 2);
    assert.equal(usdHost.querySelectorAll(".breakdown-list .bk-row-top").length, 3);

    // Semantic card headings (no redundant region aria-label), accessible chart table, and data-usage-ctrl tags
    const usageCards = usdHost.querySelectorAll("section.card");
    assert.equal(usageCards.length, 2);
    assert.equal(usageCards[0].getAttribute("aria-label"), null);
    assert.equal(usageCards[1].getAttribute("aria-label"), null);
    assert.equal(usageCards[0].querySelector("h2.visually-hidden")?.textContent, "Usage summary");
    assert.equal(usageCards[1].querySelector("h2.visually-hidden")?.textContent, "Usage breakdown");
    const chartTable = usdHost.querySelector("table.visually-hidden");
    assert.ok(chartTable, "Expected visually-hidden table alternative for .daily-bars");
    assert.equal(chartTable.querySelector("caption")?.textContent, "Last 7 days usage");
    assert.equal(chartTable.querySelectorAll("tbody tr").length, 7);
    assert.deepEqual(
      usdHost.querySelectorAll("button[data-usage-ctrl]").map((b) => b.getAttribute("data-usage-ctrl")),
      [
        "range:1d",
        "range:7d",
        "range:30d",
        "unit:usd",
        "unit:tok",
        "group:provider",
        "group:project",
        "group:model",
      ],
    );
    assert.equal(
      computeUsageSignature(makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: usage })),
      computeUsageSignature(makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: usage })),
    );
    assert.notEqual(
      computeUsageSignature(makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: usage })),
      computeUsageSignature(makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "model", usageSummary: usage })),
    );

    // Default initial breakdown group is provider
    assert.equal(createInitialAppState().usageGroup, "provider");

    // Click Provider and Project switchers (usdHost has usageGroup: "model" -> index 2)
    const groupButtons = usdHost.querySelectorAll('[aria-label="Breakdown grouping"] button');
    assert.equal(groupButtons.length, 3);
    assert.equal(groupButtons[0].getAttribute("aria-pressed"), "false");
    assert.equal(groupButtons[1].getAttribute("aria-pressed"), "false");
    assert.equal(groupButtons[2].getAttribute("aria-pressed"), "true");
    groupButtons[0].click();
    groupButtons[1].click();
    assert.deepEqual(events, ["group:provider", "group:project"]);

    // Tokens + Provider view
    const tokHost = env.document.createElement("div");
    tokHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "provider", usageSummary: usage }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.equal(tokHost.querySelector(".hero-val")?.textContent, "4.3K");
    assert.equal(tokHost.querySelector(".hero-sub")?.textContent, "total tokens");
    const provNames = tokHost
      .querySelectorAll(".breakdown-list .bk-name")
      .map((n) => n.textContent);
    assert.deepEqual(provNames, ["Google AI Studio", "Antigravity"]);

    // Usage By model: built-in Antigravity (including Claude & legacy vertex_claude) vs proxy AI Studio & Codex
    const mixedModelUsage: UsageSummary = {
      ...usage,
      by_model: [
        {
          ...usage.by_model[0],
          key: "claude-sonnet-5-5-medium",
          provider: "antigravity",
          source: "builtin",
          model_display_name: "Claude Sonnet 5.5 (Medium)",
        },
        {
          ...usage.by_model[0],
          key: "claude-opus-5-5",
          provider: "vertex_claude",
          source: "builtin",
          model_display_name: "Claude Opus 5.5",
        },
        {
          ...usage.by_model[0],
          key: "gemini-4-neon",
          provider: "gemini",
          source: "proxy",
        },
        {
          ...usage.by_model[0],
          key: "gpt-6.2-sol",
          provider: "openai-codex",
          source: "proxy",
        },
      ],
    };
    const mixedModelHost = env.document.createElement("div");
    mixedModelHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "model", usageSummary: mixedModelUsage }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      mixedModelHost.querySelectorAll(".breakdown-list .bk-name .tag").map((n) => n.textContent),
      ["Antigravity", "Antigravity", "AI Studio", "OpenAI Codex"],
    );
    assert.deepEqual(
      mixedModelHost.querySelectorAll(".breakdown-list .bk-name .tag").map((n) => n.className),
      ["tag", "tag", "tag tag-brand", "tag tag-brand"],
    );

    // Usage By provider: Antigravity + legacy vertex_claude/vertex_openai map to Antigravity; proxy backends stay distinct
    const vertexUsage: UsageSummary = {
      ...usage,
      by_provider: [
        { ...usage.by_provider[0], key: "antigravity", provider: "antigravity", source: "builtin" },
        { ...usage.by_provider[0], key: "vertex_claude", provider: "vertex_claude", source: null },
        { ...usage.by_provider[1], key: "vertex_openai", provider: "vertex_openai", source: null },
        { ...usage.by_provider[0], key: "gemini", provider: "gemini", source: "proxy" },
        { ...usage.by_provider[1], key: "openai-codex", provider: "openai-codex", source: "proxy" },
      ],
    };
    const vertexHost = env.document.createElement("div");
    vertexHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "provider", usageSummary: vertexUsage }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      vertexHost.querySelectorAll(".breakdown-list .bk-name").map((n) => n.textContent),
      ["Antigravity", "Antigravity", "Google AI Studio", "Antigravity", "OpenAI Codex"],
    );
  });

  it("sorts Usage Provider and Model breakdowns by cost desc in $ mode, total tokens desc in Tokens mode, and handles mixed/unpriced/missing/frozen edge cases", () => {
    const base = loadUsage7d();
    const { actions } = makeActions();

    // 1. Screenshot cost-vs-token inversion + reasoning_tokens + missing-in-by_model provider + immutability
    const byModel = Object.freeze([
      // Antigravity: highest input_tokens (100M), 83% cached, cheaper Hydrogen model -> ~$35.33
      Object.freeze({
        key: "gemini-4-hydrogen",
        provider: "antigravity",
        source: "builtin",
        model_count: null,
        requests: 6709,
        input_tokens: 100_000_000,
        cached_tokens: 83_000_000,
        output_tokens: 500_000,
        reasoning_tokens: 0,
        avg_latency_ms: 420,
      }),
      // Google AI Studio: lower input_tokens (40M), 46% cached, Carbon model + reasoning -> ~$121.08
      Object.freeze({
        key: "gemini-4-carbon",
        provider: "gemini",
        source: "proxy",
        model_count: null,
        requests: 2660,
        input_tokens: 40_000_000,
        cached_tokens: 18_400_000,
        output_tokens: 1_000_000,
        reasoning_tokens: 550_000,
        avg_latency_ms: 850,
      }),
      // OpenAI Codex: low input (10M), 94% cached, GPT-6.2 Sol -> ~$2.64
      Object.freeze({
        key: "gpt-6.2-sol",
        provider: "openai-codex",
        source: "proxy",
        model_count: null,
        requests: 427,
        input_tokens: 10_000_000,
        cached_tokens: 9_400_000,
        output_tokens: 50_000,
        reasoning_tokens: 0,
        avg_latency_ms: 510,
      }),
      // Unpriced model with huge tokens (60M in + 50M out = 110M total) -> sorts last in $ with 0% bar, first in Tokens!
      Object.freeze({
        key: "custom-unpriced-v1",
        provider: "custom",
        source: "proxy",
        model_count: null,
        requests: 12,
        input_tokens: 60_000_000,
        cached_tokens: 0,
        output_tokens: 50_000_000,
        reasoning_tokens: 0,
        avg_latency_ms: 300,
      }),
      // Priced $0.00 row (0 tokens) -> sorts before unpriced in $ mode with 0% bar
      Object.freeze({
        key: "gemini-3.8-flash",
        provider: "gemini",
        source: "direct",
        model_count: null,
        requests: 1,
        input_tokens: 0,
        cached_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        avg_latency_ms: 100,
      }),
    ]);

    const byProvider = Object.freeze([
      Object.freeze({
        key: "antigravity",
        provider: "antigravity",
        source: null,
        model_count: 6,
        requests: 6709,
        input_tokens: 100_000_000,
        cached_tokens: 83_000_000,
        output_tokens: 500_000,
        reasoning_tokens: 0,
        avg_latency_ms: 420,
      }),
      Object.freeze({
        key: "custom",
        provider: "custom",
        source: null,
        model_count: 1,
        requests: 12,
        input_tokens: 60_000_000,
        cached_tokens: 0,
        output_tokens: 50_000_000,
        reasoning_tokens: 0,
        avg_latency_ms: 300,
      }),
      Object.freeze({
        key: "gemini",
        provider: "gemini",
        source: null,
        model_count: 2,
        requests: 2661,
        input_tokens: 40_000_000,
        cached_tokens: 18_400_000,
        output_tokens: 1_000_000,
        reasoning_tokens: 550_000,
        avg_latency_ms: 850,
      }),
      Object.freeze({
        key: "openai-codex",
        provider: "openai-codex",
        source: null,
        model_count: 2,
        requests: 427,
        input_tokens: 10_000_000,
        cached_tokens: 9_400_000,
        output_tokens: 50_000,
        reasoning_tokens: 0,
        avg_latency_ms: 510,
      }),
      // Provider absent from by_model (e.g., MAX_BREAKDOWN_MODELS truncation)
      Object.freeze({
        key: "truncated-prov",
        provider: "truncated-prov",
        source: null,
        model_count: 1,
        requests: 9,
        input_tokens: 5_000_000,
        cached_tokens: 0,
        output_tokens: 1_000_000,
        reasoning_tokens: 0,
        avg_latency_ms: 200,
      }),
    ]);

    const summary: UsageSummary = {
      ...base,
      by_model: byModel as unknown as UsageSummary["by_model"],
      by_provider: byProvider as unknown as UsageSummary["by_provider"],
    };

    // Provider in $ mode: Google AI Studio -> Antigravity -> OpenAI Codex -> Custom (unpriced, 0%) -> Truncated-prov (missing, 0%)
    const provUsdHost = env.document.createElement("div");
    provUsdHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "provider", usageSummary: summary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      provUsdHost.querySelectorAll(".breakdown-list .bk-name").map((n) => n.textContent),
      ["Google AI Studio", "Antigravity", "OpenAI Codex", "Custom", "Truncated-prov"],
    );
    const provUsdVals = provUsdHost.querySelectorAll(".breakdown-list .bk-val").map((v) => v.textContent);
    const provUsdWidths = provUsdHost
      .querySelectorAll(".breakdown-list .bk-bar-fill")
      .map((f) => Number.parseInt(f.style.width, 10));
    assert.ok(provUsdVals[0].startsWith("\u2248 $"));
    assert.ok(provUsdVals[1].startsWith("\u2248 $"));
    assert.ok(provUsdVals[2].startsWith("\u2248 $"));
    assert.equal(provUsdVals[3], "\u2014");
    assert.equal(provUsdVals[4], "\u2014");
    assert.equal(provUsdWidths[0], 100);
    assert.ok(provUsdWidths[1] > provUsdWidths[2] && provUsdWidths[2] > 0);
    assert.equal(provUsdWidths[3], 0);
    assert.equal(provUsdWidths[4], 0);
    // Input arrays were never mutated
    assert.equal(byProvider[0].provider, "antigravity");

    // Provider in Tokens mode: Custom (60M+50M=110M) beats Antigravity (100.5M) despite lower input_tokens
    const provTokHost = env.document.createElement("div");
    provTokHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "provider", usageSummary: summary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      provTokHost.querySelectorAll(".breakdown-list .bk-name").map((n) => n.textContent),
      ["Custom", "Antigravity", "Google AI Studio", "OpenAI Codex", "Truncated-prov"],
    );
    assert.equal(
      provTokHost.querySelectorAll(".breakdown-list .bk-bar-fill")[0]?.style.width,
      "100%",
    );

    // Model in $ mode: Carbon -> Hydrogen -> GPT-6.2 Sol -> 3.8 Flash ($0.00, 0%) -> custom-unpriced-v1 (—, 0%)
    const modUsdHost = env.document.createElement("div");
    modUsdHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: summary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      modUsdHost.querySelectorAll(".breakdown-list .bk-name-text").map((n) => n.textContent),
      ["Gemini 4 Carbon", "Gemini 4 Hydrogen", "GPT-6.2 Sol", "Gemini 3.8 Flash", "custom-unpriced-v1"],
    );
    const modUsdVals = modUsdHost.querySelectorAll(".breakdown-list .bk-val").map((v) => v.textContent);
    const modUsdWidths = modUsdHost
      .querySelectorAll(".breakdown-list .bk-bar-fill")
      .map((f) => f.style.width);
    assert.equal(modUsdVals[3], "\u2248 $0.00");
    assert.equal(modUsdVals[4], "\u2014");
    assert.equal(modUsdWidths[0], "100%");
    assert.equal(modUsdWidths[3], "0%");
    assert.equal(modUsdWidths[4], "0%");
    assert.equal(byModel[0].key, "gemini-4-hydrogen");

    // Model in Tokens mode: custom-unpriced-v1 (110M) -> Hydrogen (100.5M) -> Carbon (41M; reasoning excluded from display/Tokens sort) -> Sol -> 3.8 Flash
    const modTokHost = env.document.createElement("div");
    modTokHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "model", usageSummary: summary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      modTokHost.querySelectorAll(".breakdown-list .bk-name-text").map((n) => n.textContent),
      ["custom-unpriced-v1", "Gemini 4 Hydrogen", "Gemini 4 Carbon", "GPT-6.2 Sol", "Gemini 3.8 Flash"],
    );
    assert.equal(
      modTokHost.querySelectorAll(".breakdown-list .bk-bar-fill")[0]?.style.width,
      "100%",
    );

    // All-unpriced Usage summary in $ mode falls back to token-scaled bars (matching daily chart)
    const allUnpriced: UsageSummary = {
      ...base,
      by_model: [
        {
          key: "unknown-small",
          provider: "antigravity",
          source: "builtin",
          model_count: null,
          requests: 2,
          input_tokens: 400_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 200,
        },
        {
          key: "unknown-large",
          provider: "custom",
          source: "proxy",
          model_count: null,
          requests: 3,
          input_tokens: 200_000,
          cached_tokens: 0,
          output_tokens: 800_000,
          reasoning_tokens: 0,
          avg_latency_ms: 250,
        },
      ],
      by_provider: [
        {
          key: "antigravity",
          provider: "antigravity",
          source: null,
          model_count: 1,
          requests: 2,
          input_tokens: 400_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 200,
        },
        {
          key: "custom",
          provider: "custom",
          source: null,
          model_count: 1,
          requests: 3,
          input_tokens: 200_000,
          cached_tokens: 0,
          output_tokens: 800_000,
          reasoning_tokens: 0,
          avg_latency_ms: 250,
        },
      ],
    };
    const allUnpricedModHost = env.document.createElement("div");
    allUnpricedModHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: allUnpriced }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      allUnpricedModHost.querySelectorAll(".breakdown-list .bk-name-text").map((n) => n.textContent),
      ["unknown-large", "unknown-small"],
    );
    assert.deepEqual(
      allUnpricedModHost.querySelectorAll(".breakdown-list .bk-val").map((v) => v.textContent),
      ["\u2014", "\u2014"],
    );
    assert.deepEqual(
      allUnpricedModHost.querySelectorAll(".breakdown-list .bk-bar-fill").map((f) => f.style.width),
      ["100%", "50%"],
    );

    const allUnpricedProvHost = env.document.createElement("div");
    allUnpricedProvHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "provider", usageSummary: allUnpriced }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      allUnpricedProvHost.querySelectorAll(".breakdown-list .bk-name").map((n) => n.textContent),
      ["Custom", "Antigravity"],
    );
    assert.deepEqual(
      allUnpricedProvHost.querySelectorAll(".breakdown-list .bk-bar-fill").map((f) => f.style.width),
      ["100%", "50%"],
    );

    // Same model across providers/sources with exact cost tie -> deterministic order
    const tiedSummary: UsageSummary = {
      ...base,
      by_model: [
        {
          key: "gemini-4-carbon",
          provider: "gemini",
          source: "proxy",
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 400,
        },
        {
          key: "gemini-4-carbon",
          provider: "gemini",
          source: "direct",
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 400,
        },
        {
          key: "gemini-4-carbon",
          provider: "antigravity",
          source: "builtin",
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 400,
        },
      ],
    };
    const tiedHost = env.document.createElement("div");
    tiedHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: tiedSummary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      tiedHost.querySelectorAll(".breakdown-list .bk-name .tag").map((t) => t.textContent),
      ["Antigravity", "AI Studio (Direct)", "AI Studio"],
    );
  });

  it("renders Project breakdown in $ and Tokens modes, disambiguates duplicate basenames, styles Unattributed, and handles empty by_project", () => {
    const base = loadUsage7d();
    const { actions } = makeActions();

    // 1. Fixture in $ mode: acme-web -> acme-org/cloud-app (verbatim with `/`) -> Unattributed
    const usdHost = env.document.createElement("div");
    usdHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "project", usageSummary: base }),
        actions,
      ) as unknown as FakeElement,
    );
    const usdNames = usdHost.querySelectorAll(".breakdown-list .bk-name");
    assert.deepEqual(
      usdNames.map((n) => n.textContent),
      ["acme-web", "acme-org/cloud-app", "Unattributed"],
    );
    assert.deepEqual(
      usdNames.map((n) => n.title),
      ["acme-web", "acme-org/cloud-app", "Calls without workspace attribution"],
    );
    assert.equal(usdNames[0].className, "bk-name");
    assert.equal(usdNames[2].className, "bk-name is-muted");
    const usdVals = usdHost.querySelectorAll(".breakdown-list .bk-val").map((v) => v.textContent);
    assert.ok(usdVals.every((v) => v.startsWith("\u2248 ") && v.includes("$")));
    const usdMetas = usdHost.querySelectorAll(".breakdown-list .bk-meta").map((m) => m.textContent);
    assert.equal(usdMetas[0], "1 call \u00b7 1 model \u00b7 75% cached \u00b7 avg 500ms");

    // 1b. Antigravity project fallbacks: missing project_display_name strips `agy:` prefix,
    //     and path-keyed row with explicit project_display_name keeps full path as title
    const agyFallbackSummary: UsageSummary = {
      ...base,
      by_project: [
        {
          key: "agy:proj-deleted-uuid",
          provider: "",
          source: null,
          project_display_name: null,
          model_count: 1,
          requests: 2,
          input_tokens: 3_000,
          cached_tokens: 0,
          output_tokens: 300,
          reasoning_tokens: 0,
          avg_latency_ms: 200,
        },
        {
          key: "/workspace/custom-local",
          provider: "",
          source: null,
          project_display_name: "My Custom Workspace",
          model_count: 1,
          requests: 1,
          input_tokens: 1_000,
          cached_tokens: 0,
          output_tokens: 100,
          reasoning_tokens: 0,
          avg_latency_ms: 150,
        },
      ],
      by_project_models: [],
    };
    const agyFallbackHost = env.document.createElement("div");
    agyFallbackHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "project", usageSummary: agyFallbackSummary }),
        actions,
      ) as unknown as FakeElement,
    );
    const agyFallbackNames = agyFallbackHost.querySelectorAll(".breakdown-list .bk-name");
    assert.deepEqual(
      agyFallbackNames.map((n) => n.textContent),
      ["proj-deleted-uuid", "My Custom Workspace"],
    );
    assert.deepEqual(
      agyFallbackNames.map((n) => n.title),
      ["proj-deleted-uuid", "/workspace/custom-local"],
    );

    // 2. Duplicate basenames disambiguated with parent/basename + cost-vs-token ranking + model_count null/0 omitted
    const disambigSummary: UsageSummary = {
      ...base,
      by_project: [
        {
          key: "/workspace/team-a/service",
          provider: "",
          source: null,
          model_count: 2,
          requests: 4,
          input_tokens: 10_000_000,
          cached_tokens: 5_000_000,
          output_tokens: 200_000,
          reasoning_tokens: 0,
          avg_latency_ms: 420,
        },
        {
          key: "/workspace/team-b/service",
          provider: "",
          source: null,
          model_count: 0,
          requests: 1,
          input_tokens: 50_000_000,
          cached_tokens: 45_000_000,
          output_tokens: 100_000,
          reasoning_tokens: 0,
          avg_latency_ms: 210,
        },
        {
          key: "/workspace/unique-app",
          provider: "",
          source: null,
          model_count: null,
          requests: 2,
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 50_000,
          reasoning_tokens: 0,
          avg_latency_ms: 150,
        },
        {
          key: "",
          provider: "",
          source: null,
          model_count: 1,
          requests: 3,
          input_tokens: 500_000,
          cached_tokens: 0,
          output_tokens: 10_000,
          reasoning_tokens: 0,
          avg_latency_ms: 100,
        },
      ],
      by_project_models: [
        // team-a/service uses expensive Carbon -> higher $ cost despite fewer tokens
        {
          project: "/workspace/team-a/service",
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-carbon",
          input_tokens: 10_000_000,
          cached_tokens: 5_000_000,
          output_tokens: 200_000,
          reasoning_tokens: 0,
        },
        // team-b/service uses cheaper Hydrogen with 90% cache -> lower $ cost despite 5x tokens
        {
          project: "/workspace/team-b/service",
          provider: "antigravity",
          source: "builtin",
          model: "gemini-4-hydrogen",
          input_tokens: 50_000_000,
          cached_tokens: 45_000_000,
          output_tokens: 100_000,
          reasoning_tokens: 0,
        },
        // unique-app is unpriced -> renders em-dash in $ mode and sorts last
        {
          project: "/workspace/unique-app",
          provider: "custom",
          source: "proxy",
          model: "unpriced-model-v1",
          input_tokens: 1_000_000,
          cached_tokens: 0,
          output_tokens: 50_000,
          reasoning_tokens: 0,
        },
        // Unattributed uses priced Hydrogen
        {
          project: "",
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-hydrogen",
          input_tokens: 500_000,
          cached_tokens: 0,
          output_tokens: 10_000,
          reasoning_tokens: 0,
        },
      ],
    };

    const projUsdHost = env.document.createElement("div");
    projUsdHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "project", usageSummary: disambigSummary }),
        actions,
      ) as unknown as FakeElement,
    );
    const projUsdNames = projUsdHost.querySelectorAll(".breakdown-list .bk-name");
    assert.deepEqual(
      projUsdNames.map((n) => n.textContent),
      ["team-a/service", "team-b/service", "Unattributed", "unique-app"],
    );
    assert.deepEqual(
      projUsdNames.map((n) => n.title),
      [
        "/workspace/team-a/service",
        "/workspace/team-b/service",
        "Calls without workspace attribution",
        "/workspace/unique-app",
      ],
    );
    const projUsdVals = projUsdHost.querySelectorAll(".breakdown-list .bk-val").map((v) => v.textContent);
    assert.equal(projUsdVals[3], "\u2014");
    const projUsdMetas = projUsdHost.querySelectorAll(".breakdown-list .bk-meta").map((m) => m.textContent);
    assert.equal(projUsdMetas[0], "4 calls \u00b7 2 models \u00b7 50% cached \u00b7 avg 420ms");
    assert.equal(projUsdMetas[1], "1 call \u00b7 90% cached \u00b7 avg 210ms"); // model_count 0 omitted
    assert.equal(projUsdMetas[3], "2 calls \u00b7 0% cached \u00b7 avg 150ms"); // model_count null omitted

    // In Tokens mode, team-b/service (50.1M) sorts above team-a/service (10.2M)
    const projTokHost = env.document.createElement("div");
    projTokHost.append(
      buildUsageView(
        makeState({ usageRange: "7d", usageUnit: "tok", usageGroup: "project", usageSummary: disambigSummary }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.deepEqual(
      projTokHost.querySelectorAll(".breakdown-list .bk-name").map((n) => n.textContent),
      ["team-b/service", "team-a/service", "unique-app", "Unattributed"],
    );
    assert.equal(
      projTokHost.querySelectorAll(".breakdown-list .bk-bar-fill")[0]?.style.width,
      "100%",
    );

    // 3. Empty by_project renders calm single-line .bk-meta state
    const emptyProjHost = env.document.createElement("div");
    emptyProjHost.append(
      buildUsageView(
        makeState({
          usageRange: "7d",
          usageUnit: "usd",
          usageGroup: "project",
          usageSummary: { ...base, by_project: [], by_project_models: [] },
        }),
        actions,
      ) as unknown as FakeElement,
    );
    assert.equal(emptyProjHost.querySelectorAll(".breakdown-list .bk-row-top").length, 0);
    assert.equal(
      emptyProjHost.querySelector(".breakdown-list .bk-meta")?.textContent,
      "No project attribution recorded for this range.",
    );
  });

  it("orders summary bar, legend, and vertical stacked bars as cache -> new input -> output in both $ and Tokens modes", () => {
    const usage = loadUsage7d();
    const { actions } = makeActions();

    // Fixture totals: input=3500, cached=2000 -> new=1500, output=850 (sum=4350)
    // Bucket 6 (2026-05-15): input=3000, cached=1900 -> new=1100, output=700 (sum=3700)
    for (const unit of ["tok", "usd"] as const) {
      const host = env.document.createElement("div");
      host.append(
        buildUsageView(
          makeState({ usageRange: "7d", usageUnit: unit, usageGroup: "model", usageSummary: usage }),
          actions,
        ) as unknown as FakeElement,
      );

      // 1. Horizontal summary proportional bar: cache -> new input -> output
      const summarySegs = host.querySelectorAll(".prop-bar .prop-seg");
      assert.deepEqual(
        summarySegs.map((s) => s.className),
        ["prop-seg seg-cache", "prop-seg seg-new", "prop-seg seg-out"],
        `summary bar class order in ${unit} mode`,
      );
      if (unit === "tok") {
        // 2000/4350 = 46.0%, 1500/4350 = 34.5%, 850/4350 = 19.5%
        assert.deepEqual(
          summarySegs.map((s) => s.style.width),
          ["46.0%", "34.5%", "19.5%"],
        );
      } else {
        const sumPct = summarySegs.reduce((acc, s) => acc + Number.parseFloat(s.style.width), 0);
        assert.ok(Math.abs(sumPct - 100) <= 0.2, `expected usd summary bar ~100%, got ${sumPct}`);
      }

      // 2. Legend: read from cache -> new input -> output
      const legendItems = host.querySelectorAll(".legend-row .legend-item");
      assert.deepEqual(
        legendItems.map((item) => item.querySelector(".ldot")?.className),
        ["ldot seg-cache", "ldot seg-new", "ldot seg-out"],
        `legend dot order in ${unit} mode`,
      );
      assert.deepEqual(
        legendItems.map((item) => item.textContent),
        ["read from cache", "new input", "output"],
        `legend label order in ${unit} mode`,
      );

      // 3. Vertical stacked bars: DOM order cache -> new -> output (bottom-to-top under column-reverse)
      const stacks = host.querySelectorAll(".daily-bars .dbar-stack");
      assert.equal(stacks.length, 7);
      for (const stack of stacks) {
        assert.deepEqual(
          stack.children.map((c) => c.className),
          ["seg-cache", "seg-new", "seg-out"],
          `vertical stack order in ${unit} mode`,
        );
      }
      if (unit === "tok") {
        // Peak bucket (index 6): 1900/3700 = 51.4%, 1100/3700 = 29.7%, 700/3700 = 18.9%
        assert.deepEqual(
          stacks[6].children.map((c) => c.style.height),
          ["51.4%", "29.7%", "18.9%"],
        );
      }
    }
  });
});


describe("Overall usage header CSS alignment contract", () => {
  it("declares flex + flex-wrap on .sec-h and margin-left: auto, flex: none, white-space: nowrap on .sec-total in style.css", () => {
    const css = fs
      .readFileSync(new URL("../src/style.css", import.meta.url), "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "");

    const secHMatch = /(?:^|\})\s*\.sec-h\s*\{([^}]*)\}/.exec(css);
    assert.ok(secHMatch, "Expected .sec-h rule in ui/src/style.css");
    assert.ok(/\bdisplay\s*:\s*flex\s*;/.test(secHMatch[1]), "Expected .sec-h to declare display: flex;");
    assert.ok(/\bflex-wrap\s*:\s*wrap\s*;/.test(secHMatch[1]), "Expected .sec-h to declare flex-wrap: wrap;");

    const secTotalMatch = /(?:^|\})\s*\.sec-total\s*\{([^}]*)\}/.exec(css);
    assert.ok(secTotalMatch, "Expected .sec-total rule in ui/src/style.css");
    assert.ok(
      /\bmargin-left\s*:\s*auto\s*;/.test(secTotalMatch[1]),
      "Expected .sec-total to declare margin-left: auto;",
    );
    assert.ok(/\bflex\s*:\s*none\s*;/.test(secTotalMatch[1]), "Expected .sec-total to declare flex: none;");
    assert.ok(
      /\bwhite-space\s*:\s*nowrap\s*;/.test(secTotalMatch[1]),
      "Expected .sec-total to declare white-space: nowrap;",
    );
  });
});


describe("cold cache-write usage renders cacheWriteUsd in bars and tooltip", () => {
  it("sums proportional bar, stacked buckets and New input tooltip to total cost", () => {
    const bucket = {
      label: "2026-05-15", requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000,
      cache_write_tokens: 11_966_000, output_tokens: 196_000, reasoning_tokens: 0,
    };
    const row = {
      key: "claude-haiku-5-5", provider: "opencode-go", source: "proxy", model_display_name: null, project_display_name: null, model_count: null,
      requests: 2, input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 196_000, reasoning_tokens: 0, avg_latency_ms: 100,
    };
    const summary: UsageSummary = {
      range: "7d", since_utc: "2026-05-09T00:00:00Z",
      totals: { ...bucket, label: "" },
      buckets: [bucket],
      by_model: [row],
      by_provider: [{ ...row, key: "opencode-go", model_count: 1 }],
      by_project: [],
      by_project_models: [{ project: "", provider: "opencode-go", source: "proxy", model: "claude-haiku-5-5", input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000, output_tokens: 196_000, reasoning_tokens: 0 }],
    };
    const costs = estimateUsageSummaryCosts(summary);
    assert.ok(Math.abs(costs.cacheWriteUsd - 1.49575) < 1e-9, `cacheWrite ${costs.cacheWriteUsd}`);
    assert.ok(Math.abs(costs.newInputUsd - 0.008) < 1e-9);
    assert.ok(Math.abs(costs.totalUsd - 1.72141) < 1e-9, `total ${costs.totalUsd}`);
    const actions = { onSelectRange: () => {}, onSelectUnit: () => {}, onSelectGroup: () => {} };
    const container = env.document.createElement("div");
    container.rect = { left: 0, top: 0, right: 360, bottom: 640, width: 360, height: 640 };
    const panel = env.document.createElement("div");
    container.append(panel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const tipEl = env.document.getElementById("model-tooltip")!;
    tipEl.rect = { left: 0, top: 0, right: 240, bottom: 110, width: 240, height: 110 };
    panel.append(buildUsageView(makeState({ usageRange: "7d", usageUnit: "usd", usageGroup: "model", usageSummary: summary }), actions, tooltip) as unknown as FakeElement);
    // Proportional summary bar must sum to ~100% (not ~93.6% blank before fix)
    const segs = panel.querySelectorAll(".prop-bar .prop-seg");
    const widthSum = segs.reduce((acc, seg) => acc + Number.parseFloat(seg.style.width || "0"), 0);
    assert.ok(Math.abs(widthSum - 100) <= 0.2, `proportional segments sum ${widthSum}, expected ~100`);
    // Stacked bucket bar segments must also sum to ~100% of bucket
    const stacks = panel.querySelectorAll(".daily-bars .dbar-stack");
    assert.equal(stacks.length, 1);
    const heights = stacks[0].children.map((c) => Number.parseFloat(c.style.height || "0"));
    const heightSum = heights.reduce((a, b) => a + b, 0);
    assert.ok(Math.abs(heightSum - 100) <= 0.2, `stacked segments sum ${heightSum}, expected ~100`);
    // Tooltip New input row: tokens show bNew (80k), USD shows newInput+cacheWrite = $1.50 (1.50375 -> $1.50)
    const bars = panel.querySelectorAll(".daily-bars .dbar-col");
    assert.equal(bars.length, 1);
    bars[0].dispatchEvent(new FakeEvent("mouseenter"));
    const rows = tipEl.querySelectorAll(".bt-rows .bt-row");
    assert.equal(rows.length, 3);
    const newRow = rows[1];
    assert.equal(newRow.querySelector(".bt-k")?.textContent, "New input");
    const newUsdText = newRow.querySelector(".bt-val")?.textContent ?? "";
    assert.equal(newUsdText, "$1.50", `New input USD ${newUsdText} should be newInput+cacheWrite`);
    // Rows USD terms sum (within rounding) to bucket total $1.72
    const rowUsds = rows.map((r) => Number.parseFloat((r.querySelector(".bt-val")?.textContent ?? "").replace(/[^0-9.]/g, "")));
    const rowSum = rowUsds.reduce((a, b) => a + b, 0);
    assert.ok(Math.abs(rowSum - 1.72) < 0.02, `tooltip USD rows sum ${rowSum}, expected ~1.72`);
    tooltip.destroy();
  });
});
