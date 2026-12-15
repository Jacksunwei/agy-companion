import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createTooltipController } from "../src/dom.ts";
import type { AppState, UsageBucket, UsageRange, UsageSummary } from "../src/types.ts";
import { buildUsageView, createUsageController, pickBarValueIndices } from "../src/usage.ts";
import { makeState } from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("Usage & Costs stacked bar hover tooltip (Option T1), keyboard nav, clamping & controller", () => {
  const makeActions = () => ({
    onSelectRange: () => {},
    onSelectUnit: () => {},
    onSelectGroup: () => {},
  });

  function makeBucket(
    label: string,
    requests: number,
    inputTokens: number,
    cachedTokens: number,
    outputTokens: number,
    reasoningTokens = 0,
  ): UsageBucket {
    return {
      label,
      requests,
      input_tokens: inputTokens,
      cached_tokens: cachedTokens,
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
    };
  }

  function makeSummaryFromBuckets(
    range: UsageRange,
    buckets: UsageBucket[],
    modelKey = "gemini-4-carbon",
  ): UsageSummary {
    const totals = buckets.reduce(
      (acc, b) => ({
        label: "",
        requests: acc.requests + b.requests,
        input_tokens: acc.input_tokens + b.input_tokens,
        cached_tokens: acc.cached_tokens + b.cached_tokens,
        output_tokens: acc.output_tokens + b.output_tokens,
        reasoning_tokens: acc.reasoning_tokens + b.reasoning_tokens,
      }),
      makeBucket("", 0, 0, 0, 0, 0),
    );
    const hasActivity = totals.requests > 0;
    return {
      range,
      since_utc: "2026-05-09T00:00:00Z",
      totals,
      buckets,
      by_model: hasActivity
        ? [
            {
              key: modelKey,
              provider: "gemini",
              source: "proxy",
              model_count: null,
              requests: totals.requests,
              input_tokens: totals.input_tokens,
              cached_tokens: totals.cached_tokens,
              output_tokens: totals.output_tokens,
              reasoning_tokens: totals.reasoning_tokens,
              avg_latency_ms: 420,
            },
          ]
        : [],
      by_provider: hasActivity
        ? [
            {
              key: "gemini",
              provider: "gemini",
              source: null,
              model_count: 1,
              requests: totals.requests,
              input_tokens: totals.input_tokens,
              cached_tokens: totals.cached_tokens,
              output_tokens: totals.output_tokens,
              reasoning_tokens: totals.reasoning_tokens,
              avg_latency_ms: 420,
            },
          ]
        : [],
      by_project: [],
      by_project_models: [],
    };
  }

  function makeStandardSummary(modelKey = "gemini-4-carbon"): UsageSummary {
    // gemini-4-carbon list rates: $4.00/M in, $0.20/M cached, $20.00/M out -> $3.80/M cache savings.
    return makeSummaryFromBuckets(
      "7d",
      [
        // 0: empty bucket
        makeBucket("2026-05-09", 0, 0, 0, 0),
        // 1: zero-input active bucket (1 call, omits % cache and saved; outputUsd = $0.01)
        makeBucket("2026-05-10", 1, 0, 0, 500),
        // 2: sub-cent savings active bucket (1 call, 50% cache, cacheSavingsUsd = $0.0038 < $0.01)
        makeBucket("2026-05-11", 1, 2_000, 1_000, 100),
        // 3: Peak bucket (842 calls, 89% cache, cached=$28.00, new=$72.00, out=$28.00, total=$128.00, saved=$532)
        makeBucket("2026-05-12", 842, 158_000_000, 140_000_000, 1_400_000),
        // 4: multi-thousand calls bucket (1,234 calls, 50% cache, saved=$1.90)
        makeBucket("2026-05-13", 1_234, 1_000_000, 500_000, 100_000),
      ],
      modelKey,
    );
  }

  function mountUsage(
    state: AppState,
    containerRect = { left: 0, top: 0, right: 360, bottom: 640, width: 360, height: 640 },
  ) {
    const container = env.document.createElement("div");
    container.rect = { ...containerRect };
    const panel = env.document.createElement("div");
    container.append(panel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    panel.append(buildUsageView(state, makeActions(), tooltip) as unknown as FakeElement);
    const tipEl = env.document.getElementById("model-tooltip")!;
    tipEl.rect = { left: 0, top: 0, right: 240, bottom: 110, width: 240, height: 110 };
    return { container, panel, tooltip, tipEl };
  }

  it("renders interactive button.dbar-col inside role=group .daily-bars, sets .is-dense for > 14 buckets, and supports roving tabindex + keyboard navigation", () => {
    const summary = makeStandardSummary();
    const { panel, tooltip, tipEl } = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: summary }),
    );

    const barsWrap = panel.querySelector(".daily-bars");
    assert.ok(barsWrap, "Expected .daily-bars container");
    assert.equal(barsWrap.getAttribute("role"), "group");
    assert.equal(barsWrap.getAttribute("aria-label"), "Last 7 days usage bar chart");
    assert.equal(barsWrap.classList.contains("is-dense"), false);

    const barBtns = barsWrap.querySelectorAll(".dbar-col");
    assert.equal(barBtns.length, 5);
    for (let i = 0; i < barBtns.length; i += 1) {
      const btn = barBtns[i];
      assert.equal(btn.tagName, "BUTTON");
      assert.equal(btn.type, "button");
      assert.equal(btn.hasAttribute("title"), false, "Native title must be absent to avoid tooltip collision");
      assert.equal(btn.title, "");
      assert.equal(btn.getAttribute("data-bar-idx"), String(i));
    }
    assert.equal(barBtns[0].getAttribute("data-bar-label"), "May 9");
    assert.equal(barBtns[0].getAttribute("aria-label"), "May 9: No activity, 0 calls");
    assert.equal(barBtns[1].getAttribute("aria-label"), "May 10: \u2248 $0.01, 1 call");
    assert.equal(barBtns[3].getAttribute("data-bar-label"), "May 12");
    assert.equal(barBtns[3].getAttribute("aria-label"), "May 12: \u2248 $128.00, 842 calls");

    // Roving tabindex defaults to peakIdx (index 3)
    assert.deepEqual(
      barBtns.map((b) => b.getAttribute("tabindex")),
      ["-1", "-1", "-1", "0", "-1"],
    );

    // Fallback to defaultTabIdx (3) when document.activeElement is outside barBtns
    const externalBtn = env.document.createElement("button");
    panel.append(externalBtn);
    externalBtn.focus();
    const fallbackLeft = new FakeEvent("keydown", { bubbles: true, key: "ArrowLeft" });
    barsWrap.dispatchEvent(fallbackLeft);
    assert.equal(fallbackLeft.defaultPrevented, true);
    assert.equal(env.document.activeElement, barBtns[2]);
    assert.deepEqual(
      barBtns.map((b) => b.getAttribute("tabindex")),
      ["-1", "-1", "0", "-1", "-1"],
    );
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.ok(tipEl.textContent.includes("May 11"));

    // ArrowRight moves to 3, then 4, then clamps at 4
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowRight" }));
    assert.equal(env.document.activeElement, barBtns[3]);
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowRight" }));
    assert.equal(env.document.activeElement, barBtns[4]);
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowRight" }));
    assert.equal(env.document.activeElement, barBtns[4]);

    // Home jumps to 0 and ArrowLeft clamps at 0
    const homeEv = new FakeEvent("keydown", { bubbles: true, key: "Home" });
    barsWrap.dispatchEvent(homeEv);
    assert.equal(homeEv.defaultPrevented, true);
    assert.equal(env.document.activeElement, barBtns[0]);
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "ArrowLeft" }));
    assert.equal(env.document.activeElement, barBtns[0]);

    // End jumps to last index (4)
    const endEv = new FakeEvent("keydown", { bubbles: true, key: "End" });
    barsWrap.dispatchEvent(endEv);
    assert.equal(endEv.defaultPrevented, true);
    assert.equal(env.document.activeElement, barBtns[4]);

    // Modifier keys (ctrlKey / altKey / metaKey) are ignored
    for (const mod of ["ctrlKey", "altKey", "metaKey"] as const) {
      const modEv = new FakeEvent("keydown", { bubbles: true, key: "ArrowLeft" });
      (modEv as unknown as Record<string, boolean>)[mod] = true;
      barsWrap.dispatchEvent(modEv);
      assert.equal(modEv.defaultPrevented, false, `${mod} + ArrowLeft must be ignored`);
      assert.equal(env.document.activeElement, barBtns[4]);
    }

    // Escape closes tooltip and clears active bar dimming
    assert.equal(barsWrap.classList.contains("has-active"), true);
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(barBtns[4].classList.contains("is-active"), false);

    tooltip.destroy();

    // Density threshold: 14 buckets -> NOT dense; 15 buckets -> .is-dense
    const makeNBuckets = (n: number) =>
      Array.from({ length: n }, (_, i) =>
        makeBucket(`2026-05-${String(i + 1).padStart(2, "0")}`, i === 0 ? 1 : 0, i === 0 ? 1000 : 0, 0, i === 0 ? 100 : 0),
      );
    const m14 = mountUsage(
      makeState({ usageRange: "30d", usageSummary: makeSummaryFromBuckets("30d", makeNBuckets(14)) }),
    );
    assert.equal(m14.panel.querySelector(".daily-bars")?.classList.contains("is-dense"), false);
    m14.tooltip.destroy();

    const m15 = mountUsage(
      makeState({ usageRange: "30d", usageSummary: makeSummaryFromBuckets("30d", makeNBuckets(15)) }),
    );
    assert.equal(m15.panel.querySelector(".daily-bars")?.classList.contains("is-dense"), true);
    m15.tooltip.destroy();
  });

  it("renders .dbar-val labels above non-zero bars in $ and Tokens views, falls back on unpriced models, and respects <= 8 and all-zero thresholds", () => {
    const summary = makeStandardSummary();

    // 1. $ view (useCostScale === true) -> .has-bar-vals, .dbar-val directly before .dbar-stack on non-zero bars only
    const container = env.document.createElement("div");
    container.rect = { left: 0, top: 0, right: 360, bottom: 640, width: 360, height: 640 };
    const panel = env.document.createElement("div");
    container.append(panel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const ctrl = createUsageController(panel as unknown as HTMLElement, tooltip);
    const actions = makeActions();

    ctrl.update(makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: summary }), actions);
    const usdWrap = panel.querySelector(".daily-bars")!;
    assert.equal(usdWrap.classList.contains("has-bar-vals"), true);
    assert.equal(usdWrap.classList.contains("has-sparse-vals"), false);
    assert.equal(usdWrap.classList.contains("is-dense"), false);

    const usdCols = usdWrap.querySelectorAll(".dbar-col");
    assert.equal(usdCols.length, 5);
    assert.equal(usdCols[0].querySelector(".dbar-val"), null, "zero bar must omit .dbar-val");
    assert.equal(usdCols[0].getAttribute("aria-label"), "May 9: No activity, 0 calls");

    const expectedUsdVals: ReadonlyArray<[number, string]> = [
      [1, "$0.01"],
      [2, "<$0.01"],
      [3, "$128"],
      [4, "$4.10"],
    ];
    for (const [idx, expected] of expectedUsdVals) {
      const col = usdCols[idx];
      const valEl = col.querySelector(".dbar-val");
      const stackEl = col.querySelector(".dbar-stack");
      assert.ok(valEl, `bar ${idx} must render .dbar-val`);
      assert.ok(stackEl, `bar ${idx} must render .dbar-stack`);
      assert.equal(valEl.tagName, "SPAN");
      assert.equal(valEl.classList.contains("num"), true);
      assert.equal(valEl.classList.contains("is-edge-start"), false);
      assert.equal(valEl.classList.contains("is-edge-end"), false);
      assert.equal(valEl.getAttribute("aria-hidden"), "true");
      assert.equal(valEl.textContent, expected);
      assert.equal(
        col.children.indexOf(valEl) < col.children.indexOf(stackEl),
        true,
        `bar ${idx} .dbar-val must appear before .dbar-stack`,
      );
    }

    // 2. Switching to Tokens view (!useCostScale) updates .dbar-val text to formatCompactTokens(...)
    ctrl.update(makeState({ usageRange: "7d", usageUnit: "tok", usageSummary: summary }), actions);
    const tokWrap = panel.querySelector(".daily-bars")!;
    assert.equal(tokWrap.classList.contains("has-bar-vals"), true);
    const tokCols = tokWrap.querySelectorAll(".dbar-col");
    assert.equal(tokCols[0].querySelector(".dbar-val"), null, "zero bar must omit .dbar-val in Tokens view");
    assert.deepEqual(
      tokCols.slice(1).map((c) => c.querySelector(".dbar-val")?.textContent),
      ["500", "2.1K", "159.4M", "1.1M"],
    );
    tooltip.destroy();

    // 3. Unpriced-model fallback in $ view (useCostScale === false) renders compact token labels
    const unpricedSummary = makeStandardSummary("custom-unpriced-endpoint-model");
    const unpriced = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: unpricedSummary }),
    );
    const unpricedWrap = unpriced.panel.querySelector(".daily-bars")!;
    assert.equal(unpricedWrap.classList.contains("has-bar-vals"), true);
    const unpricedCols = unpricedWrap.querySelectorAll(".dbar-col");
    assert.equal(unpricedCols[0].querySelector(".dbar-val"), null);
    assert.deepEqual(
      unpricedCols.slice(1).map((c) => c.querySelector(".dbar-val")?.textContent),
      ["500", "2.1K", "159.4M", "1.1M"],
    );
    unpriced.tooltip.destroy();

    // 4. Bucket-count thresholds: <= 8 shows all non-zero labels without .has-sparse-vals;
    //    > 8 enables .has-sparse-vals while keeping .has-bar-vals; > 14 also sets .is-dense.
    const makeNBuckets = (n: number, hourly = false) =>
      Array.from({ length: n }, (_, i) =>
        makeBucket(
          hourly ? `${String(i).padStart(2, "0")}:00` : `2026-05-${String(i + 1).padStart(2, "0")}`,
          i === 0 ? 2 : 0,
          i === 0 ? 500_000 : 0,
          0,
          i === 0 ? 100_000 : 0,
        ),
      );

    const thresholdCases: ReadonlyArray<{
      range: UsageRange;
      n: number;
      hourly?: boolean;
      expectBarVals: boolean;
      expectSparseVals: boolean;
      expectDense: boolean;
    }> = [
      { range: "1d", n: 8, hourly: true, expectBarVals: true, expectSparseVals: false, expectDense: false },
      { range: "1d", n: 9, hourly: true, expectBarVals: true, expectSparseVals: true, expectDense: false },
      { range: "30d", n: 14, expectBarVals: true, expectSparseVals: true, expectDense: false },
      { range: "1d", n: 24, hourly: true, expectBarVals: true, expectSparseVals: true, expectDense: true },
      { range: "30d", n: 30, expectBarVals: true, expectSparseVals: true, expectDense: true },
    ];
    for (const tc of thresholdCases) {
      const mounted = mountUsage(
        makeState({
          usageRange: tc.range,
          usageUnit: "usd",
          usageSummary: makeSummaryFromBuckets(tc.range, makeNBuckets(tc.n, tc.hourly)),
        }),
      );
      const wrap = mounted.panel.querySelector(".daily-bars")!;
      assert.equal(
        wrap.classList.contains("has-bar-vals"),
        tc.expectBarVals,
        `${tc.n} buckets has-bar-vals`,
      );
      assert.equal(
        wrap.classList.contains("has-sparse-vals"),
        tc.expectSparseVals,
        `${tc.n} buckets has-sparse-vals`,
      );
      assert.equal(
        wrap.classList.contains("is-dense"),
        tc.expectDense,
        `${tc.n} buckets is-dense`,
      );
      assert.equal(
        wrap.querySelectorAll(".dbar-val").length,
        1,
        `${tc.n} buckets .dbar-val count`,
      );
      mounted.tooltip.destroy();
    }

    // 5. All-zero buckets (maxVal === 0) omits .has-bar-vals, .has-sparse-vals, and .dbar-val across 1d/7d/30d
    for (const range of ["1d", "7d", "30d"] as const) {
      const allZeroSummary: UsageSummary = {
        ...makeSummaryFromBuckets(range, [
          makeBucket(range === "1d" ? "00:00" : "2026-05-13", 0, 0, 0, 0),
          makeBucket(range === "1d" ? "01:00" : "2026-05-14", 0, 0, 0, 0),
          makeBucket(range === "1d" ? "02:00" : "2026-05-15", 0, 0, 0, 0),
        ]),
        totals: makeBucket("", 1, 100, 0, 10),
      };
      const allZero = mountUsage(
        makeState({ usageRange: range, usageUnit: "usd", usageSummary: allZeroSummary }),
      );
      const zeroWrap = allZero.panel.querySelector(".daily-bars")!;
      assert.equal(zeroWrap.classList.contains("has-bar-vals"), false, `${range} all-zero has-bar-vals`);
      assert.equal(zeroWrap.classList.contains("has-sparse-vals"), false, `${range} all-zero has-sparse-vals`);
      assert.equal(zeroWrap.querySelectorAll(".dbar-val").length, 0, `${range} all-zero .dbar-val count`);
      allZero.tooltip.destroy();
    }
  });

  it("picks spaced, non-colliding sparse bar-value indices for 1d and 30d charts and renders both USD and Token labels", () => {
    // 1. Pure pickBarValueIndices invariants: empty/zero, <= 8, minGap >= ceil(n/6), taller-neighbor guard
    assert.equal(pickBarValueIndices([], 0).size, 0);
    assert.equal(pickBarValueIndices([0, 0, 0], 0).size, 0);
    assert.deepEqual([...pickBarValueIndices([0, 10, 0, 20], 20)], [1, 3]);

    // 30d: global peak at idx 13 (733), secondary peaks at idx 0 (200), 6 (100), 21 (300), 29 (250)
    // Short bar at idx 15 (10) is within neighborReach=2 of peak 13 (733 > 10 + 733*0.05) -> skipped!
    const totals30 = new Array<number>(30).fill(0);
    totals30[0] = 200;
    totals30[6] = 100;
    totals30[13] = 733;
    totals30[15] = 10;
    totals30[21] = 300;
    totals30[29] = 250;
    const picked30 = pickBarValueIndices(totals30, 733);
    assert.equal(picked30.has(13), true, "global peak must be labeled");
    assert.equal(picked30.has(15), false, "short bar within neighborReach of tall peak must be skipped");
    assert.equal(picked30.has(0), true);
    assert.equal(picked30.has(21), true);
    assert.equal(picked30.has(29), true);
    const sorted30 = [...picked30].sort((a, b) => a - b);
    const minGap30 = Math.max(2, Math.ceil(30 / 6)); // 5
    for (let i = 1; i < sorted30.length; i += 1) {
      assert.ok(sorted30[i] - sorted30[i - 1] >= minGap30, `30d gap >= ${minGap30}`);
    }

    // 24h: minGap = Math.max(2, Math.ceil(24 / 6)) = 4, neighborReach = 2
    const totals24 = new Array<number>(24).fill(0);
    totals24[2] = 50;
    totals24[3] = 100; // peak in cluster; idx 2 is within neighborReach & shorter -> skipped
    totals24[10] = 80;
    totals24[11] = 79; // within 5% tolerance of 100*0.05=5, but blocked by minGap=4 from idx 10
    totals24[20] = 60;
    const picked24 = pickBarValueIndices(totals24, 100);
    assert.equal(picked24.has(3), true);
    assert.equal(picked24.has(2), false);
    assert.equal(picked24.has(10), true);
    assert.equal(picked24.has(11), false);
    assert.equal(picked24.has(20), true);

    // 2. DOM verification for 30d with edge labels (idx 0 and idx 29) in $ mode, Tokens mode, and unpriced fallback
    const make30dBuckets = () =>
      Array.from({ length: 30 }, (_, i) => {
        const day = `2026-05-${String(i + 1).padStart(2, "0")}`;
        if (i === 0) return makeBucket(day, 5, 10_000_000, 0, 1_000_000);
        if (i === 13) return makeBucket(day, 12, 100_000_000, 0, 10_000_000);
        if (i === 15) return makeBucket(day, 1, 100_000, 0, 10_000);
        if (i === 29) return makeBucket(day, 6, 20_000_000, 0, 2_000_000);
        return makeBucket(day, 0, 0, 0, 0);
      });

    const usd30 = mountUsage(
      makeState({
        usageRange: "30d",
        usageUnit: "usd",
        usageSummary: makeSummaryFromBuckets("30d", make30dBuckets()),
      }),
    );
    const wrap30 = usd30.panel.querySelector(".daily-bars")!;
    assert.equal(wrap30.classList.contains("has-bar-vals"), true);
    assert.equal(wrap30.classList.contains("has-sparse-vals"), true);
    assert.equal(wrap30.classList.contains("is-dense"), true);
    const cols30 = wrap30.querySelectorAll(".dbar-col");
    assert.equal(cols30[0].querySelector(".dbar-val")?.classList.contains("is-edge-start"), true);
    assert.equal(cols30[13].querySelector(".dbar-val")?.classList.contains("is-edge-start"), false);
    assert.equal(cols30[13].querySelector(".dbar-val")?.classList.contains("is-edge-end"), false);
    assert.equal(cols30[15].querySelector(".dbar-val"), null, "short neighbor near peak must omit .dbar-val");
    assert.equal(cols30[29].querySelector(".dbar-val")?.classList.contains("is-edge-end"), true);
    assert.match(cols30[13].querySelector(".dbar-val")?.textContent ?? "", /^\$\d/);
    usd30.tooltip.destroy();

    // Tokens mode on 30d
    const tok30 = mountUsage(
      makeState({
        usageRange: "30d",
        usageUnit: "tok",
        usageSummary: makeSummaryFromBuckets("30d", make30dBuckets()),
      }),
    );
    const tokCols30 = tok30.panel.querySelectorAll(".daily-bars .dbar-col");
    assert.equal(tokCols30[0].querySelector(".dbar-val")?.textContent, "11M");
    assert.equal(tokCols30[13].querySelector(".dbar-val")?.textContent, "110M");
    assert.equal(tokCols30[29].querySelector(".dbar-val")?.textContent, "22M");
    tok30.tooltip.destroy();

    // Unpriced fallback in $ mode on 1d (24h)
    const buckets24 = Array.from({ length: 24 }, (_, i) => {
      const hour = `${String(i).padStart(2, "0")}:00`;
      if (i === 4) return makeBucket(hour, 2, 1_000_000, 0, 200_000);
      if (i === 18) return makeBucket(hour, 4, 3_000_000, 0, 500_000);
      return makeBucket(hour, 0, 0, 0, 0);
    });
    const unpriced1d = mountUsage(
      makeState({
        usageRange: "1d",
        usageUnit: "usd",
        usageSummary: makeSummaryFromBuckets("1d", buckets24, "custom-unpriced-endpoint-model"),
      }),
    );
    const wrap1d = unpriced1d.panel.querySelector(".daily-bars")!;
    assert.equal(wrap1d.classList.contains("has-bar-vals"), true);
    assert.equal(wrap1d.classList.contains("has-sparse-vals"), true);
    const cols1d = wrap1d.querySelectorAll(".dbar-col");
    assert.equal(cols1d[4].querySelector(".dbar-val")?.textContent, "1.2M");
    assert.equal(cols1d[18].querySelector(".dbar-val")?.textContent, "3.5M");
    unpriced1d.tooltip.destroy();
  });

  it("renders Option T1 popover content across 1d/7d/30d, USD vs Tokens swap, Peak pill edge cases, unpriced models, empty/zero-input/sub-cent buckets, and singular vs plural calls", () => {
    const summary = makeStandardSummary();

    // 1. 7d USD mode (priced)
    const usd = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: summary }),
    );
    const usdBars = usd.panel.querySelectorAll(".daily-bars .dbar-col");

    // Peak bar (index 3: May 12)
    usdBars[3].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(usd.tipEl.classList.contains("bar-tooltip"), true);
    assert.equal(usd.tipEl.querySelector(".bt-hdr .bt-title > span")?.textContent, "May 12");
    const peakBadge = usd.tipEl.querySelector(".bt-hdr .bt-title .tag.tag-brand.tag-xs");
    assert.ok(peakBadge, "Peak bar must render .tag.tag-brand.tag-xs Peak pill");
    assert.equal(peakBadge.textContent, "Peak");
    assert.equal(usd.tipEl.querySelector(".bt-hdr .bt-total.num")?.textContent, "\u2248 $128.00");

    const usdRows = usd.tipEl.querySelectorAll(".bt-rows.num .bt-row");
    assert.equal(usdRows.length, 3);
    assert.deepEqual(
      usdRows.map((row) => [
        row.classList.contains("is-tok-only"),
        row.querySelector(".bt-k .ldot")?.className,
        row.querySelector(".bt-k")?.textContent,
        row.querySelector(".bt-tok")?.textContent,
        row.querySelector(".bt-val")?.textContent,
      ]),
      [
        [false, "ldot seg-cache", "Cache read", "140M", "$28.00"],
        [false, "ldot seg-new", "New input", "18M", "$72.00"],
        [false, "ldot seg-out", "Output", "1.4M", "$28.00"],
      ],
    );
    assert.equal(
      usd.tipEl.querySelector(".bt-foot.num")?.textContent,
      "842 calls \u00b7 89% cache \u00b7 \u2248 $532 saved",
    );

    // Non-peak multi-thousand calls bar (index 4: May 13) -> no Peak pill, comma-formatted calls + $1.90 saved
    usdBars[4].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(usd.tipEl.querySelector(".bt-hdr .tag"), null);
    assert.equal(
      usd.tipEl.querySelector(".bt-foot.num")?.textContent,
      "1,234 calls \u00b7 50% cache \u00b7 \u2248 $1.90 saved",
    );

    // Empty bucket (index 0: May 9) -> header + .bt-empty only, zero rows, zero footer
    usdBars[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(usd.tipEl.querySelector(".bt-hdr .tag"), null);
    assert.equal(usd.tipEl.querySelector(".bt-hdr .bt-title")?.textContent, "May 9");
    assert.equal(usd.tipEl.querySelector(".bt-hdr .bt-total")?.textContent, "\u2248 $0.00");
    assert.equal(usd.tipEl.querySelector(".bt-empty")?.textContent, "No activity \u00b7 0 calls");
    assert.equal(usd.tipEl.querySelector(".bt-rows"), null);
    assert.equal(usd.tipEl.querySelector(".bt-foot"), null);

    // Zero-input active bucket (index 1: May 10) -> singular "1 call", omits "% cache" and "saved"
    usdBars[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(usd.tipEl.querySelector(".bt-foot")?.textContent, "1 call");
    assert.equal(usd.tipEl.textContent.includes("% cache"), false);
    assert.equal(usd.tipEl.textContent.includes("saved"), false);

    // Sub-cent savings bucket (index 2: May 11) -> <$0.01 rows & total, omits "saved" when < $0.01
    usdBars[2].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(usd.tipEl.querySelector(".bt-hdr .bt-total")?.textContent, "\u2248 <$0.01");
    assert.deepEqual(
      usd.tipEl.querySelectorAll(".bt-rows .bt-val").map((v) => v.textContent),
      ["<$0.01", "<$0.01", "<$0.01"],
    );
    assert.equal(usd.tipEl.querySelector(".bt-foot")?.textContent, "1 call \u00b7 50% cache");
    assert.equal(usd.tipEl.textContent.includes("saved"), false);
    usd.tooltip.destroy();

    // 2. 7d Tokens mode (priced) -> header shows total tokens, row columns swap muted USD vs bold tokens
    const tok = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "tok", usageSummary: summary }),
    );
    const tokBars = tok.panel.querySelectorAll(".daily-bars .dbar-col");
    tokBars[3].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tok.tipEl.querySelector(".bt-hdr .bt-total.num")?.textContent, "159.4M");
    assert.ok(tok.tipEl.querySelector(".bt-hdr .tag.tag-brand.tag-xs"));
    assert.deepEqual(
      tok.tipEl.querySelectorAll(".bt-rows .bt-row").map((row) => [
        row.querySelector(".bt-k")?.textContent,
        row.querySelector(".bt-tok")?.textContent,
        row.querySelector(".bt-val")?.textContent,
      ]),
      [
        ["Cache read", "$28.00", "140M"],
        ["New input", "$72.00", "18M"],
        ["Output", "$28.00", "1.4M"],
      ],
    );
    assert.equal(
      tok.tipEl.querySelector(".bt-foot")?.textContent,
      "842 calls \u00b7 89% cache \u00b7 \u2248 $532 saved",
    );
    tokBars[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tok.tipEl.querySelector(".bt-hdr .bt-total")?.textContent, "0");
    assert.equal(tok.tipEl.querySelector(".bt-empty")?.textContent, "No activity \u00b7 0 calls");
    tok.tooltip.destroy();

    // 3. 1d hourly range ("09:00", "14:00") and 30d range ("Apr 16" + .is-dense)
    const summary1d = makeSummaryFromBuckets("1d", [
      makeBucket("09:00", 3, 10_000, 5_000, 1_000),
      makeBucket("14:00", 5, 40_000, 30_000, 4_000),
    ]);
    const h1d = mountUsage(
      makeState({ usageRange: "1d", usageUnit: "usd", usageSummary: summary1d }),
    );
    const h1dBars = h1d.panel.querySelectorAll(".daily-bars .dbar-col");
    h1dBars[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(h1d.tipEl.querySelector(".bt-hdr .bt-title")?.textContent, "09:00");
    h1dBars[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(h1d.tipEl.querySelector(".bt-hdr .bt-title > span")?.textContent, "14:00");
    assert.ok(h1d.tipEl.querySelector(".bt-hdr .tag"));
    h1d.tooltip.destroy();

    const buckets30d = Array.from({ length: 30 }, (_, i) =>
      makeBucket(
        i < 15 ? `2026-04-${String(i + 16).padStart(2, "0")}` : `2026-05-${String(i - 14).padStart(2, "0")}`,
        i === 0 ? 2 : 0,
        i === 0 ? 50_000 : 0,
        i === 0 ? 25_000 : 0,
        i === 0 ? 5_000 : 0,
      ),
    );
    const h30d = mountUsage(
      makeState({
        usageRange: "30d",
        usageUnit: "usd",
        usageSummary: makeSummaryFromBuckets("30d", buckets30d),
      }),
    );
    assert.equal(h30d.panel.querySelector(".daily-bars")?.classList.contains("is-dense"), true);
    h30d.panel.querySelectorAll(".daily-bars .dbar-col")[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(h30d.tipEl.querySelector(".bt-hdr .bt-title > span")?.textContent, "Apr 16");
    h30d.tooltip.destroy();

    // 4. Peak pill edge cases: ties (first wins), single-bar, all-zero
    const tiedSummary = makeSummaryFromBuckets("7d", [
      makeBucket("2026-05-10", 4, 10_000, 5_000, 2_000),
      makeBucket("2026-05-11", 4, 10_000, 5_000, 2_000),
    ]);
    const hTie = mountUsage(makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: tiedSummary }));
    const tieBars = hTie.panel.querySelectorAll(".daily-bars .dbar-col");
    tieBars[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.ok(hTie.tipEl.querySelector(".bt-hdr .tag"), "First tied peak must show Peak pill");
    tieBars[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(hTie.tipEl.querySelector(".bt-hdr .tag"), null, "Second tied bar must NOT show Peak pill");
    hTie.tooltip.destroy();

    const singleSummary = makeSummaryFromBuckets("7d", [
      makeBucket("2026-05-15", 2, 10_000, 4_000, 1_000),
    ]);
    const hSingle = mountUsage(makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: singleSummary }));
    hSingle.panel.querySelectorAll(".daily-bars .dbar-col")[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.ok(hSingle.tipEl.querySelector(".bt-hdr .tag"), "Single active bar must show Peak pill");
    hSingle.tooltip.destroy();

    // All-zero buckets (with non-zero totals so chart renders instead of empty card)
    const allZeroBucketsSummary: UsageSummary = {
      ...makeSummaryFromBuckets("7d", [
        makeBucket("2026-05-13", 0, 0, 0, 0),
        makeBucket("2026-05-14", 0, 0, 0, 0),
        makeBucket("2026-05-15", 0, 0, 0, 0),
      ]),
      totals: makeBucket("", 1, 100, 0, 10),
    };
    const hZero = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: allZeroBucketsSummary }),
    );
    const zeroBars = hZero.panel.querySelectorAll(".daily-bars .dbar-col");
    assert.deepEqual(
      zeroBars.map((b) => b.getAttribute("tabindex")),
      ["-1", "-1", "0"],
      "All-zero chart falls back roving tabindex to last bar",
    );
    for (const zb of zeroBars) {
      zb.dispatchEvent(new FakeEvent("mouseenter"));
      assert.equal(hZero.tipEl.querySelector(".bt-hdr .tag"), null, "All-zero bars never show Peak pill");
    }
    hZero.tooltip.destroy();

    // 5. Unpriced models (bCost === null) in both USD and Tokens modes -> .is-tok-only, no "$0.00", no "saved"
    const unpricedSummary = makeStandardSummary("custom-unpriced-endpoint-model");
    for (const unit of ["usd", "tok"] as const) {
      const hu = mountUsage(
        makeState({ usageRange: "7d", usageUnit: unit, usageSummary: unpricedSummary }),
      );
      const uBars = hu.panel.querySelectorAll(".daily-bars .dbar-col");
      uBars[3].dispatchEvent(new FakeEvent("mouseenter"));
      assert.equal(hu.tipEl.querySelector(".bt-hdr .bt-total")?.textContent, "159.4M", `unpriced ${unit} total`);
      const rows = hu.tipEl.querySelectorAll(".bt-rows .bt-row");
      assert.equal(rows.length, 3);
      for (const row of rows) {
        assert.equal(row.classList.contains("is-tok-only"), true, `unpriced ${unit} row must be .is-tok-only`);
        assert.equal(row.querySelector(".bt-tok"), null, `unpriced ${unit} row must omit .bt-tok`);
      }
      assert.deepEqual(
        rows.map((r) => r.querySelector(".bt-val")?.textContent),
        ["140M", "18M", "1.4M"],
      );
      assert.equal(hu.tipEl.textContent.includes("$0.00"), false, `unpriced ${unit} must never fabricate $0.00`);
      assert.equal(hu.tipEl.textContent.includes("saved"), false, `unpriced ${unit} must omit saved`);
      assert.equal(hu.tipEl.querySelector(".bt-foot")?.textContent, "842 calls \u00b7 89% cache");
      hu.tooltip.destroy();
    }
  });

  it("manages sibling dimming (.has-active/.is-active) across Bar A -> Bar B transitions, hover-bridge, blur, Escape, hideNow, and non-chart tooltip takeover", () => {
    const { container, panel, tooltip, tipEl } = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: makeStandardSummary() }),
    );
    const barsWrap = panel.querySelector(".daily-bars")!;
    const bars = barsWrap.querySelectorAll(".dbar-col");

    // Hover Bar A (index 3)
    bars[3].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(barsWrap.classList.contains("has-active"), true);
    assert.equal(bars[3].classList.contains("is-active"), true);
    assert.equal(bars[4].classList.contains("is-active"), false);
    assert.equal(bars[3].getAttribute("aria-describedby"), "model-tooltip");

    // Transition Bar A (3) -> Bar B (4): must keep .has-active and transfer .is-active cleanly without clobbering
    bars[4].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(barsWrap.classList.contains("has-active"), true);
    assert.equal(bars[3].classList.contains("is-active"), false);
    assert.equal(bars[3].getAttribute("aria-describedby"), null);
    assert.equal(bars[4].classList.contains("is-active"), true);
    assert.equal(bars[4].getAttribute("aria-describedby"), "model-tooltip");

    // Clicking already-active Bar B preserves active state (no self-dismiss race)
    bars[4].click();
    assert.equal(barsWrap.classList.contains("has-active"), true);
    assert.equal(bars[4].classList.contains("is-active"), true);
    assert.equal(tipEl.classList.contains("visible"), true);

    // mouseleave uses hover-bridge timer; entering #model-tooltip cancels hide
    bars[4].dispatchEvent(new FakeEvent("mouseleave"));
    assert.equal(barsWrap.classList.contains("has-active"), true);
    assert.equal(tipEl.classList.contains("visible"), true);
    tipEl.dispatchEvent(new FakeEvent("mouseenter"));
    env.flushTimers();
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(barsWrap.classList.contains("has-active"), true);

    // mouseleave from tooltip + timer flush hides and cleans up
    tipEl.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(bars[4].classList.contains("is-active"), false);
    assert.equal(bars[4].getAttribute("aria-describedby"), null);

    // Focus -> blur immediately cleans up
    bars[2].focus();
    assert.equal(barsWrap.classList.contains("has-active"), true);
    assert.equal(bars[2].classList.contains("is-active"), true);
    bars[2].blur();
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(bars[2].classList.contains("is-active"), false);

    // Escape immediately cleans up
    bars[3].focus();
    barsWrap.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(bars[3].classList.contains("is-active"), false);

    // hideNow immediately cleans up
    bars[3].dispatchEvent(new FakeEvent("mouseenter"));
    tooltip.hideNow();
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(bars[3].classList.contains("is-active"), false);

    // Switching to a non-chart tooltip (showInfo) removes .bar-tooltip / caret and invokes chart onDismiss
    bars[3].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("bar-tooltip"), true);
    assert.ok(tipEl.querySelector(".bar-tip-caret"));
    const otherBtn = env.document.createElement("button");
    container.append(otherBtn);
    tooltip.showInfo(otherBtn as unknown as HTMLElement, { title: "Info", desc: "Non-chart tooltip" });
    assert.equal(barsWrap.classList.contains("has-active"), false);
    assert.equal(bars[3].classList.contains("is-active"), false);
    assert.equal(bars[3].getAttribute("aria-describedby"), null);
    assert.equal(tipEl.classList.contains("bar-tooltip"), false);
    assert.equal(tipEl.classList.contains("is-below"), false);
    assert.equal(tipEl.querySelector(".bar-tip-caret"), null);
    assert.equal(otherBtn.getAttribute("aria-describedby"), "model-tooltip");

    tooltip.destroy();
  });

  it("clamps popover within 360px viewport (>= 8px inset), clamps .bar-tip-caret to [12, width-12], flips .is-below when top < 48, and resets cleanly on hide", () => {
    const { panel, tooltip, tipEl } = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: makeStandardSummary() }),
      { left: 0, top: 0, right: 360, bottom: 640, width: 360, height: 640 },
    );
    const bars = panel.querySelectorAll(".daily-bars .dbar-col");
    const tipWidth = 240;
    const tipHeight = 110;
    tipEl.rect = { left: 0, top: 0, right: tipWidth, bottom: tipHeight, width: tipWidth, height: tipHeight };

    // Leftmost bar (anchorCenterX = 9) -> left clamped to 8px, caret clamped to 12px
    bars[0].rect = { left: 4, top: 260, right: 14, bottom: 320, width: 10, height: 60 };
    bars[0].dispatchEvent(new FakeEvent("mouseenter"));
    const left0 = Number.parseInt(tipEl.style.left, 10);
    const top0 = Number.parseInt(tipEl.style.top, 10);
    const caret0 = tipEl.querySelector(".bar-tip-caret");
    assert.ok(caret0, "Expected .bar-tip-caret");
    assert.equal(caret0.getAttribute("aria-hidden"), "true");
    assert.ok(left0 >= 8 && left0 + tipWidth <= 352, `leftmost left=${left0} out of [8, 112]`);
    assert.equal(left0, 8);
    assert.equal(top0, 260 - tipHeight - 9);
    assert.equal(tipEl.classList.contains("is-below"), false);
    assert.equal(Number.parseInt(caret0.style.left, 10), 12);

    // Center bar (anchorCenterX = 180) -> left = 60, caret = 120px
    bars[2].rect = { left: 175, top: 260, right: 185, bottom: 320, width: 10, height: 60 };
    bars[2].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(Number.parseInt(tipEl.style.left, 10), 60);
    assert.equal(Number.parseInt(tipEl.querySelector(".bar-tip-caret")!.style.left, 10), 120);

    // Rightmost bar (anchorCenterX = 351) -> left clamped to 112px (112 + 240 = 352), caret clamped to 228px
    bars[4].rect = { left: 346, top: 260, right: 356, bottom: 320, width: 10, height: 60 };
    bars[4].dispatchEvent(new FakeEvent("mouseenter"));
    const left4 = Number.parseInt(tipEl.style.left, 10);
    const caret4 = Number.parseInt(tipEl.querySelector(".bar-tip-caret")!.style.left, 10);
    assert.ok(left4 >= 8 && left4 + tipWidth <= 352, `rightmost left=${left4} out of [8, 112]`);
    assert.equal(left4, 112);
    assert.equal(caret4, tipWidth - 12);

    // Near-top bar (top = 100 -> 100 - 110 - 9 = -19 < 48) -> flips below with .is-below
    bars[3].rect = { left: 175, top: 100, right: 185, bottom: 150, width: 10, height: 50 };
    bars[3].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("is-below"), true);
    assert.equal(Number.parseInt(tipEl.style.top, 10), 150 + 9);

    // Clean layout & DOM reset on hide
    tooltip.hideNow();
    assert.equal(tipEl.classList.contains("visible"), false);
    assert.equal(tipEl.classList.contains("bar-tooltip"), false);
    assert.equal(tipEl.classList.contains("is-below"), false);
    assert.equal(tipEl.style.left, "0px");
    assert.equal(tipEl.style.top, "0px");
    assert.equal(tipEl.childNodes.length, 0);

    // Multi-class & blank extraClass tokenization in showRich does not throw and cleans up all classes
    const contentNode = env.document.createElement("div");
    contentNode.textContent = "multi";
    tooltip.showRich(bars[0] as unknown as HTMLElement, contentNode as unknown as Node, {
      extraClass: "  bar-tooltip   extra-token  ",
      caret: true,
    });
    assert.equal(tipEl.classList.contains("bar-tooltip"), true);
    assert.equal(tipEl.classList.contains("extra-token"), true);
    tooltip.hideNow();
    assert.equal(tipEl.classList.contains("bar-tooltip"), false);
    assert.equal(tipEl.classList.contains("extra-token"), false);

    tooltip.destroy();
  });

  it("createUsageController defers background-poll rebuild while tooltip is open, flushes on onHide, avoids re-entrant double-render on immediate=true, and preserves focused data-usage-ctrl", () => {
    const container = env.document.createElement("div");
    const usagePanel = env.document.createElement("div");
    container.append(usagePanel);
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const ctrl = createUsageController(usagePanel as unknown as HTMLElement, tooltip);
    const actions = makeActions();

    const s1 = makeState({
      usageRange: "7d",
      usageUnit: "usd",
      usageSummary: makeSummaryFromBuckets("7d", [
        makeBucket("2026-05-14", 1, 10_000, 5_000, 1_000),
        makeBucket("2026-05-15", 2, 20_000, 10_000, 2_000),
      ]),
    });
    ctrl.update(s1, actions);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 2);

    // Open bar tooltip inside usagePanel
    const bar0 = usagePanel.querySelectorAll(".daily-bars .dbar-col")[0];
    bar0.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), true);

    // Background poll (immediate = false) with 3 buckets -> deferred while tooltip stays open
    const s2 = makeState({
      usageRange: "7d",
      usageUnit: "usd",
      usageSummary: makeSummaryFromBuckets("7d", [
        makeBucket("2026-05-13", 1, 5_000, 1_000, 500),
        makeBucket("2026-05-14", 1, 10_000, 5_000, 1_000),
        makeBucket("2026-05-15", 2, 20_000, 10_000, 2_000),
      ]),
    });
    ctrl.update(s2, actions, false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 2);
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), true);

    // Close tooltip via mouseleave + timer flush -> onHide commits deferred s2
    bar0.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);

    // Keyboard bar-to-bar blur (relatedTarget inside .daily-bars) must NOT flush deferred poll or tear down DOM
    const tipEl = env.document.getElementById("model-tooltip")!;
    const s2Bars = usagePanel.querySelectorAll(".daily-bars .dbar-col");
    const fBar0 = s2Bars[0];
    const fBar1 = s2Bars[1];
    fBar0.focus();
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), true);
    assert.ok(tipEl.textContent.includes("May 13"));

    const s3 = makeState({
      usageRange: "7d",
      usageUnit: "usd",
      usageSummary: makeSummaryFromBuckets("7d", [
        makeBucket("2026-05-12", 1, 5_000, 1_000, 500),
        makeBucket("2026-05-13", 1, 5_000, 1_000, 500),
        makeBucket("2026-05-14", 1, 10_000, 5_000, 1_000),
        makeBucket("2026-05-15", 2, 20_000, 10_000, 2_000),
      ]),
    });
    ctrl.update(s3, actions, false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);

    // blur with relatedTarget = fBar1 keeps DOM intact and transfers tooltip cleanly on fBar1.focus()
    fBar0.blur(fBar1);
    assert.equal(
      usagePanel.contains(fBar1),
      true,
      "blur to sibling bar must NOT flush deferred poll and detach bar1",
    );
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);
    fBar1.focus();
    assert.equal(usagePanel.contains(fBar1), true);
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), true);
    assert.equal(fBar1.getAttribute("aria-describedby"), "model-tooltip");
    assert.ok(tipEl.textContent.includes("May 14"));

    // blur with relatedTarget = null hides tooltip and commits deferred s3 cleanly
    fBar1.blur(null);
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 4);

    // Queue deferred s1 while tooltip is open, then call immediate = true with s4 -> single commit (no re-entrant double-render!)
    const bar1 = usagePanel.querySelectorAll(".daily-bars .dbar-col")[1];
    bar1.dispatchEvent(new FakeEvent("mouseenter"));
    ctrl.update(s1, actions, false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 4);

    let replaceCalls = 0;
    const origReplace = usagePanel.replaceChildren.bind(usagePanel);
    usagePanel.replaceChildren = (...items) => {
      replaceCalls += 1;
      origReplace(...items);
    };

    const s4 = makeState({
      usageRange: "7d",
      usageUnit: "tok",
      usageSummary: s2.usageSummary,
    });
    ctrl.update(s4, actions, true);
    assert.equal(replaceCalls, 1, "immediate=true must clear pendingState before hideIfInside to prevent re-entrant double-render");
    assert.equal(tooltip.isOpenInside(usagePanel as unknown as HTMLElement), false);
    assert.equal(usagePanel.querySelector(".hero-sub")?.textContent, "total tokens");
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);
    usagePanel.replaceChildren = origReplace;

    // Preserves focus on active button[data-usage-ctrl] across immediate = true rebuild
    const tokBtn = usagePanel.querySelector('button[data-usage-ctrl="unit:tok"]')!;
    tokBtn.focus();
    assert.equal(env.document.activeElement, tokBtn);
    const s5 = makeState({
      usageRange: "7d",
      usageUnit: "usd",
      usageSummary: s2.usageSummary,
    });
    ctrl.update(s5, actions, true);
    const newTokBtn = usagePanel.querySelector('button[data-usage-ctrl="unit:tok"]')!;
    assert.notEqual(newTokBtn, tokBtn);
    assert.equal(env.document.activeElement, newTokBtn);

    // clearPending drops deferred update when leaving tab; returning later commits it
    const bar2 = usagePanel.querySelectorAll(".daily-bars .dbar-col")[2];
    bar2.dispatchEvent(new FakeEvent("mouseenter"));
    ctrl.update(s3, actions, false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);
    ctrl.clearPending();
    tooltip.hideIfInside(usagePanel as unknown as HTMLElement);
    usagePanel.hidden = true;
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 3);
    usagePanel.hidden = false;
    ctrl.update(s3, actions, false);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 4);

    // destroy() unsubscribes and turns future updates into no-ops
    ctrl.destroy();
    ctrl.update(s1, actions, true);
    assert.equal(usagePanel.querySelectorAll(".daily-bars .dbar-col").length, 4);

    tooltip.destroy();
  });
});

