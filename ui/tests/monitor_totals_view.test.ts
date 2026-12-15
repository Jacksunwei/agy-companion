import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { mergeSessionModelRows, mergeUsageModelRows } from "../src/breakdown.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import { createTooltipController } from "../src/dom.ts";
import { buildMonitorView, computeMonitorSignature, resetMonitorTotalsGuard } from "../src/monitor.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { loadActiveSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("Monitor conversation totals come from the usage log", () => {
  const modelRow = (over: Record<string, unknown> = {}) => ({
    provider: "ollama",
    source: "proxy",
    model: "deepseek-v4.1-flash:1017",
    model_display_name: "DeepSeek V4.1 Flash",
    requests: 1,
    input_tokens: 1_000,
    cached_tokens: 900,
    output_tokens: 10,
    reasoning_tokens: 0,
    total_latency_ms: 1_000,
    subagent: null,
    ...over,
  });

  const session = (over: Record<string, unknown> = {}) => ({
    scope: {
      conversation_id: "conv-a",
      // 40 characters: the label keeps the first 8.
      root_conversation_id: "0123456789abcdef0123456789abcdef01234567",
      is_subagent: false,
      conversation_count: 9,
      since_utc: null,
    },
    totals: {
      requests: 1_444,
      input: 216_300_000,
      cached: 208_570_000,
      output: 700_000,
      reasoning: 0,
      cache_hit_ratio: 0.964,
    },
    by_model: [modelRow({ requests: 1_444, input_tokens: 216_300_000, cached_tokens: 208_570_000, output_tokens: 700_000 })],
    generated_at_utc: "2026-12-03T05:43:00Z",
    last_persisted_at_utc: "2026-12-03T05:42:58Z",
    ...over,
  });

  const statsWithFold = (requests: number, input: number) => ({
    usage: {
      requests,
      prompt_tokens: input,
      cached_tokens: Math.floor(input * 0.9),
      output_tokens: 1_000,
      reasoning_tokens: 0,
      cache_hit_ratio: 0.9,
    },
    proxy_rss_bytes: null,
    max_context_tokens: null,
    recent_calls: [],
    by_model: [modelRow({ requests, input_tokens: input, cached_tokens: Math.floor(input * 0.9) })],
  });

  function render(snapshot: SettingsSnapshot) {
    const host = env.document.createElement("div");
    host.append(buildMonitorView(makeState({ snapshot })) as unknown as FakeElement);
    return host;
  }

  it("renders the log's numbers, not the live fold's", () => {
    const base = loadActiveSnapshot();
    const snap: SettingsSnapshot = {
      ...base,
      stats: statsWithFold(372, 39_700_000),
      session_usage: session(),
    };
    resetMonitorTotalsGuard();
    const host = render(snap);

    // The fold says 372 calls / 39.7M; the log says 1444 / 216.3M. The log wins.
    const calls = host.querySelectorAll(".tile")[1];
    assert.equal(calls.querySelector(".tile-v")?.textContent, "216.3M");
    assert.equal(calls.querySelector(".tile-s")?.textContent, "1444 calls");
    assert.equal(host.textContent.includes("372"), false);
    // 208.57M of 216.3M is 96% cached.
    assert.equal(host.querySelectorAll(".tile")[0].querySelector(".tile-v")?.textContent, "96%");
    // The live prompt strip still comes from the fold.
    assert.ok(host.querySelector(".hero-val"));
  });

  it("labels each foot with its own scope", () => {
    const base = loadActiveSnapshot();
    const host = render({ ...base, stats: statsWithFold(1_444, 216_300_000), session_usage: session() });
    assert.equal(
      host.querySelector(".cost-foot-hdr span")?.textContent,
      "Est. cost",
    );
    assert.equal(host.querySelector(".cost-foot-note"), null);

    const subHost = render({
      ...base,
      stats: statsWithFold(1_444, 216_300_000),
      session_usage: session({
        scope: { ...session().scope, is_subagent: true },
      }),
    });
    assert.equal(
      subHost.querySelector(".cost-foot-hdr span")?.textContent,
      "Sub-agent of 01234567 \u00b7 est. cost",
    );
  });

  it("says the log is unavailable when the payload is null, and never renders zeros", () => {
    const base = loadActiveSnapshot();
    const host = render({ ...base, stats: null, session_usage: null });
    assert.ok(host.textContent.includes("Usage log unavailable \u00b7 partial"));
    assert.equal(host.textContent.includes("$0.00"), false);
    assert.equal(host.textContent.includes("0%"), false);
    assert.equal(host.querySelectorAll(".tile").length, 0);
  });

  it("says no calls yet for a readable log with zero requests", () => {
    const base = loadActiveSnapshot();
    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: { requests: 0, input: 0, cached: 0, output: 0, reasoning: 0, cache_hit_ratio: 0 },
        by_model: [],
      }),
    });
    assert.ok(host.textContent.includes("No calls yet \u00b7 waiting for your first response"));
    assert.equal(host.textContent.includes("$0.00"), false);
    assert.equal(host.textContent.includes("0%"), false);
    assert.equal(host.querySelectorAll(".tile").length, 0);
  });

  it("renders every by-model row, with no 32-model cap", () => {
    const base = loadActiveSnapshot();
    const rows = Array.from({ length: 40 }, (_, index) =>
      modelRow({
        model: `model-${index}`,
        provider: "ollama",
        requests: 40 - index,
        input_tokens: (40 - index) * 1_000,
        cached_tokens: (40 - index) * 900,
        subagent: index % 2 === 0 ? { requests: 1, input_tokens: 100, cached_tokens: 90, output_tokens: 1, reasoning_tokens: 0 } : null,
      }),
    );
    const host = render({
      ...base,
      stats: statsWithFold(1_000, 1_000_000),
      session_usage: session({
        totals: { requests: 820, input: 820_000, cached: 738_000, output: 820, reasoning: 0, cache_hit_ratio: 0.9 },
        by_model: rows,
      }),
    });
    assert.equal(host.querySelectorAll(".bk-meta").length, 40);
    assert.equal(host.querySelectorAll(".breakdown-list > div").length, 40);
  });

  it("renders a decreasing payload as-is and flags it instead of clamping", () => {
    const base = loadActiveSnapshot();
    const originalWarn = console.warn;
    const warnings: string[] = [];
    console.warn = (...args: unknown[]) => {
      warnings.push(args.map(String).join(" "));
    };
    try {
      resetMonitorTotalsGuard();
      const high = render({ ...base, stats: statsWithFold(10, 100_000), session_usage: session() });
      assert.equal(high.querySelectorAll(".tile")[1].querySelector(".tile-s")?.textContent, "1444 calls");

      const low = render({
        ...base,
        stats: statsWithFold(10, 100_000),
        session_usage: session({
          totals: { requests: 12, input: 1_000, cached: 900, output: 1, reasoning: 0, cache_hit_ratio: 0.9 },
          by_model: [modelRow({ requests: 12, input_tokens: 1_000, cached_tokens: 900 })],
        }),
      });
      assert.equal(
        low.querySelectorAll(".tile")[1].querySelector(".tile-s")?.textContent,
        "12 calls",
        "a fall must be visible, not averaged away",
      );
      assert.equal(low.querySelector(".cost-foot")?.getAttribute("data-decreasing"), "true");
      assert.ok(
        warnings.some((line) => line.includes("fell") && line.includes("1444") && line.includes("12")),
      );
    } finally {
      console.warn = originalWarn;
      resetMonitorTotalsGuard();
    }
  });

  it("marks a partially priced session with a lower bound instead of a bare total", () => {
    const base = loadActiveSnapshot();
    const host = render({
      ...base,
      stats: statsWithFold(2, 2_000),
      session_usage: session({
        totals: { requests: 2, input: 2_000, cached: 1_800, output: 20, reasoning: 0, cache_hit_ratio: 0.9 },
        by_model: [
          modelRow({ requests: 1, input_tokens: 1_000, cached_tokens: 900 }),
          modelRow({ model: "unpriced-model-xyz", provider: "custom", source: "proxy", requests: 1, input_tokens: 1_000, cached_tokens: 900 }),
        ],
      }),
    });
    const cost = host.querySelector(".cost-foot-val")?.textContent ?? "";
    assert.ok(cost.startsWith("\u2265 "), `expected a lower bound, got ${cost}`);
    assert.ok(host.textContent.includes("1 unpriced model"));

    // The bottom card's header total uses the compact bound: the count would not fit
    // beside the legend at 420 px, so it lives in the element's title/aria-label.
    const headerTotal = host.querySelectorAll(".card")[1].querySelector(".sec-total");
    const headerText = headerTotal?.textContent ?? "";
    assert.ok(headerText.startsWith("\u2265 "), `expected a compact bound, got ${headerText}`);
    assert.equal(headerText.includes("unpriced"), false);
    assert.equal(headerTotal?.getAttribute("title"), "1 unpriced model");
    assert.ok((headerTotal?.getAttribute("aria-label") ?? "").includes("1 unpriced model"));
  });

  it("keeps the parsed log payload, degrades a malformed block to unavailable, and repaints when it changes", () => {
    const base = loadActiveSnapshot();
    const raw = JSON.parse(JSON.stringify({ ...base, session_usage: session() }));
    const parsed = parseSettingsSnapshot(raw);
    assert.ok(parsed);
    assert.equal(parsed.session_usage?.totals.requests, 1_444);
    assert.equal(parsed.session_usage?.scope?.conversation_id, "conv-a");
    assert.equal(parsed.session_usage?.last_persisted_at_utc, "2026-12-03T05:42:58Z");

    // A malformed block must not zero the panel and must not void the snapshot.
    const broken = parseSettingsSnapshot(
      JSON.parse(
        JSON.stringify({ ...base, session_usage: { scope: null, totals: { requests: "lots" } } }),
      ),
    );
    assert.ok(broken);
    assert.equal(broken.session_usage, null);

    const sigA = computeMonitorSignature(
      makeState({ snapshot: { ...base, stats: null, session_usage: session() } }),
    );
    const sigB = computeMonitorSignature(
      makeState({
        snapshot: {
          ...base,
          stats: null,
          session_usage: session({
            totals: {
              requests: 1_445,
              input: 216_300_001,
              cached: 208_570_000,
              output: 700_000,
              reasoning: 0,
              cache_hit_ratio: 0.964,
            },
          }),
        },
      }),
    );
    assert.notEqual(sigA, sigB, "a new row in the log must trigger a repaint");
  });

  it("splits the two scopes: top foot is the main thread, bottom header is the whole tree", () => {
    const base = loadActiveSnapshot();
    const sub = (over: Record<string, unknown>) => ({
      requests: 0,
      input_tokens: 0,
      cached_tokens: 0,
      output_tokens: 0,
      reasoning_tokens: 0,
      ...over,
    });
    // 300 main-only + 20 main of a mixed row + 1,024 sub-agent-only = 320 main / 1,444 tree.
    const rows = [
      modelRow({ model: "gemini-4-carbon", requests: 300, input_tokens: 6_000_000, cached_tokens: 5_700_000, output_tokens: 30_000 }),
      modelRow({
        model: "gemini-4-neon",
        requests: 120,
        input_tokens: 2_400_000,
        cached_tokens: 2_280_000,
        output_tokens: 12_000,
        subagent: sub({ requests: 100, input_tokens: 2_000_000, cached_tokens: 1_900_000, output_tokens: 10_000 }),
      }),
      modelRow({
        model: "kimi-k3.1-pro",
        provider: "antigravity",
        source: "builtin",
        requests: 1_024,
        input_tokens: 26_500_000,
        cached_tokens: 25_135_000,
        output_tokens: 128_261,
        subagent: sub({ requests: 1_024, input_tokens: 26_500_000, cached_tokens: 25_135_000, output_tokens: 128_261 }),
      }),
    ];
    const mainRequests = 300 + 20 + 0;
    const treeRequests = 300 + 120 + 1_024;

    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: statsWithFold(372, 8_900_000),
      session_usage: session({
        totals: {
          requests: treeRequests,
          input: 34_900_000,
          cached: 33_400_000,
          output: 170_261,
          reasoning: 0,
          cache_hit_ratio: 0.957,
        },
        by_model: rows,
      }),
    });

    const topCard = host.querySelectorAll(".card")[0];
    const bottomCard = host.querySelectorAll(".card")[1];

    // main == Σ(total − subagent), rendered on the top card.
    assert.equal(topCard.querySelectorAll(".tile")[1].querySelector(".tile-v")?.textContent, "6.4M");
    assert.equal(
      topCard.querySelectorAll(".tile")[1].querySelector(".tile-s")?.textContent,
      `${mainRequests} calls`,
    );
    assert.equal(
      topCard.querySelector(".cost-foot-hdr span")?.textContent,
      "Est. cost",
    );

    // tree == Σ(total), rendered in the bottom card's header and nowhere on the top card.
    assert.equal(bottomCard.querySelector("h2.sec-t")?.textContent, "Overall usage");
    assert.ok(
      (bottomCard.querySelector(".sec-total")?.textContent ?? "").startsWith("\u2248 $"),
      "the header carries the tree total",
    );
    assert.equal(
      bottomCard.querySelector(".bk-overall-foot"),
      null,
      "the foot is gone; the header is the only aggregate",
    );
    assert.equal(bottomCard.querySelectorAll(".bk-meta").length, rows.length);

    const mainUsd = Number.parseFloat(
      (topCard.querySelector(".cost-foot-val")?.textContent ?? "").replace(/[^0-9.]/g, ""),
    );
    const overallUsd = Number.parseFloat(
      (bottomCard.querySelector(".sec-total")?.textContent ?? "").replace(/[^0-9.]/g, ""),
    );
    assert.ok(
      Number.isFinite(mainUsd) && Number.isFinite(overallUsd) && overallUsd > mainUsd,
      `tree must cost more than main: main ${mainUsd}, overall ${overallUsd}`,
    );
    // The top card must never show the tree's call count.
    assert.equal(topCard.textContent.includes(`${treeRequests} calls`), false);
  });

  it("shows the latest call's cache rate under the session average, and omits it without a live call", () => {
    const base = loadActiveSnapshot();
    const withLatest = {
      ...statsWithFold(1_444, 216_300_000),
      recent_calls: [
        {
          timestamp_ms: 1_747_300_200_000,
          provider: "ollama",
          source: "proxy",
          model: "deepseek-v4.1-flash:1017",
          input_tokens: 100_000,
          cached_tokens: 98_000,
          output_tokens: 1_000,
          reasoning_tokens: 0,
          latency_ms: 900,
          cold_start: false,
          cache_break: false,
        },
      ],
    };
    resetMonitorTotalsGuard();
    const host = render({ ...base, stats: withLatest, session_usage: session() });
    const cacheTile = host.querySelectorAll(".tile")[0];
    assert.equal(cacheTile.querySelector(".tile-k")?.textContent, "Session cache");
    assert.equal(cacheTile.querySelector(".tile-v")?.textContent, "96%", "average stays the value");
    assert.equal(cacheTile.querySelector(".tile-s")?.textContent, "latest 98%");

    // No live call: the line is omitted rather than rendered as "latest —".
    const without = render({ ...base, stats: statsWithFold(1_444, 216_300_000), session_usage: session() });
    assert.equal(without.querySelectorAll(".tile")[0].querySelector(".tile-s"), null);
  });

  it("decides the empty state by cause: no telemetry, no scope, or an unreadable log", () => {
    const base = loadActiveSnapshot();
    const disconnected = {
      ...base,
      ls_telemetry_active: false,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, hybrid_active: false }
        : null,
      stats: null,
      session_usage: null,
    };
    const onboarding = render(disconnected);
    assert.ok(onboarding.textContent.includes("Waiting for Antigravity to connect"));
    assert.equal(onboarding.textContent.includes("Usage log unavailable"), false);

    // Connected, but the request carried no conversation id: nothing to report yet.
    const unscoped = env.document.createElement("div");
    unscoped.append(
      buildMonitorView(
        makeState({ snapshot: { ...base, stats: null, session_usage: null } }),
        undefined,
        false,
      ) as unknown as FakeElement,
    );
    assert.ok(unscoped.textContent.includes("No calls yet"));
    assert.equal(unscoped.textContent.includes("Usage log unavailable"), false);

    // Connected and scoped, but the log could not be read: the only amber case.
    const unreadable = render({ ...base, stats: null, session_usage: null });
    assert.ok(unreadable.textContent.includes("Usage log unavailable \u00b7 partial"));
  });

  it("keeps the repaint signature stable across timestamps and sensitive to totals", () => {
    const base = loadActiveSnapshot();
    const first = makeState({
      snapshot: { ...base, stats: null, session_usage: session() },
    });
    const later = makeState({
      snapshot: {
        ...base,
        stats: null,
        session_usage: session({
          generated_at_utc: "2026-12-03T23:59:59Z",
          last_persisted_at_utc: "2026-12-03T23:59:58Z",
        }),
      },
    });
    assert.equal(
      computeMonitorSignature(first),
      computeMonitorSignature(later),
      "a new timestamp must not repaint (it would drop focus and observers every poll)",
    );

    const changed = makeState({
      snapshot: {
        ...base,
        stats: null,
        session_usage: session({
          totals: {
            requests: 1_445,
            input: 216_300_001,
            cached: 208_570_000,
            output: 700_000,
            reasoning: 0,
            cache_hit_ratio: 0.964,
          },
        }),
      },
    });
    assert.notEqual(computeMonitorSignature(first), computeMonitorSignature(changed));
  });

  it("catches a falling tree total and renders an empty main scope as a dash", () => {
    const base = loadActiveSnapshot();
    const rows = (treeRequests: number) => [
      modelRow({
        model: "gemini-4-carbon",
        requests: treeRequests,
        input_tokens: treeRequests * 1_000,
        cached_tokens: treeRequests * 900,
        subagent: {
          requests: treeRequests,
          input_tokens: treeRequests * 1_000,
          cached_tokens: treeRequests * 900,
          output_tokens: 10,
          reasoning_tokens: 0,
        },
      }),
    ];
    const snapFor = (treeRequests: number) =>
      makeState({
        snapshot: {
          ...base,
          stats: null,
          session_usage: session({
            totals: {
              requests: treeRequests,
              input: treeRequests * 1_000,
              cached: treeRequests * 900,
              output: 10,
              reasoning: 0,
              cache_hit_ratio: 0.9,
            },
            by_model: rows(treeRequests),
          }),
        },
      });

    const originalWarn = console.warn;
    const warnings: string[] = [];
    console.warn = (...args: unknown[]) => {
      warnings.push(args.map(String).join(" "));
    };
    try {
      resetMonitorTotalsGuard();
      const snap500 = snapFor(500).snapshot;
      const snap400 = snapFor(400).snapshot;
      assert.ok(snap500);
      assert.ok(snap400);
      render(snap500);
      const dropped = render(snap400);
      // Every row is pure sub-agent spend, so the main scope has no tokens to percentage.
      assert.equal(dropped.querySelectorAll(".tile")[0].querySelector(".tile-v")?.textContent, "\u2014");
      assert.equal(dropped.querySelector(".cost-foot")?.getAttribute("data-decreasing"), "true");
      assert.ok(
        warnings.some((line) => line.includes("fell") && line.includes("500") && line.includes("400")),
        `a sub-agent drop must be caught: ${warnings.join(" | ")}`,
      );
    } finally {
      console.warn = originalWarn;
      resetMonitorTotalsGuard();
    }
  });

  it("orders Overall usage header [h2.sec-t, span.sec-total.num] without legend when hasAnySubagents is false", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: statsWithFold(2, 2_000),
      session_usage: session({
        totals: { requests: 2, input: 2_000, cached: 1_800, output: 20, reasoning: 0, cache_hit_ratio: 0.9 },
        by_model: [
          modelRow({ requests: 1, input_tokens: 1_000, cached_tokens: 900 }),
          modelRow({
            model: "unpriced-model-xyz",
            provider: "custom",
            source: "proxy",
            requests: 1,
            input_tokens: 1_000,
            cached_tokens: 900,
          }),
        ],
      }),
    });

    const bottomCard = host.querySelectorAll(".card")[1];
    const hdr = bottomCard.querySelector(".sec-h");
    assert.ok(hdr, "expected .sec-h header in Overall usage card");
    assert.equal(bottomCard.querySelector(".bk-legend"), null, "expected no .bk-legend when hasAnySubagents is false");
    assert.deepEqual(
      hdr.children.map((c) => c.tagName),
      ["H2", "SPAN"],
    );
    const [titleEl, totalEl] = hdr.children;
    assert.ok(titleEl.classList.contains("sec-t"));
    assert.equal(titleEl.textContent, "Overall usage");
    assert.ok(totalEl.classList.contains("sec-total"));
    assert.ok(totalEl.classList.contains("num"));
    assert.equal(totalEl.getAttribute("title"), "1 unpriced model");
    assert.equal(totalEl.getAttribute("aria-label"), "1 unpriced model; this total is a lower bound");
  });

  it("orders Overall usage header [h2.sec-t, span.bk-legend, span.sec-total.num] without .sec-right on legend when hasAnySubagents is true", () => {
    const base = loadActiveSnapshot();
    const subOnlyHost = render({
      ...base,
      stats: statsWithFold(5, 5_000),
      session_usage: session({
        totals: { requests: 5, input: 5_000, cached: 4_500, output: 50, reasoning: 0, cache_hit_ratio: 0.9 },
        by_model: [
          modelRow({
            requests: 5,
            input_tokens: 5_000,
            cached_tokens: 4_500,
            output_tokens: 50,
            subagent: {
              requests: 5,
              input_tokens: 5_000,
              cached_tokens: 4_500,
              output_tokens: 50,
              reasoning_tokens: 0,
            },
          }),
        ],
      }),
    });

    const mixedUnpricedHost = render({
      ...base,
      stats: statsWithFold(4, 4_000),
      session_usage: session({
        totals: { requests: 4, input: 4_000, cached: 3_600, output: 40, reasoning: 0, cache_hit_ratio: 0.9 },
        by_model: [
          modelRow({
            requests: 3,
            input_tokens: 3_000,
            cached_tokens: 2_700,
            output_tokens: 30,
            subagent: {
              requests: 2,
              input_tokens: 2_000,
              cached_tokens: 1_800,
              output_tokens: 20,
              reasoning_tokens: 0,
            },
          }),
          modelRow({
            model: "unpriced-model-xyz",
            provider: "custom",
            source: "proxy",
            requests: 1,
            input_tokens: 1_000,
            cached_tokens: 900,
          }),
        ],
      }),
    });

    for (const [label, host, expectUnpriced] of [
      ["sub-only", subOnlyHost, false],
      ["mixed main+sub with unpriced", mixedUnpricedHost, true],
    ] as const) {
      const bottomCard = host.querySelectorAll(".card")[1];
      const hdr = bottomCard.querySelector(".sec-h");
      assert.ok(hdr, `${label}: expected .sec-h header`);
      assert.deepEqual(
        hdr.children.map((c) => c.tagName),
        ["H2", "SPAN", "SPAN"],
        `${label}: expected [h2.sec-t, span.bk-legend, span.sec-total.num]`,
      );
      const [titleEl, legendEl, totalEl] = hdr.children;
      assert.ok(titleEl.classList.contains("sec-t"), `${label}: first child must be .sec-t`);
      assert.ok(legendEl.classList.contains("bk-legend"), `${label}: second child must be .bk-legend`);
      assert.equal(
        legendEl.classList.contains("sec-right"),
        false,
        `${label}: .bk-legend must not have .sec-right`,
      );
      assert.ok(totalEl.classList.contains("sec-total"), `${label}: final child must be .sec-total`);
      assert.ok(totalEl.classList.contains("num"), `${label}: .sec-total must keep .num`);
      assert.equal(
        hdr.children[hdr.children.length - 1],
        totalEl,
        `${label}: .sec-total must be the final child after .bk-legend`,
      );
      if (expectUnpriced) {
        assert.equal(totalEl.getAttribute("title"), "1 unpriced model");
        assert.equal(totalEl.getAttribute("aria-label"), "1 unpriced model; this total is a lower bound");
      }
    }
  });

  function assertCostFootLegend(
    host: FakeElement,
    expectedLabels: readonly [string, string, string],
    context: string,
  ): FakeElement {
    const costFoot = host.querySelector(".cost-foot");
    assert.ok(costFoot, `${context}: expected .cost-foot`);
    const costBar = costFoot.querySelector(".prop-bar");
    assert.ok(costBar, `${context}: expected .prop-bar inside .cost-foot`);
    const legend = costFoot.querySelector(".cost-foot-legend");
    assert.ok(legend, `${context}: expected .cost-foot-legend inside .cost-foot`);
    assert.equal(legend.tagName, "DIV", `${context}: .cost-foot-legend must be a <div>`);
    assert.ok(legend.classList.contains("legend-row"), `${context}: .cost-foot-legend must include .legend-row`);
    assert.ok(legend.classList.contains("num"), `${context}: .cost-foot-legend must include .num`);

    const barIdx = costFoot.children.indexOf(costBar);
    assert.equal(
      costFoot.children[barIdx + 1],
      legend,
      `${context}: .cost-foot-legend must appear directly after .prop-bar`,
    );

    const items = legend.querySelectorAll(".legend-item");
    assert.equal(items.length, 3, `${context}: expected exactly 3 .legend-item children`);
    const expectedDotClasses = ["ldot seg-cache", "ldot seg-new", "ldot seg-out"] as const;
    for (let i = 0; i < 3; i++) {
      const item = items[i];
      assert.equal(item.tagName, "SPAN", `${context}: item ${i} must be a <span>`);
      assert.equal(item.children.length, 2, `${context}: item ${i} must have [dot, text] spans`);
      const [dot, textSpan] = item.children;
      assert.equal(dot.className, expectedDotClasses[i], `${context}: item ${i} dot class mismatch`);
      assert.equal(
        dot.getAttribute("aria-hidden"),
        "true",
        `${context}: item ${i} .ldot must have aria-hidden="true"`,
      );
      assert.equal(textSpan.textContent, expectedLabels[i], `${context}: item ${i} label mismatch`);
    }
    return costFoot;
  }

  it("renders Est. cost header with info tooltip and 3-segment USD breakdown legend below the cost bar", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    // gemini-4-neon ($3.00 / $0.15 / $15.00 per 1M):
    // 280K cached = $0.042 -> $0.04; 120K new = $0.36; 14K out+reasoning = $0.21; total = $0.612 -> ≈ $0.61
    const container = env.document.createElement("div");
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const host = env.document.createElement("div");
    container.append(host);
    host.append(
      buildMonitorView(
        makeState({
          snapshot: {
            ...base,
            stats: null,
            session_usage: session({
              totals: {
                requests: 7,
                input: 400_000,
                cached: 280_000,
                output: 12_000,
                reasoning: 2_000,
                cache_hit_ratio: 0.7,
              },
              by_model: [
                modelRow({
                  provider: "antigravity",
                  source: "builtin",
                  model: "gemini-4-neon",
                  requests: 7,
                  input_tokens: 400_000,
                  cached_tokens: 280_000,
                  output_tokens: 12_000,
                  reasoning_tokens: 2_000,
                }),
              ],
            }),
          },
        }),
        tooltip,
      ) as unknown as FakeElement,
    );

    assert.equal(host.querySelector(".cost-foot-hdr")?.children[0]?.textContent, "Est. cost");
    const infoBtn = host.querySelector(".cost-foot-label .cost-info-btn");
    assert.ok(infoBtn, "expected .cost-info-btn beside Est. cost");
    assert.equal(infoBtn.getAttribute("type"), "button");
    assert.equal(infoBtn.getAttribute("aria-label"), "How estimated session cost is calculated");
    const tipEl = container.querySelector("#model-tooltip")!;
    infoBtn.dispatchEvent(new FakeEvent("focus"));
    assert.ok(tipEl.classList.contains("visible"));
    assert.equal(tipEl.querySelector(".tip-title")?.textContent, "Estimated cost");
    assert.ok((tipEl.querySelector(".tip-desc")?.textContent ?? "").includes("public API list rates"));
    infoBtn.dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);
    tooltip.destroy();

    assert.equal(host.querySelector(".cost-foot-val")?.textContent, "\u2248 $0.61");
    assertCostFootLegend(host, ["$0.04 cache", "$0.36 new", "$0.21 output"], "normal priced");
  });

  it("formats sub-cent positive components as <$0.01 and preserves $0.00 cache on cold starts in the cost breakdown", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    // Sub-cent positive components on gemini-4-neon:
    // 1K cached ($0.00015), 1K new ($0.003), 100 output ($0.0015) -> total $0.00465 -> ≈ <$0.01
    const subCentHost = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 1,
          input: 2_000,
          cached: 1_000,
          output: 100,
          reasoning: 0,
          cache_hit_ratio: 0.5,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: 2_000,
            cached_tokens: 1_000,
            output_tokens: 100,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });
    assert.equal(subCentHost.querySelector(".cost-foot-val")?.textContent, "\u2248 <$0.01");
    const subCentFoot = assertCostFootLegend(
      subCentHost,
      ["<$0.01 cache", "<$0.01 new", "<$0.01 output"],
      "sub-cent priced",
    );
    assert.equal(subCentFoot.textContent.includes("$0.00"), false);

    // Cold-start (cached_tokens = 0): retains all 3 items with "$0.00 cache"
    resetMonitorTotalsGuard();
    const coldHost = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 1,
          input: 100_000,
          cached: 0,
          output: 10_000,
          reasoning: 0,
          cache_hit_ratio: 0,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: 100_000,
            cached_tokens: 0,
            output_tokens: 10_000,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });
    assert.equal(coldHost.querySelector(".cost-foot-val")?.textContent, "\u2248 $0.45");
    assertCostFootLegend(coldHost, ["$0.00 cache", "$0.30 new", "$0.15 output"], "cold start");
  });

  it("renders $0.00 cost breakdown terms when priced models have $0.00 total (0 tokens)", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const zeroOnlyHost = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 1,
          input: 0,
          cached: 0,
          output: 0,
          reasoning: 0,
          cache_hit_ratio: 0,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });
    assert.equal(zeroOnlyHost.querySelector(".cost-foot-hdr")?.children[0]?.textContent, "Est. cost");
    assert.equal(zeroOnlyHost.querySelector(".cost-foot-val")?.textContent, "\u2248 $0.00");
    assertCostFootLegend(zeroOnlyHost, ["$0.00 cache", "$0.00 new", "$0.00 output"], "priced zero tokens");

    // Priced 0-token row paired with an unpriced row that has tokens -> ≥ $0.00 + $0.00 breakdown
    resetMonitorTotalsGuard();
    const zeroPlusUnpricedHost = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 2,
          input: 50_000,
          cached: 20_000,
          output: 1_000,
          reasoning: 0,
          cache_hit_ratio: 0.4,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 1,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
          }),
          modelRow({
            provider: "custom",
            source: "proxy",
            model: "unpriced-model-xyz",
            requests: 1,
            input_tokens: 50_000,
            cached_tokens: 20_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });
    assert.equal(zeroPlusUnpricedHost.querySelector(".cost-foot-val")?.textContent, "\u2265 $0.00");
    assert.equal(zeroPlusUnpricedHost.querySelector(".cost-foot-unpriced")?.textContent, "1 unpriced model");
    assertCostFootLegend(
      zeroPlusUnpricedHost,
      ["$0.00 cache", "$0.00 new", "$0.00 output"],
      "priced zero + unpriced",
    );
  });

  it("renders priced USD breakdown legend matching costBar for partially priced sessions", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 8,
          input: 500_000,
          cached: 330_000,
          output: 14_000,
          reasoning: 2_000,
          cache_hit_ratio: 0.66,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 7,
            input_tokens: 400_000,
            cached_tokens: 280_000,
            output_tokens: 12_000,
            reasoning_tokens: 2_000,
          }),
          modelRow({
            provider: "custom",
            source: "proxy",
            model: "unpriced-model-xyz",
            requests: 1,
            input_tokens: 100_000,
            cached_tokens: 50_000,
            output_tokens: 2_000,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });

    assert.equal(host.querySelector(".cost-foot-hdr")?.children[0]?.textContent, "Est. cost");
    assert.equal(host.querySelector(".cost-foot-val")?.textContent, "\u2265 $0.61");
    assert.equal(host.querySelector(".cost-foot-unpriced")?.textContent, "1 unpriced model");
    assertCostFootLegend(host, ["$0.04 cache", "$0.36 new", "$0.21 output"], "partially priced");
  });

  it("falls back to compact token labels in the cost breakdown for unpriced-only sessions without faking $0.00", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 3,
          input: 100_000,
          cached: 54_000,
          output: 1_000,
          reasoning: 0,
          cache_hit_ratio: 0.54,
        },
        by_model: [
          modelRow({
            provider: "custom",
            source: "proxy",
            model: "unpriced-model-xyz",
            requests: 3,
            input_tokens: 100_000,
            cached_tokens: 54_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
          }),
        ],
      }),
    });

    assert.equal(host.querySelector(".cost-foot-hdr")?.children[0]?.textContent, "Est. cost");
    assert.equal(host.querySelector(".cost-foot-val")?.textContent, "\u2014");
    assert.equal(host.querySelector(".cost-foot-unpriced")?.textContent, "1 unpriced model");
    const costFoot = assertCostFootLegend(host, ["54K cache", "46K new", "1K output"], "unpriced only");
    assert.equal(costFoot.textContent.includes("$0.00"), false);
  });

  it("omits .cost-foot-legend when main scope has zero calls (pure sub-agent session)", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        totals: {
          requests: 5,
          input: 100_000,
          cached: 80_000,
          output: 1_000,
          reasoning: 0,
          cache_hit_ratio: 0.8,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 5,
            input_tokens: 100_000,
            cached_tokens: 80_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            subagent: {
              requests: 5,
              input_tokens: 100_000,
              cached_tokens: 80_000,
              output_tokens: 1_000,
              reasoning_tokens: 0,
            },
          }),
        ],
      }),
    });

    const costFoot = host.querySelector(".cost-foot");
    assert.ok(costFoot);
    assert.equal(costFoot.querySelector(".cost-foot-val")?.textContent, "\u2014");
    assert.equal(costFoot.querySelector(".cost-foot-legend"), null);
  });

  it("preserves sub-agent cost footer label while rendering .cost-foot-legend when main-thread spend exists", () => {
    const base = loadActiveSnapshot();
    resetMonitorTotalsGuard();
    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        scope: { ...session().scope, is_subagent: true },
        totals: {
          requests: 7,
          input: 400_000,
          cached: 280_000,
          output: 12_000,
          reasoning: 2_000,
          cache_hit_ratio: 0.7,
        },
        by_model: [
          modelRow({
            provider: "antigravity",
            source: "builtin",
            model: "gemini-4-neon",
            requests: 7,
            input_tokens: 400_000,
            cached_tokens: 280_000,
            output_tokens: 12_000,
            reasoning_tokens: 2_000,
          }),
        ],
      }),
    });

    assert.equal(
      host.querySelector(".cost-foot-hdr")?.children[0]?.textContent,
      "Sub-agent of 01234567 \u00b7 est. cost",
    );
    assert.equal(host.querySelector(".cost-foot-val")?.textContent, "\u2248 $0.61");
    assertCostFootLegend(host, ["$0.04 cache", "$0.36 new", "$0.21 output"], "sub-agent focus with main spend");
  });

  it("caps tracked conversation request maps at 64 entries without breaking recent drop detection", () => {
    const base = loadActiveSnapshot();
    const renderConv = (conversationId: string, requests: number) =>
      render({
        ...base,
        stats: null,
        session_usage: session({
          scope: {
            conversation_id: conversationId,
            root_conversation_id: conversationId,
            is_subagent: false,
            conversation_count: 1,
          },
          totals: {
            requests,
            input: requests * 1_000,
            cached: requests * 500,
            output: requests * 100,
            reasoning: 0,
            cache_hit_ratio: 0.5,
          },
          by_model: [
            modelRow({
              model: "gemini-4-carbon",
              requests,
              input_tokens: requests * 1_000,
              cached_tokens: requests * 500,
              output_tokens: requests * 100,
              reasoning_tokens: 0,
              subagent: {
                requests,
                input_tokens: requests * 1_000,
                cached_tokens: requests * 500,
                output_tokens: requests * 100,
                reasoning_tokens: 0,
              },
            }),
          ],
        }),
      });

    const originalWarn = console.warn;
    const warnings: string[] = [];
    console.warn = (...args: unknown[]) => {
      warnings.push(args.map(String).join(" "));
    };
    try {
      resetMonitorTotalsGuard();
      for (let i = 0; i <= 70; i += 1) {
        renderConv(`conv-${i}`, 10);
      }
      assert.equal(warnings.length, 0);

      // Recent conversation (conv-70) is still tracked and detects a drop.
      const recentDropped = renderConv("conv-70", 5);
      assert.equal(recentDropped.querySelector(".cost-foot")?.getAttribute("data-decreasing"), "true");
      assert.equal(warnings.length, 1);

      // Oldest conversation (conv-0) was evicted after > 64 entries and does not grow/flag stale baseline.
      warnings.length = 0;
      const evictedDropped = renderConv("conv-0", 5);
      assert.equal(evictedDropped.querySelector(".cost-foot")?.getAttribute("data-decreasing"), null);
      assert.equal(warnings.length, 0);
    } finally {
      console.warn = originalWarn;
      resetMonitorTotalsGuard();
    }
  });

  it("renders Overall usage rows without picker provider suffixes even when model_display_name includes (OpenRouter)", () => {
    const base = loadActiveSnapshot();
    const host = render({
      ...base,
      stats: {
        ...statsWithFold(3, 12_000),
        by_model: [
          modelRow({
            provider: "openrouter",
            source: "proxy",
            model: "deepseek/deepseek-v4.1-flash",
            model_display_name: "deepseek/deepseek-v4.1-flash (OpenRouter)",
          }),
        ],
      },
      session_usage: session({
        by_model: [
          modelRow({
            provider: "openrouter",
            source: "proxy",
            model: "deepseek/deepseek-v4.1-flash",
            model_display_name: "deepseek/deepseek-v4.1-flash (OpenRouter)",
          }),
        ],
      }),
    });
    const nameTexts = host.querySelectorAll(".bk-name-text").map((n) => n.textContent);
    assert.ok(nameTexts.includes("DeepSeek V4.1 Flash"));
    assert.equal(host.textContent.includes("(OpenRouter)"), false);
  });

  it("merges rolling DeepSeek V4.1 Flash snapshot rows per provider in Monitor Overall usage and Usage breakdown", () => {
    const base = loadActiveSnapshot();
    const orOld = modelRow({
      provider: "openrouter",
      source: "proxy",
      model: "deepseek/deepseek-v4.1-flash",
      model_display_name: "deepseek/deepseek-v4.1-flash (OpenRouter)",
      requests: 2,
      input_tokens: 67_000,
      cached_tokens: 33_000,
      output_tokens: 409,
      reasoning_tokens: 0,
      total_latency_ms: 800,
      subagent: {
        requests: 1,
        input_tokens: 10_000,
        cached_tokens: 5_000,
        output_tokens: 100,
        reasoning_tokens: 0,
      },
    });
    const orNew = modelRow({
      provider: "openrouter",
      source: "proxy",
      model: "deepseek/deepseek-v4.1-flash-1214",
      model_display_name: "DeepSeek V4.1 Flash",
      requests: 6,
      input_tokens: 265_000,
      cached_tokens: 212_000,
      output_tokens: 4_600,
      reasoning_tokens: 0,
      total_latency_ms: 1_800,
      subagent: {
        requests: 2,
        input_tokens: 40_000,
        cached_tokens: 30_000,
        output_tokens: 500,
        reasoning_tokens: 0,
      },
    });
    const ollamaOld = modelRow({
      provider: "ollama",
      source: "proxy",
      model: "deepseek-v4.1-flash:1017",
      requests: 1,
      input_tokens: 10_000,
      cached_tokens: 0,
      output_tokens: 100,
    });
    const ollamaNew = modelRow({
      provider: "ollama",
      source: "proxy",
      model: "deepseek-v4.1-flash:1214",
      requests: 3,
      input_tokens: 20_000,
      cached_tokens: 0,
      output_tokens: 200,
    });
    const ocgoRow = modelRow({
      provider: "opencode-go",
      source: "proxy",
      model: "deepseek-v4.1-flash",
      requests: 4,
      input_tokens: 15_000,
      cached_tokens: 0,
      output_tokens: 150,
    });

    const host = render({
      ...base,
      stats: null,
      session_usage: session({
        by_model: [orOld, orNew, ollamaOld, ollamaNew, ocgoRow],
      }),
    });

    const nameTexts = host.querySelectorAll(".bk-name-text").map((n) => n.textContent);
    assert.deepEqual(nameTexts, [
      "DeepSeek V4.1 Flash",
      "DeepSeek V4.1 Flash",
      "DeepSeek V4.1 Flash",
    ]);
    const metaTexts = host.querySelectorAll(".bk-meta").map((n) => n.textContent ?? "");
    assert.ok(metaTexts.some((t) => t.startsWith("8 calls (5 main \u00b7 3 sub-agents)")));
    assert.ok(metaTexts.some((t) => t.startsWith("4 calls \u00b7 30K in (0% cache) \u00b7 300 out")));

    // Per-snapshot USD cost is computed before merging
    const mergedSession = mergeSessionModelRows([orOld, orNew], (r) =>
      r.model.endsWith("-1214") ? 0.006 : 0.002,
    );
    assert.equal(mergedSession.length, 1);
    assert.equal(mergedSession[0].row.model, "deepseek-v4.1-flash");
    assert.equal(mergedSession[0].row.requests, 8);
    assert.equal(mergedSession[0].row.subagent?.requests, 3);
    assert.ok(Math.abs((mergedSession[0].costUsd ?? 0) - 0.008) < 1e-9);

    const mergedUsage = mergeUsageModelRows(
      [
        {
          key: "deepseek/deepseek-v4.1-flash",
          provider: "openrouter",
          source: "proxy",
          model_display_name: "deepseek/deepseek-v4.1-flash (OpenRouter)",
          model_count: null,
          requests: 2,
          input_tokens: 67_000,
          cached_tokens: 33_000,
          output_tokens: 409,
          reasoning_tokens: 0,
          avg_latency_ms: 400,
        },
        {
          key: "deepseek/deepseek-v4.1-flash-1214",
          provider: "openrouter",
          source: "proxy",
          model_display_name: "DeepSeek V4.1 Flash",
          model_count: null,
          requests: 6,
          input_tokens: 265_000,
          cached_tokens: 212_000,
          output_tokens: 4_600,
          reasoning_tokens: 0,
          avg_latency_ms: 800,
        },
      ],
      (r) => (r.key.endsWith("-1214") ? 0.006 : 0.002),
    );
    assert.equal(mergedUsage.length, 1);
    assert.equal(mergedUsage[0].row.key, "deepseek-v4.1-flash");
    assert.equal(mergedUsage[0].row.requests, 8);
    assert.equal(mergedUsage[0].row.avg_latency_ms, 700);
    assert.ok(Math.abs((mergedUsage[0].costUsd ?? 0) - 0.008) < 1e-9);
  });
});

