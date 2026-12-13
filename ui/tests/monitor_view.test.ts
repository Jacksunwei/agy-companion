import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createTooltipController } from "../src/dom.ts";
import {
  applyVisibleCallWindow,
  buildMonitorView,
  computeMonitorSignature,
  computeVisibleCallWindow,
  createMonitorController,
} from "../src/monitor.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { estimateSessionSummary } from "../src/pricing.ts";
import { loadActiveSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("buildMonitorView empty states & active mixed session", () => {
  it("renders calm 2-state empty cards with zero buttons and zero API key prompts", () => {
    const base = loadActiveSnapshot();

    // A readable log that simply has no calls yet: the honest "nothing to show" state.
    const emptySession = {
      scope: {
        conversation_id: "test-conversation",
        root_conversation_id: "test-root-conversation",
        is_subagent: false,
        conversation_count: 0,
        since_utc: null,
      },
      totals: {
        requests: 0,
        input: 0,
        cached: 0,
        output: 0,
        reasoning: 0,
        cache_hit_ratio: 0,
      },
      by_model: [],
      generated_at_utc: "2026-05-15T10:00:00Z",
      last_persisted_at_utc: null,
    };

    // !hybrid_active empty state
    const notHybridSnap: SettingsSnapshot = {
      ...base,
      stats: null,
      session_usage: emptySession,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, hybrid_active: false }
        : null,
    };
    const host1 = env.document.createElement("div");
    host1.append(buildMonitorView(makeState({ snapshot: notHybridSnap })) as unknown as FakeElement);
    assert.ok(host1.textContent.includes("Waiting for Antigravity to connect"));
    assert.ok(host1.textContent.includes("\u2318Q"));
    assert.equal(host1.querySelectorAll("button").length, 0);
    assert.equal(host1.querySelectorAll(".tile").length, 0);
    assert.equal(host1.textContent.includes("Open Settings"), false);

    // hybrid_active empty state
    const hybridEmptySnap: SettingsSnapshot = { ...base, stats: null, session_usage: emptySession };
    const host2 = env.document.createElement("div");
    host2.append(buildMonitorView(makeState({ snapshot: hybridEmptySnap })) as unknown as FakeElement);
    assert.ok(host2.textContent.includes("No calls yet"));
    assert.equal(host2.querySelectorAll("button").length, 0);
    assert.equal(host2.querySelectorAll(".tile").length, 0);
    assert.equal(host2.textContent.includes("Open Settings"), false);

    // ls_telemetry_active empty state even when !hybrid_active -> connected "No calls yet"
    const lsEmptySnap: SettingsSnapshot = {
      ...notHybridSnap,
      ls_telemetry_active: true,
    };
    const host3 = env.document.createElement("div");
    host3.append(buildMonitorView(makeState({ snapshot: lsEmptySnap })) as unknown as FakeElement);
    assert.ok(host3.textContent.includes("No calls yet"));
    assert.equal(host3.textContent.includes("Waiting for Antigravity to connect"), false);
    assert.equal(host3.querySelectorAll("button").length, 0);
    assert.equal(host3.querySelectorAll(".tile").length, 0);
  });

  it("renders built-in Claude Sonnet session with Antigravity badge (canonical and legacy vertex_claude), 200K context window, and est. list price", () => {
    const base = loadActiveSnapshot();
    for (const provider of ["antigravity", "vertex_claude"] as const) {
      const claudeSnap: SettingsSnapshot = {
        ...base,
        ls_telemetry_active: true,
        stats: {
          usage: {
            requests: 1,
            prompt_tokens: 100_000,
            cached_tokens: 80_000,
            output_tokens: 2_000,
            reasoning_tokens: 500,
            cache_hit_ratio: 0.8,
          },
          proxy_rss_bytes: 25_165_824,
          max_context_tokens: null,
          recent_calls: [
            {
              timestamp_ms: 1747300200000,
              provider,
              source: "builtin",
              model: "claude-sonnet-4-6-high",
              input_tokens: 100_000,
              cached_tokens: 80_000,
              output_tokens: 2_000,
              reasoning_tokens: 500,
              latency_ms: 600,
              cold_start: false,
              cache_break: false,
            },
          ],
          by_model: [
            {
              provider,
              source: "builtin",
              model: "claude-sonnet-4-6-high",
              model_display_name: "Claude Sonnet 4.6 (High)",
              requests: 1,
              input_tokens: 100_000,
              cached_tokens: 80_000,
              output_tokens: 2_000,
              reasoning_tokens: 500,
              total_latency_ms: 600,
            },
          ],
        },
      };
      const host = env.document.createElement("div");
      host.append(buildMonitorView(makeState({ snapshot: claudeSnap })) as unknown as FakeElement);
      const hdrTag = host.querySelector(".mon-model-hdr .tag");
      assert.equal(hdrTag?.textContent, "Antigravity");
      assert.equal(hdrTag?.className, "tag");
      const cards = host.querySelectorAll(".card");
      const rowTag = cards[1]?.querySelector(".bk-name .tag");
      assert.equal(rowTag?.textContent, "Antigravity");
      assert.equal(rowTag?.className, "tag");
      assert.equal(host.textContent.includes("Anthropic"), false);
      assert.ok(host.textContent.includes("of 200K"));
      assert.ok(host.textContent.includes("50%"));
      const firstBarSegs = host.querySelector(".prop-bar")?.querySelectorAll(".prop-seg") ?? [];
      assert.deepEqual(
        firstBarSegs.map((s) => s.style.width),
        ["40.0%", "10.0%", "1.0%"],
      );
      const costVal = host.querySelector(".cost-foot-val");
      assert.ok(costVal && costVal.textContent.startsWith("\u2248 $"));
    }
  });

  it("renders active mixed built-in + BYOM session with prompt hero, call dots, 3 tiles, list price, and breakdown", () => {
    const active = loadActiveSnapshot();
    // Add a 3rd call with cache_break to exercise all 3 dot states
    const snap: SettingsSnapshot = {
      ...active,
      stats: {
        ...active.stats!,
        recent_calls: [
          ...active.stats!.recent_calls,
          {
            timestamp_ms: 1747300120000,
            provider: "gemini",
            source: "proxy",
            model: "gemini-4-carbon",
            input_tokens: 3000,
            cached_tokens: 0,
            output_tokens: 100,
            reasoning_tokens: 0,
            latency_ms: 510,
            cold_start: false,
            cache_break: true,
          },
        ],
      },
    };

    const host = env.document.createElement("div");
    host.append(buildMonitorView(makeState({ snapshot: snap })) as unknown as FakeElement);

    const cards = host.querySelectorAll(".card");
    assert.equal(cards.length, 2);
    assert.equal(cards[0].getAttribute("aria-label"), null);
    assert.equal(cards[1].getAttribute("aria-label"), null);
    assert.equal(cards[0].querySelector("h2.sec-t.mon-scope-title")?.textContent, "Main");
    assert.equal(cards[0].querySelector(".mon-hdr-model .mon-model-name")?.textContent, "Gemini 4 Carbon");
    assert.equal(cards[1].querySelector("h2.sec-t")?.textContent, "Overall usage");

    // Latest prompt hero & proportional bar widths
    assert.ok(cards[0].textContent.includes("Latest prompt"));
    assert.ok(cards[0].textContent.includes("Gemini 4 Carbon"));
    const segs = cards[0].querySelectorAll(".prop-bar .prop-seg");
    assert.ok(segs.length >= 3);
    assert.ok(segs[0].style.width.endsWith("%"));

    // Call strip dots: Cold prompt (.cold), Cache hit (.cdot), Cache break (.break) -> 1 break + accessible summary
    const dotsWrap = cards[0].querySelector(".call-dots")!;
    assert.equal(dotsWrap.getAttribute("aria-hidden"), null);
    assert.equal(host.textContent.includes("cache write"), false);
    assert.equal(dotsWrap.getAttribute("role"), "group");
    assert.equal(dotsWrap.getAttribute("aria-label"), "Recent calls, oldest to newest");
    const dots = cards[0].querySelectorAll("button.cdot");
    assert.equal(dots.length, 3);
    assert.deepEqual(
      dots.map((d) => d.className),
      ["cdot cold", "cdot", "cdot break"],
    );
    assert.deepEqual(
      dots.map((d) => d.getAttribute("title")),
      [null, null, null],
    );
    assert.equal(dots[0].getAttribute("aria-label")?.startsWith("Cold prompt"), true);
    assert.equal(dots[1].getAttribute("aria-label")?.startsWith("Cache hit"), true);
    assert.equal(dots[2].getAttribute("aria-label")?.startsWith("Cache break"), true);
    const dotSummary = cards[0].querySelector(".call-strip-row .visually-hidden");
    assert.equal(dotSummary?.textContent, "1 cache hit, 1 cache break, 1 cold prompt");
    assert.ok(cards[0].querySelector(".call-strip-row")?.textContent.includes("1 break"));

    // computeMonitorSignature ignores proxy_rss_bytes-only poll ticks and reacts to real stats changes
    const sigBase = computeMonitorSignature(makeState({ snapshot: snap }));
    const sigRssOnly = computeMonitorSignature(
      makeState({
        snapshot: {
          ...snap,
          proxy_rss_bytes: 42_000_000,
          stats: { ...snap.stats!, proxy_rss_bytes: 42_000_000 },
        },
      }),
    );
    const sigNewReq = computeMonitorSignature(
      makeState({
        snapshot: {
          ...snap,
          stats: {
            ...snap.stats!,
            usage: { ...snap.stats!.usage, requests: snap.stats!.usage.requests + 1 },
          },
        },
      }),
    );
    assert.equal(sigBase, sigRssOnly);
    assert.notEqual(sigBase, sigNewReq);

    // 3 tiles: Session cache, Input, Output
    const tiles = cards[0].querySelectorAll(".tile");
    assert.equal(tiles.length, 3);
    assert.deepEqual(
      tiles.map((t) => t.querySelector(".tile-k")?.textContent),
      ["Session cache", "Input", "Output"],
    );

    // List price footer
    const costVal = cards[0].querySelector(".cost-foot-val");
    assert.ok(costVal && costVal.textContent.startsWith("\u2248 $"));

    // Ranked breakdown rows with mixed AI Studio (tag-brand) and Antigravity (tag) badges
    const tags = cards[1].querySelectorAll(".bk-name .tag");
    assert.equal(tags.length, 2);
    assert.equal(tags[0].textContent, "AI Studio");
    assert.equal(tags[0].className, "tag tag-brand");
    assert.equal(tags[1].textContent, "Antigravity");
    assert.equal(tags[1].className, "tag");
  });

  it("renders provider pill tags, model_display_name, and static placeholder fallback in Usage by model", () => {
    const base = loadActiveSnapshot();
    const snap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        recent_calls: [
          {
            timestamp_ms: 1747300400000,
            provider: "openai-codex",
            source: "proxy",
            model: "gpt-6.2-sol",
            input_tokens: 89_000,
            cached_tokens: 58_740,
            output_tokens: 245,
            reasoning_tokens: 0,
            latency_ms: 500,
            cold_start: false,
            cache_break: false,
          },
        ],
        by_model: [
          {
            provider: "antigravity",
            source: "builtin",
            model: "MODEL_PLACEHOLDER_M530",
            requests: 60,
            input_tokens: 7_300_000,
            cached_tokens: 6_789_000,
            output_tokens: 39_000,
            reasoning_tokens: 0,
            total_latency_ms: 12000,
          },
          {
            provider: "gemini",
            source: "proxy",
            model: "gemini-4-neon",
            requests: 37,
            input_tokens: 4_400_000,
            cached_tokens: 1_892_000,
            output_tokens: 9_800,
            reasoning_tokens: 0,
            total_latency_ms: 9000,
          },
          {
            provider: "openai-codex",
            source: "proxy",
            model: "gpt-6.2-sol",
            requests: 3,
            input_tokens: 89_000,
            cached_tokens: 58_740,
            output_tokens: 245,
            reasoning_tokens: 0,
            total_latency_ms: 1500,
          },
          {
            provider: "antigravity",
            source: "builtin",
            model: "gemini-5-nova",
            model_display_name: "Gemini 5 Nova (High)",
            requests: 1,
            input_tokens: 1_000,
            cached_tokens: 0,
            output_tokens: 50,
            reasoning_tokens: 0,
            total_latency_ms: 300,
          },
        ],
      },
    };
    const host = env.document.createElement("div");
    host.append(buildMonitorView(makeState({ snapshot: snap })) as unknown as FakeElement);
    const cards = host.querySelectorAll(".card");
    const rowTags = cards[1].querySelectorAll(".bk-name .tag").map((el) => el.textContent);
    const rowNames = cards[1].querySelectorAll(".bk-name .bk-name-text").map((el) => el.textContent);
    const rowVals = cards[1].querySelectorAll(".bk-val").map((el) => el.textContent);
    const rowWidths = cards[1].querySelectorAll(".bk-bar .bk-bar-fill").map((el) => el.style.width);
    assert.deepEqual(rowTags, ["AI Studio", "Antigravity", "OpenAI Codex", "Antigravity"]);
    assert.deepEqual(rowNames, [
      "Gemini 4 Neon",
      "Gemini 4 Hydrogen",
      "GPT-6.2 Sol",
      "Gemini 5 Nova (High)",
    ]);
    assert.deepEqual(rowVals, [
      "\u2248 $7.95 \u00b7 83%",
      "\u2248 $1.57 \u00b7 16%",
      "\u2248 $0.07 \u00b7 1%",
      "1.1K",
    ]);
    assert.deepEqual(rowWidths, ["83%", "16%", "1%", "0%"]);
  });

  it("sorts Monitor Usage by model by cost desc, keeps unpriced rows last with 0% bar, preserves topModel when recent_calls is empty, and never mutates stats.by_model", () => {
    const base = loadActiveSnapshot();
    const frozenByModel = Object.freeze([
      Object.freeze({
        provider: "antigravity",
        source: "builtin",
        model: "antigravity-builtin",
        requests: 40,
        input_tokens: 50_000_000,
        cached_tokens: 0,
        output_tokens: 200_000,
        reasoning_tokens: 0,
        total_latency_ms: 10_000,
      }),
      Object.freeze({
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-hydrogen",
        requests: 20,
        input_tokens: 10_000_000,
        cached_tokens: 9_000_000,
        output_tokens: 10_000,
        reasoning_tokens: 0,
        total_latency_ms: 5_000,
      }),
      Object.freeze({
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-carbon",
        requests: 5,
        input_tokens: 1_000_000,
        cached_tokens: 0,
        output_tokens: 50_000,
        reasoning_tokens: 250_000,
        total_latency_ms: 3_000,
      }),
    ]);

    const snap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        recent_calls: [],
        by_model: frozenByModel as unknown as SettingsSnapshot["stats"] extends infer S
          ? S extends { by_model: infer M }
            ? M
            : never
          : never,
      },
    };

    const host = env.document.createElement("div");
    host.append(buildMonitorView(makeState({ snapshot: snap })) as unknown as FakeElement);
    const cards = host.querySelectorAll(".card");

    // Live Session Card topModel fallback still uses backend by_model[0] (unmutated)
    assert.equal(cards[0].querySelector(".mon-hdr-model .mon-model-name")?.textContent, "Antigravity Built-in");
    assert.equal(frozenByModel[0].model, "antigravity-builtin");

    // Usage by model sorts priced rows by billed cost (incl. reasoning_tokens) desc, then unpriced with 0% bar & plain token count
    const rowNames = cards[1].querySelectorAll(".bk-name .bk-name-text").map((el) => el.textContent);
    const rowVals = cards[1].querySelectorAll(".bk-val").map((el) => el.textContent);
    const rowWidths = cards[1].querySelectorAll(".bk-bar .bk-bar-fill").map((el) => el.style.width);
    assert.deepEqual(rowNames, ["Gemini 4 Carbon", "Gemini 4 Hydrogen", "Antigravity Built-in"]);
    assert.ok(rowVals[0].startsWith("\u2248 $10.00 \u00b7 "));
    assert.ok(rowVals[1].startsWith("\u2248 $2.25 \u00b7 "));
    assert.equal(rowVals[2], "50.2M");
    assert.equal(rowVals[2].includes("%"), false);
    assert.deepEqual(rowWidths, ["82%", "18%", "0%"]);

    // All-unpriced multi-model session falls back to totalTokens (input + output) desc with token-share %
    const allUnpricedSnap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        recent_calls: [],
        by_model: [
          {
            provider: "antigravity",
            source: "builtin",
            model: "unpriced-a",
            model_display_name: "Unpriced A",
            requests: 4,
            input_tokens: 400_000,
            cached_tokens: 0,
            output_tokens: 100_000,
            reasoning_tokens: 0,
            total_latency_ms: 800,
          },
          {
            provider: "antigravity",
            source: "builtin",
            model: "unpriced-b",
            model_display_name: "Unpriced B",
            requests: 2,
            input_tokens: 300_000,
            cached_tokens: 0,
            output_tokens: 1_200_000,
            reasoning_tokens: 0,
            total_latency_ms: 500,
          },
        ],
      },
    };
    const allUnpricedHost = env.document.createElement("div");
    allUnpricedHost.append(
      buildMonitorView(makeState({ snapshot: allUnpricedSnap })) as unknown as FakeElement,
    );
    const allUnpricedCard = allUnpricedHost.querySelectorAll(".card")[1];
    assert.deepEqual(
      allUnpricedCard.querySelectorAll(".bk-name .bk-name-text").map((el) => el.textContent),
      ["Unpriced B", "Unpriced A"],
    );
    assert.deepEqual(
      allUnpricedCard.querySelectorAll(".bk-val").map((el) => el.textContent),
      ["1.5M \u00b7 75%", "500K \u00b7 25%"],
    );
    assert.deepEqual(
      allUnpricedCard.querySelectorAll(".bk-bar .bk-bar-fill").map((el) => el.style.width),
      ["75%", "25%"],
    );
  });

  it("scales Latest prompt hero and bar to live compaction window with fallback, overflow, and zero-token guards", () => {
    const base = loadActiveSnapshot();
    const makeNeonSnap = (
      maxContextTokens: number | null,
      inputTokens: number,
      cachedTokens: number,
      outputTokens: number,
    ): SettingsSnapshot => ({
      ...base,
      ls_telemetry_active: true,
      stats: {
        usage: {
          requests: 1,
          prompt_tokens: inputTokens,
          cached_tokens: cachedTokens,
          output_tokens: outputTokens,
          reasoning_tokens: 0,
          cache_hit_ratio: inputTokens > 0 ? cachedTokens / inputTokens : 0,
        },
        proxy_rss_bytes: 25_165_824,
        max_context_tokens: maxContextTokens,
        recent_calls: [
          {
            timestamp_ms: 1747300300000,
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            input_tokens: inputTokens,
            cached_tokens: cachedTokens,
            output_tokens: outputTokens,
            reasoning_tokens: 0,
            latency_ms: 400,
            cold_start: false,
            cache_break: false,
          },
        ],
        by_model: [
          {
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: inputTokens,
            cached_tokens: cachedTokens,
            output_tokens: outputTokens,
            reasoning_tokens: 0,
            total_latency_ms: 400,
          },
        ],
      },
    });

    // 1. Live compaction window (512K) overrides Gemini 4 Neon 1M model window and scales bar with headroom
    const host1 = env.document.createElement("div");
    host1.append(
      buildMonitorView(makeState({ snapshot: makeNeonSnap(512_000, 77_000, 64_000, 3_000) })) as unknown as FakeElement,
    );
    assert.ok(host1.textContent.includes("77K"));
    assert.ok(host1.textContent.includes("of 512K"));
    assert.ok(host1.textContent.includes("15%"));
    const bars1 = host1.querySelectorAll(".prop-bar");
    assert.equal(bars1.length, 2);
    const promptSegs1 = bars1[0].querySelectorAll(".prop-seg");
    assert.deepEqual(
      promptSegs1.map((s) => s.style.width),
      ["12.5%", "2.5%", "0.6%"],
    );
    // costBar (second .prop-bar) stays 100%-normalized and follows cache -> new input -> output order
    const costSegs1 = bars1[1].querySelectorAll(".prop-seg");
    assert.deepEqual(
      costSegs1.map((s) => s.className),
      ["prop-seg seg-cache", "prop-seg seg-new", "prop-seg seg-out"],
    );
    const costSum1 = costSegs1.reduce((acc, s) => acc + Number.parseFloat(s.style.width), 0);
    assert.ok(Math.abs(costSum1 - 100) <= 0.2, `expected costBar ~100%, got ${costSum1}`);

    // 2. Fallback to model context window (1M) on null, 0, -1, and NaN
    for (const invalid of [null, 0, -1, Number.NaN]) {
      const hostFb = env.document.createElement("div");
      hostFb.append(
        buildMonitorView(makeState({ snapshot: makeNeonSnap(invalid, 77_000, 64_000, 3_000) })) as unknown as FakeElement,
      );
      assert.ok(hostFb.textContent.includes("of 1M"));
      assert.ok(hostFb.textContent.includes("8%"));
    }

    // 3. Overflow clamping when latestCached + latestNew + latestOutput > maxCtx
    const hostOver = env.document.createElement("div");
    hostOver.append(
      buildMonitorView(makeState({ snapshot: makeNeonSnap(100_000, 100_000, 80_000, 20_000) })) as unknown as FakeElement,
    );
    assert.ok(hostOver.textContent.includes("of 100K"));
    assert.ok(hostOver.textContent.includes("100%"));
    const overSegs = hostOver.querySelector(".prop-bar")?.querySelectorAll(".prop-seg") ?? [];
    assert.deepEqual(
      overSegs.map((s) => s.style.width),
      ["66.7%", "16.7%", "16.7%"],
    );

    // 4. Zero tokens: all 3 segments stay in DOM at 0.0% with no NaN
    const hostZero = env.document.createElement("div");
    hostZero.append(
      buildMonitorView(makeState({ snapshot: makeNeonSnap(512_000, 0, 0, 0) })) as unknown as FakeElement,
    );
    const zeroSegs = hostZero.querySelector(".prop-bar")?.querySelectorAll(".prop-seg") ?? [];
    assert.deepEqual(
      zeroSegs.map((s) => s.style.width),
      ["0.0%", "0.0%", "0.0%"],
    );
  });

  it("renders compaction-window info button and ultra-concise tooltip only when live compaction window is smaller than model full context", () => {
    const base = loadActiveSnapshot();
    const makeModelSnap = (
      provider: string,
      source: string,
      model: string,
      maxContextTokens: number | null,
    ): SettingsSnapshot => ({
      ...base,
      ls_telemetry_active: true,
      stats: {
        usage: {
          requests: 1,
          prompt_tokens: 77_000,
          cached_tokens: 64_000,
          output_tokens: 3_000,
          reasoning_tokens: 0,
          cache_hit_ratio: 64_000 / 77_000,
        },
        proxy_rss_bytes: 25_165_824,
        max_context_tokens: maxContextTokens,
        recent_calls: [
          {
            timestamp_ms: 1747300300000,
            provider,
            source,
            model,
            input_tokens: 77_000,
            cached_tokens: 64_000,
            output_tokens: 3_000,
            reasoning_tokens: 0,
            latency_ms: 400,
            cold_start: false,
            cache_break: false,
          },
        ],
        by_model: [
          {
            provider,
            source,
            model,
            requests: 1,
            input_tokens: 77_000,
            cached_tokens: 64_000,
            output_tokens: 3_000,
            reasoning_tokens: 0,
            total_latency_ms: 400,
          },
        ],
      },
    });

    const container = env.document.createElement("div");
    const monitorPanel = env.document.createElement("div");
    const otherPanel = env.document.createElement("div");
    const outsideBtn = env.document.createElement("button");
    otherPanel.append(outsideBtn);
    container.append(monitorPanel, otherPanel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);

    // 1. Codex 1.05M model with 783,700 live compaction window -> renders info button & "784K / 1.05M" badge
    monitorPanel.replaceChildren(
      buildMonitorView(
        makeState({
          snapshot: makeModelSnap("openai-codex", "proxy", "gpt-6.2-sol", 783_700),
        }),
        tooltip,
      ) as unknown as FakeElement,
    );
    const heroLeft = monitorPanel.querySelector(".hero-left");
    assert.ok(heroLeft, "expected .hero-left wrapper");
    const infoBtn = heroLeft.querySelector(".ctx-info-btn");
    assert.ok(infoBtn, "expected .ctx-info-btn when liveMaxCtx < modelMaxCtx");
    assert.equal(infoBtn.getAttribute("type"), "button");
    assert.equal(
      infoBtn.getAttribute("aria-label"),
      "Why the compaction window is smaller than the full context window",
    );
    assert.ok(infoBtn.querySelector("svg"), "expected SVG info icon inside button");

    const tipEl = container.querySelector("#model-tooltip");
    assert.ok(tipEl, "expected #model-tooltip");

    // Hover opens tooltip with ultra-concise copy (no .tip-meta formula block)
    infoBtn.dispatchEvent(new FakeEvent("mouseenter"));
    assert.ok(tipEl.classList.contains("visible"));
    assert.equal(infoBtn.getAttribute("aria-describedby"), "model-tooltip");
    assert.ok(tipEl.querySelector(".tip-title")?.textContent.includes("Compaction window"));
    assert.equal(tipEl.querySelector(".tip-id")?.textContent, "784K / 1.05M");
    assert.equal(
      tipEl.querySelector(".tip-desc")?.textContent,
      "Compacts early to reserve room for max output, turn overflow, and the summary prompt.",
    );
    assert.equal(tipEl.querySelector(".tip-meta"), null, "tooltip must omit .tip-meta formula block");

    // Mouseleave schedules hide
    infoBtn.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(infoBtn.getAttribute("aria-describedby"), null);

    // Clicking does NOT open or pin the tooltip (hover/focus only)
    infoBtn.dispatchEvent(new FakeEvent("click"));
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(infoBtn.getAttribute("aria-describedby"), null);

    // Focus opens, blur closes immediately
    infoBtn.dispatchEvent(new FakeEvent("focus"));
    assert.ok(tipEl.classList.contains("visible"));
    // Clicking while visible does NOT toggle it off
    infoBtn.dispatchEvent(new FakeEvent("click"));
    assert.ok(tipEl.classList.contains("visible"));
    infoBtn.dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    // hideIfInside hides when anchor is inside monitorPanel, but preserves when outside
    infoBtn.dispatchEvent(new FakeEvent("mouseenter"));
    assert.ok(tipEl.classList.contains("visible"));
    tooltip.hideIfInside(otherPanel as unknown as HTMLElement);
    assert.ok(tipEl.classList.contains("visible"));
    tooltip.hideIfInside(monitorPanel as unknown as HTMLElement);
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(infoBtn.getAttribute("aria-describedby"), null);

    // 2. Gemini 1M model with 512K live compaction window -> badge "512K / 1M"
    monitorPanel.replaceChildren(
      buildMonitorView(
        makeState({
          snapshot: makeModelSnap("antigravity", "builtin", "gemini-4-neon", 512_000),
        }),
        tooltip,
      ) as unknown as FakeElement,
    );
    const geminiBtn = monitorPanel.querySelector(".ctx-info-btn");
    assert.ok(geminiBtn, "expected .ctx-info-btn for 512K / 1M Gemini");
    assert.ok(monitorPanel.querySelector(".hero-sub")?.contains(geminiBtn), "info belongs with the window limit");
    geminiBtn.dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipEl.querySelector(".tip-id")?.textContent, "512K / 1M");
    tooltip.hideNow();

    // 3. Omitted when liveMaxCtx is null/invalid or >= modelMaxCtx (e.g., Claude 200K at 200K, Gemini 1M at 1M)
    for (const [model, maxCtx] of [
      ["gemini-4-neon", null],
      ["gemini-4-neon", 0],
      ["gemini-4-neon", 1_000_000],
      ["claude-sonnet-4-6", 200_000],
    ] as const) {
      monitorPanel.replaceChildren(
        buildMonitorView(
          makeState({
            snapshot: makeModelSnap("antigravity", "builtin", model, maxCtx),
          }),
          tooltip,
        ) as unknown as FakeElement,
      );
      assert.equal(
        monitorPanel.querySelector(".ctx-info-btn"),
        null,
        `expected no .ctx-info-btn for ${model} with max_context_tokens=${String(maxCtx)}`,
      );
    }

    tooltip.destroy();
  });

  it("renders main vs sub-agent two-tone stacked bars, conditional legend, tooltips, and meta copy", () => {
    const base = loadActiveSnapshot();

    // Case 1: No sub-agents -> Card 1 "Main" header title on left + model on right + Cost footer; Card 2 "Overall usage"
    const mainOnlyHost = env.document.createElement("div");
    mainOnlyHost.append(buildMonitorView(makeState({ snapshot: base })) as unknown as FakeElement);
    const mainOnlyCards = mainOnlyHost.querySelectorAll(".card");
    const mainOnlyCard1 = mainOnlyCards[0];
    const mainOnlyCard = mainOnlyCards[1];
    const mainOnlyHdr = mainOnlyCard1.querySelector(".mon-model-hdr")!;
    assert.equal(mainOnlyHdr.children[0]?.className, "mon-hdr-scope");
    assert.equal(mainOnlyHdr.children[1]?.className, "mon-hdr-model");
    assert.equal(mainOnlyCard1.querySelector("h2.sec-t.mon-scope-title")?.textContent, "Main");
    assert.equal(mainOnlyCard1.querySelector(".mon-scope-pill"), null);
    assert.ok(mainOnlyCard1.querySelector(".mon-hdr-scope .mon-meta-sep"));
    assert.ok(mainOnlyCard1.querySelector(".mon-hdr-scope .mon-time")?.textContent);
    assert.ok(mainOnlyCard1.querySelector(".mon-hdr-model .tag")?.textContent);
    assert.ok(mainOnlyCard1.querySelector(".mon-hdr-model .mon-model-name")?.textContent);
    assert.equal(
      mainOnlyCard1.querySelector(".cost-foot-hdr")?.children[0]?.textContent,
      "Est. cost",
    );
    assert.equal(mainOnlyCard.querySelector("h2.sec-t")?.textContent, "Overall usage");
    assert.equal(mainOnlyCard.querySelector(".sec-count"), null);
    assert.equal(mainOnlyCard.querySelector(".bk-legend"), null);
    assert.ok(mainOnlyCard.querySelector(".sec-total"));
    assert.equal(mainOnlyCard.querySelectorAll(".bk-bar-fill").length, 2);
    assert.equal(mainOnlyCard.querySelectorAll(".bk-bar-sub").length, 0);
    assert.equal(mainOnlyCard.querySelectorAll(".bk-bar-gap").length, 0);

    // Case 2: Sub-agent-only rows (plural & singular) -> conditional legend + lighter .bk-bar-sub + sub-agent meta
    const subOnlySnap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        usage: {
          requests: 51,
          prompt_tokens: 11_200_000,
          cached_tokens: 10_400_000,
          output_tokens: 41_000,
          reasoning_tokens: 0,
          cache_hit_ratio: 0.93,
        },
        by_model: [
          {
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-hydrogen",
            requests: 50,
            input_tokens: 11_100_000,
            cached_tokens: 10_323_000,
            output_tokens: 40_000,
            reasoning_tokens: 0,
            total_latency_ms: 15_000,
            subagent: {
              requests: 50,
              input_tokens: 11_100_000,
              cached_tokens: 10_323_000,
              output_tokens: 40_000,
              reasoning_tokens: 0,
            },
          },
          {
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: 100_000,
            cached_tokens: 77_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            total_latency_ms: 400,
            subagent: {
              requests: 1,
              input_tokens: 100_000,
              cached_tokens: 77_000,
              output_tokens: 1_000,
              reasoning_tokens: 0,
            },
          },
        ],
      },
    };
    const subOnlyHost = env.document.createElement("div");
    subOnlyHost.append(
      buildMonitorView(makeState({ snapshot: subOnlySnap })) as unknown as FakeElement,
    );
    const subOnlyCards = subOnlyHost.querySelectorAll(".card");
    const subOnlyCard1 = subOnlyCards[0];
    const subOnlyCard = subOnlyCards[1];
    assert.equal(subOnlyCard1.querySelector("h2.sec-t.mon-scope-title")?.textContent, "Sub-agent");
    assert.equal(subOnlyCard1.querySelectorAll(".tile .tile-k")[0]?.textContent, "Session cache");
    assert.equal(
      subOnlyCard1.querySelector(".cost-foot-hdr")?.children[0]?.textContent,
      "Sub-agent of test-roo \u00b7 est. cost",
    );
    // Every row in this fixture is pure sub-agent spend, so the main-thread scope has
    // nothing to price; the money is on the overall foot below it.
    assert.equal(subOnlyCard1.querySelector(".cost-foot-val")?.textContent, "\u2014");
    assert.ok(
      (subOnlyCard.querySelector(".sec-total")?.textContent ?? "").startsWith("\u2248 $"),
    );
    assert.equal(subOnlyCard.querySelector("h2.sec-t")?.textContent, "Overall usage");
    assert.equal(subOnlyCard.querySelector(".sec-count"), null);
    assert.ok(subOnlyCard.querySelector(".sec-total"));
    const legend = subOnlyCard.querySelector(".bk-legend");
    assert.ok(legend);
    assert.ok(legend.querySelector(".bk-legend-dot.is-main"));
    assert.ok(legend.querySelector(".bk-legend-dot.is-sub"));
    assert.ok(legend.textContent.includes("Main"));
    assert.ok(legend.textContent.includes("Sub-agents"));

    const subOnlyBars = subOnlyCard.querySelectorAll(".bk-bar");
    assert.equal(subOnlyBars.length, 2);
    assert.equal(subOnlyBars[0].querySelectorAll(".bk-bar-fill").length, 0);
    assert.equal(subOnlyBars[0].querySelectorAll(".bk-bar-gap").length, 0);
    const subSeg0 = subOnlyBars[0].querySelector(".bk-bar-sub");
    assert.ok(subSeg0);
    assert.ok(subSeg0.title.includes("Sub-agents:"));
    assert.ok(subSeg0.title.includes("50 calls"));

    const subOnlyMetas = subOnlyCard.querySelectorAll(".bk-meta").map((m) => m.textContent);
    assert.ok(subOnlyMetas[0].startsWith("50 sub-agent calls \u00b7 "));
    assert.ok(subOnlyMetas[1].startsWith("1 sub-agent call \u00b7 "));

    // Case 3: Mixed main + sub-agents (priced + unpriced) -> legend + main + gap + sub + mixed meta
    const mixedSnap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        usage: {
          requests: 70,
          prompt_tokens: 16_500_000,
          cached_tokens: 14_650_000,
          output_tokens: 59_000,
          reasoning_tokens: 0,
          cache_hit_ratio: 0.89,
        },
        by_model: [
          {
            provider: "gemini",
            source: "proxy",
            model: "gemini-4-hydrogen",
            requests: 68,
            input_tokens: 16_400_000,
            cached_tokens: 14_596_000,
            output_tokens: 58_000,
            reasoning_tokens: 0,
            total_latency_ms: 20_000,
            subagent: {
              requests: 50,
              input_tokens: 11_100_000,
              cached_tokens: 10_323_000,
              output_tokens: 40_000,
              reasoning_tokens: 0,
            },
          },
          {
            provider: "antigravity",
            source: "builtin",
            model: "antigravity-builtin",
            requests: 2,
            input_tokens: 100_000,
            cached_tokens: 54_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            total_latency_ms: 900,
            subagent: {
              requests: 1,
              input_tokens: 50_000,
              cached_tokens: 27_000,
              output_tokens: 500,
              reasoning_tokens: 0,
            },
          },
        ],
      },
    };
    const mixedHost = env.document.createElement("div");
    mixedHost.append(
      buildMonitorView(makeState({ snapshot: mixedSnap })) as unknown as FakeElement,
    );
    const mixedCards = mixedHost.querySelectorAll(".card");
    const mixedCard1 = mixedCards[0];
    const mixedCard = mixedCards[1];
    assert.equal(mixedCard1.querySelector("h2.sec-t.mon-scope-title")?.textContent, "Main");
    assert.equal(mixedCard1.querySelectorAll(".tile .tile-k")[0]?.textContent, "Session cache");
    assert.equal(
      mixedCard1.querySelector(".cost-foot-hdr")?.children[0]?.textContent,
      "Est. cost",
    );
    assert.equal(mixedCard.querySelector("h2.sec-t")?.textContent, "Overall usage");
    assert.ok(mixedCard.querySelector(".bk-legend"));
    // Two scopes, two totals: the top foot is the main thread, the bottom one is the tree.
    assert.equal(mixedCard.querySelectorAll(".prop-bar").length, 0);
    const mainUsd = Number.parseFloat(
      (mixedCard1.querySelector(".cost-foot-val")?.textContent ?? "").replace(/[^0-9.]/g, ""),
    );
    const overallUsd = Number.parseFloat(
      (mixedCard.querySelector(".sec-total")?.textContent ?? "").replace(/[^0-9.]/g, ""),
    );
    assert.ok(
      Number.isFinite(mainUsd) && Number.isFinite(overallUsd) && mainUsd > 0 && overallUsd > mainUsd,
      `expected 0 < main (${mainUsd}) < overall (${overallUsd})`,
    );
    const mixedBars = mixedCard.querySelectorAll(".bk-bar");
    assert.equal(mixedBars.length, 2);

    // Priced mixed row (100% of priced session cost): main + gap + sub summing to 100%
    const mainSeg0 = mixedBars[0].querySelector(".bk-bar-fill");
    const gapSeg0 = mixedBars[0].querySelector(".bk-bar-gap");
    const subMixSeg0 = mixedBars[0].querySelector(".bk-bar-sub");
    assert.ok(mainSeg0 && gapSeg0 && subMixSeg0);
    const sumPct0 =
      Number.parseFloat(mainSeg0.style.width) + Number.parseFloat(subMixSeg0.style.width);
    assert.ok(Math.abs(sumPct0 - 100) <= 0.2, `expected mixed priced bar ~100%, got ${sumPct0}`);
    assert.ok(mainSeg0.title.includes("Main:"));
    assert.ok(mainSeg0.title.includes("18 calls"));
    assert.ok(subMixSeg0.title.includes("Sub-agents:"));
    assert.ok(subMixSeg0.title.includes("50 calls"));

    const mixedMetas = mixedCard.querySelectorAll(".bk-meta").map((m) => m.textContent);
    assert.ok(mixedMetas[0].startsWith("68 calls (18 main \u00b7 50 sub-agents) \u00b7 "));
    assert.ok(mixedMetas[1].startsWith("2 calls (1 main \u00b7 1 sub-agent) \u00b7 "));
    // Unpriced row in mixed session gets 0% bar (no spurious token segments) and plain token label
    assert.equal(mixedBars[1].querySelectorAll(".bk-bar-fill, .bk-bar-sub").length, 0);
    const mixedVals = mixedCard.querySelectorAll(".bk-val").map((v) => v.textContent);
    assert.equal(mixedVals[1], "101K");

    // Unpriced-only mixed session splits by token share (50% / 50% of 100%)
    const unpricedMixedSnap: SettingsSnapshot = {
      ...base,
      stats: {
        ...base.stats!,
        usage: {
          requests: 2,
          prompt_tokens: 100_000,
          cached_tokens: 54_000,
          output_tokens: 1_000,
          reasoning_tokens: 0,
          cache_hit_ratio: 0.54,
        },
        by_model: [mixedSnap.stats!.by_model[1]],
      },
    };
    const unpricedHost = env.document.createElement("div");
    unpricedHost.append(
      buildMonitorView(makeState({ snapshot: unpricedMixedSnap })) as unknown as FakeElement,
    );
    const unpricedCard1 = unpricedHost.querySelectorAll(".card")[0];
    const unpricedCard2 = unpricedHost.querySelectorAll(".card")[1];
    assert.equal(unpricedCard1.querySelector(".cost-foot-val")?.textContent, "\u2014");
    const unpricedBar = unpricedCard2.querySelector(".bk-bar")!;
    const uMain = unpricedBar.querySelector(".bk-bar-fill");
    const uGap = unpricedBar.querySelector(".bk-bar-gap");
    const uSub = unpricedBar.querySelector(".bk-bar-sub");
    assert.ok(uMain && uGap && uSub);
    assert.equal(uMain.style.width, "50.0%");
    assert.equal(uSub.style.width, "50.0%");
    assert.ok(uMain.title.includes("tokens (1 call)"));
    assert.ok(uSub.title.includes("tokens (1 call)"));

    // Empty recent_calls falls back to the conversation's top model in the log — there is no
    // main-only projection to skip sub-agent-only rows any more — and omits the timestamp.
    const noRecentMixedSnap: SettingsSnapshot = {
      ...mixedSnap,
      stats: {
        ...mixedSnap.stats!,
        recent_calls: [],
        by_model: [
          subOnlySnap.stats!.by_model[0],
          mixedSnap.stats!.by_model[0],
        ],
      },
    };
    const noRecentHost = env.document.createElement("div");
    noRecentHost.append(
      buildMonitorView(makeState({ snapshot: noRecentMixedSnap })) as unknown as FakeElement,
    );
    const noRecentCard1 = noRecentHost.querySelectorAll(".card")[0];
    assert.equal(noRecentCard1.querySelector(".mon-hdr-model .tag")?.textContent, "Antigravity");
    assert.equal(noRecentCard1.querySelector("h2.sec-t.mon-scope-title")?.textContent, "Main");
    assert.equal(noRecentCard1.querySelector(".mon-meta-sep"), null);
    assert.equal(noRecentCard1.querySelector(".mon-time"), null);

    // computeMonitorSignature changes when subagent field changes
    const noSubRow = { ...mixedSnap.stats!.by_model[0], subagent: null };
    const sigWithSub = computeMonitorSignature(makeState({ snapshot: mixedSnap }));
    const sigWithoutSub = computeMonitorSignature(
      makeState({
        snapshot: {
          ...mixedSnap,
          stats: { ...mixedSnap.stats!, by_model: [noSubRow, mixedSnap.stats!.by_model[1]] },
        },
      }),
    );
    assert.notEqual(sigWithSub, sigWithoutSub);
  });
});


describe("Monitor call strip overflow, hover tooltips, keyboard nav & polling stability", () => {
  function makeRecentCalls(count: number) {
    return Array.from({ length: count }, (_, i) => ({
      timestamp_ms: 1747300000000 + i * 60_000,
      provider: i % 3 === 0 ? "gemini" : "antigravity",
      source: i % 3 === 0 ? "proxy" : "builtin",
      model: i % 3 === 0 ? "gemini-4-carbon" : "gemini-4-neon",
      input_tokens: 10_000 + i * 1_000,
      cached_tokens: i === 0 || i === count - 2 ? 0 : 8_000 + i * 500,
      output_tokens: 400 + i * 10,
      reasoning_tokens: i % 4 === 0 ? 150 : 0,
      latency_ms: 300 + i * 25,
      cold_start: i === 0,
      cache_break: i === count - 2,
    }));
  }

  function makeSnapWithCalls(calls: ReturnType<typeof makeRecentCalls>): SettingsSnapshot {
    const base = loadActiveSnapshot();
    return {
      ...base,
      stats: {
        ...base.stats!,
        usage: {
          ...base.stats!.usage,
          requests: Math.max(1, calls.length),
        },
        recent_calls: calls,
      },
    };
  }

  it("computeVisibleCallWindow handles 0, 1, 5, 32 calls across narrow, wide, and 0px fallback widths", () => {
    assert.deepEqual(computeVisibleCallWindow(0, 0), { visibleCount: 0, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(0, 200), { visibleCount: 0, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(1, 0), { visibleCount: 1, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(1, 8), { visibleCount: 1, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(1, 11), { visibleCount: 1, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(5, 0), { visibleCount: 5, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(5, 55), { visibleCount: 5, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(5, 54), { visibleCount: 3, truncated: true });
    assert.deepEqual(computeVisibleCallWindow(32, 0), { visibleCount: 32, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(32, 352), { visibleCount: 32, truncated: false });
    assert.deepEqual(computeVisibleCallWindow(32, 500), { visibleCount: 32, truncated: false });
    // Narrow Aux Panel (~120px for dots): floor((120 - 12) / 11) = 9
    assert.deepEqual(computeVisibleCallWindow(32, 120), { visibleCount: 9, truncated: true });
    // Extremely tight width still shows at least 1 latest pill
    assert.deepEqual(computeVisibleCallWindow(32, 10), { visibleCount: 1, truncated: true });
  });

  it("tail-slices latest-first, toggles leading ellipsis, and repairs roving tabindex & tooltip on shrink", () => {
    const container = env.document.createElement("div");
    const panel = env.document.createElement("div");
    container.append(panel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);

    const calls = makeRecentCalls(32);
    panel.replaceChildren(
      buildMonitorView(makeState({ snapshot: makeSnapWithCalls(calls) }), tooltip) as unknown as FakeElement,
    );

    const dotsWrap = panel.querySelector(".call-dots")!;
    const moreEl = dotsWrap.querySelector(".call-dots-more")!;
    const pills = dotsWrap.querySelectorAll("button.cdot");
    assert.equal(pills.length, 32);
    assert.equal(moreEl.getAttribute("aria-hidden"), "true");
    assert.equal(moreEl.textContent, "\u2026");

    // Default 0px fallback -> all 32 visible, ellipsis hidden, rightmost pill has tabindex="0"
    applyVisibleCallWindow(dotsWrap as unknown as HTMLElement, tooltip);
    assert.equal(moreEl.hidden, true);
    assert.equal(pills.filter((p) => !p.hidden).length, 32);
    assert.equal(pills[31].getAttribute("tabindex"), "0");
    assert.equal(pills[0].getAttribute("tabindex"), "-1");

    // Narrow to 120px -> 9 rightmost pills visible (indices 23..31), 0..22 hidden, leading … shown
    dotsWrap.clientWidth = 120;
    applyVisibleCallWindow(dotsWrap as unknown as HTMLElement, tooltip);
    assert.equal(moreEl.hidden, false);
    for (let i = 0; i < 32; i += 1) {
      assert.equal(pills[i].hidden, i < 23, `pill ${i} hidden state at 120px`);
    }

    // Keyboard roving tabindex operates only across visible pills (23..31)
    pills[31].focus();
    const tipEl = container.querySelector("#model-tooltip")!;
    assert.ok(tipEl.classList.contains("visible"));

    dotsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Home" }));
    assert.equal(env.document.activeElement, pills[23]);
    assert.equal(pills[23].getAttribute("tabindex"), "0");
    assert.equal(pills[31].getAttribute("tabindex"), "-1");

    // ArrowLeft at leftmost visible pill stays clamped at 23 (never enters hidden 22)
    dotsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowLeft" }));
    assert.equal(env.document.activeElement, pills[23]);

    // ArrowRight steps to 24
    dotsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowRight" }));
    assert.equal(env.document.activeElement, pills[24]);
    assert.equal(pills[24].getAttribute("tabindex"), "0");

    // Shrink further to 60px -> floor((60 - 12)/11) = 4 pills visible (indices 28..31)
    // Active pill 24 becomes hidden -> tabindex="0" repaired onto pill 31, tooltip dismissed
    dotsWrap.clientWidth = 60;
    applyVisibleCallWindow(dotsWrap as unknown as HTMLElement, tooltip);
    assert.equal(pills[24].hidden, true);
    assert.equal(pills[24].getAttribute("tabindex"), "-1");
    assert.equal(pills[31].getAttribute("tabindex"), "0");
    assert.equal(tipEl.classList.contains("visible"), false);

    // End key from rightmost visible pill stays on 31; wide width restores all 32 and hides …
    dotsWrap.clientWidth = 400;
    applyVisibleCallWindow(dotsWrap as unknown as HTMLElement, tooltip);
    assert.equal(moreEl.hidden, true);
    assert.equal(pills.filter((p) => !p.hidden).length, 32);

    tooltip.destroy();
  });

  it("renders 3-line call tooltips with tones, BYOM suffix, zero-input/clamped-cache/reasoning/latency guards, Escape/blur dismissal & 280px clamping", () => {
    const container = env.document.createElement("div");
    container.rect = { left: 0, top: 0, right: 280, bottom: 500, width: 280, height: 500 };
    const panel = env.document.createElement("div");
    container.append(panel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const tipEl = container.querySelector("#model-tooltip")!;
    tipEl.rect = { left: 0, top: 0, right: 240, bottom: 72, width: 240, height: 72 };

    const calls = [
      // 0: Cache hit, built-in, cached > input (clamped to 100%), reasoning > 0, latency > 0
      {
        timestamp_ms: 1747300000000,
        provider: "antigravity",
        source: "builtin",
        model: "gemini-4-neon",
        input_tokens: 10_000,
        cached_tokens: 12_500,
        cache_write_tokens: 5983,
        output_tokens: 500,
        reasoning_tokens: 200,
        latency_ms: 1450,
        cold_start: false,
        cache_break: false,
      },
      // 1: Cold prompt, BYOM proxy, input === 0 (no NaN% / omits % cache), latency === 0 (omitted), reasoning === 0
      {
        timestamp_ms: 1747300060000,
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-carbon",
        input_tokens: 0,
        cached_tokens: 0,
        output_tokens: 250,
        reasoning_tokens: 0,
        latency_ms: 0,
        cold_start: true,
        cache_break: false,
      },
      // 2: Cache break, BYOM Codex, normal input/cached
      {
        timestamp_ms: 1747300120000,
        provider: "openai-codex",
        source: "proxy",
        model: "gpt-6.2-sol",
        input_tokens: 20_000,
        cached_tokens: 0,
        output_tokens: 1_200,
        reasoning_tokens: 0,
        latency_ms: 820,
        cold_start: false,
        cache_break: true,
      },
    ];

    panel.replaceChildren(
      buildMonitorView(makeState({ snapshot: makeSnapWithCalls(calls) }), tooltip) as unknown as FakeElement,
    );
    const pills = panel.querySelectorAll("button.cdot");
    assert.deepEqual(
      pills.map((p) => p.className),
      ["cdot", "cdot cold", "cdot break"],
    );

    // 0: Cache hit (ok tone, built-in without provider suffix, clamped 100% cache, think, latency)
    pills[0].rect = { left: 4, top: 180, right: 15, bottom: 198, width: 11, height: 18 };
    pills[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.ok(tipEl.classList.contains("visible"));
    assert.equal(tipEl.querySelector(".tip-title")?.classList.contains("is-ok"), true);
    assert.ok(tipEl.querySelector(".tip-title")?.textContent.includes("Cache hit"));
    assert.match(tipEl.querySelector(".tip-id")?.textContent ?? "", /^\d{2}:\d{2}$/);
    assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Gemini 4 Neon \u00b7 1.4s");
    assert.equal(
      tipEl.querySelector(".tip-meta")?.textContent,
      "10K in (100% cache) \u00b7 500 out \u00b7 200 think \u00b7 6K cache write",
    );
    // Clamped inside 280px container (left >= 10, left + 240 <= 270)
    const left0 = Number.parseInt(tipEl.style.left, 10);
    assert.ok(left0 >= 10 && left0 <= 30, `expected clamped left near 10px, got ${left0}`);

    // 1: Cold prompt (muted tone, BYOM AI Studio suffix, latency omitted, input===0 omits % cache and has no NaN)
    pills[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.querySelector(".tip-title")?.classList.contains("is-muted"), true);
    assert.ok(tipEl.querySelector(".tip-title")?.textContent.includes("Cold prompt"));
    assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Gemini 4 Carbon (AI Studio)");
    assert.equal(tipEl.querySelector(".tip-meta")?.textContent, "0 in \u00b7 250 out");
    assert.equal(tipEl.textContent.includes("NaN"), false);
    assert.equal(tipEl.textContent.includes("cache write"), false);

    // 2: Cache break (warn tone, BYOM OpenAI Codex suffix, rightmost edge clamped in 280px frame)
    pills[2].rect = { left: 265, top: 180, right: 276, bottom: 198, width: 11, height: 18 };
    pills[2].focus();
    assert.equal(tipEl.querySelector(".tip-title")?.classList.contains("is-warn"), true);
    assert.ok(tipEl.querySelector(".tip-title")?.textContent.includes("Cache break"));
    assert.equal(
      tipEl.querySelector(".tip-desc")?.textContent,
      "GPT-6.2 Sol (OpenAI Codex) \u00b7 820ms",
    );
    assert.equal(tipEl.querySelector(".tip-meta")?.textContent, "20K in (0% cache) \u00b7 1.2K out");
    const left2 = Number.parseInt(tipEl.style.left, 10);
    assert.ok(left2 >= 10 && left2 + 240 <= 270, `expected right-clamped left <= 30px, got ${left2}`);

    // Escape dismisses tooltip
    pills[2].dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(tipEl.classList.contains("visible"), false);

    // Focus then blur dismisses tooltip
    pills[2].focus();
    assert.equal(tipEl.classList.contains("visible"), true);
    pills[2].blur();
    assert.equal(tipEl.classList.contains("visible"), false);

    tooltip.destroy();
  });

  it("MonitorController defers DOM commit while tooltip is open inside monitorPanel, flushes on hide, and clears pending on tab switch", () => {
    const container = env.document.createElement("div");
    const monitorPanel = env.document.createElement("div");
    container.append(monitorPanel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const ctrl = createMonitorController(monitorPanel as unknown as HTMLElement, tooltip);

    const state1 = makeState({ snapshot: makeSnapWithCalls(makeRecentCalls(2)) });
    ctrl.update(state1);
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 2);

    // Hover a pill -> tooltip is open inside monitorPanel
    const pill0 = monitorPanel.querySelectorAll("button.cdot")[0];
    pill0.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tooltip.isOpenInside(monitorPanel as unknown as HTMLElement), true);

    // New poll snapshot arrives with 4 calls -> deferred, DOM stays at 2 pills and tooltip stays open
    const state2 = makeState({ snapshot: makeSnapWithCalls(makeRecentCalls(4)) });
    ctrl.update(state2);
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 2);
    assert.equal(tooltip.isOpenInside(monitorPanel as unknown as HTMLElement), true);

    // Mouseleave + timer flush -> tooltip hides -> onHide immediately commits state2 (4 pills)
    pill0.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tooltip.isOpenInside(monitorPanel as unknown as HTMLElement), false);
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 4);

    // Hover again, receive state3 (6 calls), then switch tab away (clearPending + hideIfInside + hidden=true)
    const pill3 = monitorPanel.querySelectorAll("button.cdot")[3];
    pill3.dispatchEvent(new FakeEvent("mouseenter"));
    const state3 = makeState({ snapshot: makeSnapWithCalls(makeRecentCalls(6)) });
    ctrl.update(state3);
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 4);

    // Tab switch away: clearPending before hide prevents rebuild while leaving, and lastSig stays at state2
    ctrl.clearPending();
    tooltip.hideIfInside(monitorPanel as unknown as HTMLElement);
    monitorPanel.hidden = true;
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 4);

    // Returning to Monitor later commits state3 since lastSig was never advanced to state3
    monitorPanel.hidden = false;
    ctrl.update(state3);
    assert.equal(monitorPanel.querySelectorAll("button.cdot").length, 6);

    ctrl.destroy();
    tooltip.destroy();
  });
});


describe("Monitor cache-write cost split (main thread vs sub-agent)", () => {
  it("bills sub-agent cache writes only in the overall foot, never the main-thread top card", () => {
    const base = loadActiveSnapshot();
    const row = {
      provider: "opencode-go",
      source: "proxy",
      model: "ocgo-claude-haiku-5-5",
      requests: 2,
      input_tokens: 24_012_000,
      cached_tokens: 11_966_000,
      cache_write_tokens: 11_966_000,
      output_tokens: 396_000,
      reasoning_tokens: 80_000,
      total_latency_ms: 200,
      subagent: {
        requests: 1,
        input_tokens: 12_006_000,
        cached_tokens: 5_966_000,
        cache_write_tokens: 6_000_000,
        output_tokens: 198_000,
        reasoning_tokens: 40_000,
      },
    };
    const snap: SettingsSnapshot = {
      ...base,
      ls_telemetry_active: true,
      session_usage: {
        scope: {
          conversation_id: "cache-write-conv",
          root_conversation_id: "cache-write-root",
          is_subagent: false,
          conversation_count: 1,
          since_utc: null,
        },
        totals: {
          requests: 2,
          input: 24_012_000,
          cached: 11_966_000,
          cache_write: 11_966_000,
          output: 396_000,
          reasoning: 80_000,
          cache_hit_ratio: 0.4983,
        },
        by_model: [row],
        generated_at_utc: "2026-05-15T10:00:00Z",
        last_persisted_at_utc: "2026-05-15T10:00:00Z",
      },
      stats: {
        usage: {
          requests: 2,
          prompt_tokens: 24_012_000,
          cached_tokens: 11_966_000,
          cache_write_tokens: 11_966_000,
          output_tokens: 396_000,
          reasoning_tokens: 80_000,
          cache_hit_ratio: 0.4983,
        },
        proxy_rss_bytes: null,
        max_context_tokens: null,
        recent_calls: [
          {
            timestamp_ms: 1747300000000,
            provider: "opencode-go",
            source: "proxy",
            model: "ocgo-claude-haiku-5-5",
            input_tokens: 12_006_000,
            cached_tokens: 0,
            cache_write_tokens: 11_966_000,
            output_tokens: 158_000,
            reasoning_tokens: 40_000,
            latency_ms: 100,
            cold_start: true,
            cache_break: false,
          },
        ],
        by_model: [row],
      },
    };
    const host = env.document.createElement("div");
    host.append(buildMonitorView(makeState({ snapshot: snap })) as unknown as FakeElement);

    // Main-thread slice only: 1 call, 12_006_000 in (5_966_000 written), 198k out.
    // Sub-agent carries 6_000_000 writes + 5_966_000 cached, so this fails
    // if mainThreadRows() stops subtracting the sub-agent slice.
    const expectedMain = estimateSessionSummary([
      {
        provider: "opencode-go",
        source: "proxy",
        model: "ocgo-claude-haiku-5-5",
        requests: 1,
        input_tokens: 12_006_000,
        cached_tokens: 6_000_000,
        cache_write_tokens: 5_966_000,
        output_tokens: 198_000,
        reasoning_tokens: 40_000,
        total_latency_ms: 100,
      },
    ]);
    assert.ok(Math.abs(expectedMain.cacheWriteUsd - 0.74575) < 1e-9);
    assert.ok(Math.abs(expectedMain.totalUsd - 0.92875) < 1e-9);
    const topVal = host.querySelector(".cost-foot-val")?.textContent ?? "";
    assert.ok(topVal.startsWith("≈ $"), `expected priced top-card cost, got ${topVal}`);
    const topUsd = Number.parseFloat(topVal.replace(/[^0-9.]/g, ""));
    assert.ok(
      Math.abs(topUsd - expectedMain.totalUsd) < 0.01,
      `top card ${topUsd} should equal main-thread cost ${expectedMain.totalUsd} (no sub-agent writes leaked)`,
    );
    const expectedOverall = estimateSessionSummary([row]);
    assert.ok(Math.abs(expectedOverall.cacheWriteUsd - 1.49575) < 1e-9);
    assert.ok(Math.abs(expectedOverall.totalUsd - 1.86141) < 1e-9);
    assert.ok(expectedOverall.totalUsd > expectedMain.totalUsd + 0.5);
    const overallVal = host.querySelector(".sec-total")?.textContent ?? "";
    const overallUsd = Number.parseFloat(overallVal.replace(/[^0-9.]/g, ""));
    assert.ok(
      Math.abs(overallUsd - expectedOverall.totalUsd) < 0.01,
      `overall ${overallUsd} should equal whole-tree cost ${expectedOverall.totalUsd}`,
    );
    const breakdownVal = host.querySelector(".bk-val")?.textContent ?? "";
    const breakdownUsd = Number.parseFloat(/\$([0-9.]+)/.exec(breakdownVal)?.[1] ?? "NaN");
    assert.ok(
      Math.abs(breakdownUsd - expectedOverall.totalUsd) < 0.01,
      `breakdown ${breakdownUsd} should equal whole-tree cost ${expectedOverall.totalUsd}`,
    );
    // Priced legend folds cache-write into the "new" term so segments sum to the total.
    const legend = host.querySelector(".cost-foot-legend");
    assert.ok(legend !== null);
    assert.ok(
      legend.textContent.includes("new"),
      `expected new-input legend term, got ${legend.textContent}`,
    );
    const segs = host.querySelectorAll(".cost-foot .prop-bar .prop-seg");
    const widthSum = segs.reduce((acc, s) => acc + Number.parseFloat(s.style.width || "0"), 0);
    assert.ok(Math.abs(widthSum - 100) <= 0.2, `expected segments to fill 100%, got ${widthSum}`);
  });
});
