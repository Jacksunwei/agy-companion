import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import { resetLiveOpenCodeGoModelPrices } from "../src/pricing.ts";
import type { SidecarApiOutcome } from "../src/transport.ts";
import type { AppState, UsageSummary } from "../src/types.ts";
import { parseUsageSummary } from "../src/usage_decoders.ts";
import { createUsageLoader } from "../src/usage_loader.ts";
import { FakeEvent, installFakeDom, type FakeElement } from "./fake_dom.ts";

const baseSnapshot = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);
const day0Snapshot = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_day0_offline.json", import.meta.url), "utf8"),
);
const baseUsage7d = JSON.parse(
  readFileSync(new URL("./fixtures/usage_summary_7d.json", import.meta.url), "utf8"),
);

type UsageRange = "1d" | "7d" | "30d";

function makeUsagePayload(range: UsageRange, requests: number, inputTokens = requests * 1000) {
  return {
    ...structuredClone(baseUsage7d),
    range,
    totals: {
      label: "",
      requests,
      input_tokens: inputTokens,
      cached_tokens: Math.floor(inputTokens / 2),
      output_tokens: requests * 200,
      reasoning_tokens: requests * 40,
    },
  };
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (err: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface QueuedUsageRequest {
  range: UsageRange;
  deferred: Deferred<Response>;
}

async function mountUsageApp(
  t: TestContext,
  opts: {
    autoResolveUsage?: (range: UsageRange) => Response | Promise<Response>;
    getSettingsResponse?: () => Response | Promise<Response>;
    initialNowMs?: number;
  } = {},
) {
  let nowMs = opts.initialNowMs ?? Date.UTC(2026, 4, 15, 12, 0, 0);
  t.mock.method(Date, "now", () => nowMs);

  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    env.teardown();
  });

  const origSetTimeout = env.window.setTimeout;
  const origClearTimeout = env.window.clearTimeout;
  const trackedTimers = new Map<number, { id: number; fn: () => void; delay: number }>();
  env.window.setTimeout = (fn: () => void, delay = 0): number => {
    const id = origSetTimeout(() => {
      trackedTimers.delete(id);
      fn();
    }, delay);
    trackedTimers.set(id, { id, fn, delay });
    return id;
  };
  env.window.clearTimeout = (id: number): void => {
    trackedTimers.delete(id);
    origClearTimeout(id);
  };

  const hostEvents = env.document.createElement("div");
  Object.assign(env.window, {
    location: new URL("https://example.test/?token=fake-sidecar-token"),
    addEventListener: hostEvents.addEventListener.bind(hostEvents),
  });

  const root = env.document.createElement("div");
  root.id = "app";
  env.document.body.append(root);

  const usageRequests: QueuedUsageRequest[] = [];
  const usageCalls: UsageRange[] = [];
  let settingsCalls = 0;

  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_settings") {
      settingsCalls += 1;
      if (opts.getSettingsResponse) {
        return opts.getSettingsResponse();
      }
      return Response.json(structuredClone(baseSnapshot));
    }
    if (path === "/_api/get_usage") {
      const body = JSON.parse(String(init?.body ?? "{}")) as { range: UsageRange };
      usageCalls.push(body.range);
      if (opts.autoResolveUsage) {
        return opts.autoResolveUsage(body.range);
      }
      const d = deferred<Response>();
      usageRequests.push({ range: body.range, deferred: d });
      return d.promise;
    }
    throw new Error(`Unexpected fetch path in usage_swr.test.ts: ${path}`);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  await setImmediate();

  const usagePanel = root.querySelector("#panel-usage")!;
  let usageRenders = 0;
  const origReplaceChildren = usagePanel.replaceChildren.bind(usagePanel);
  usagePanel.replaceChildren = (...items) => {
    usageRenders += 1;
    origReplaceChildren(...items);
  };

  return {
    env,
    root,
    usagePanel,
    hostEvents,
    usageRequests,
    usageCalls,
    getSettingsCalls: () => settingsCalls,
    getUsageRenders: () => usageRenders,
    resetUsageRenders: () => {
      usageRenders = 0;
    },
    advanceNow: (deltaMs: number) => {
      nowMs += deltaMs;
    },
    pendingDelays: () => [...trackedTimers.values()].map((entry) => entry.delay),
    flushTimersByDelay: (targetDelay: number): number => {
      const matching = [...trackedTimers.values()].filter((entry) => entry.delay === targetDelay);
      for (const entry of matching) {
        trackedTimers.delete(entry.id);
        origClearTimeout(entry.id);
        entry.fn();
      }
      return matching.length;
    },
    resolveNextUsage: async (range: UsageRange, response: Response) => {
      const idx = usageRequests.findIndex((r) => r.range === range);
      assert.notEqual(idx, -1, `Expected pending get_usage for ${range}`);
      const [req] = usageRequests.splice(idx, 1);
      req.deferred.resolve(response);
      await setImmediate();
      await setImmediate();
    },
  };
}

function rangeBtn(usagePanel: FakeElement, range: UsageRange): FakeElement {
  const btn = usagePanel.querySelector(`button[data-usage-ctrl="range:${range}"]`);
  assert.ok(btn, `Expected range button ${range}`);
  return btn;
}

test("warm cache hit swaps synchronously in 0ms without flash and keeps cached data if silent revalidation fails", async (t) => {
  const app = await mountUsageApp(t);

  // Open Usage tab (initial 7d load)
  app.root.querySelector("#tab-usage")!.click();
  assert.equal(app.usagePanel.textContent.includes("Loading usage history"), true);
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));
  assert.ok(app.usagePanel.textContent.includes("3 calls"));

  // Switch to 1d (cold miss -> resolves)
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  assert.ok(app.usagePanel.textContent.includes("1 call"));

  // Switch back to 7d (warm cache hit!)
  app.resetUsageRenders();
  rangeBtn(app.usagePanel, "7d").click();

  // Synchronous 0ms swap with single render and no 150ms dim timer
  assert.equal(app.getUsageRenders(), 1);
  assert.equal(rangeBtn(app.usagePanel, "7d").getAttribute("aria-pressed"), "true");
  assert.ok(app.usagePanel.textContent.includes("3 calls"));
  assert.equal(app.usagePanel.textContent.includes("Loading usage history"), false);
  assert.equal(app.pendingDelays().includes(150), false);
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);

  // Silent background revalidation fires and fails -> cached 7d data stays intact, no error card
  await app.resolveNextUsage("7d", new Response("boom", { status: 500 }));
  assert.ok(app.usagePanel.textContent.includes("3 calls"));
  assert.equal(app.usagePanel.textContent.includes("Unable to load usage history"), false);
});

test("cold miss keeps previous summary with single render, skips dim <150ms, and dims/clears >=150ms without DOM rebuild", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Cold miss 7d -> 1d completing < 150ms
  app.resetUsageRenders();
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.getUsageRenders(), 1, "cold miss must render once, not double-render");
  assert.equal(rangeBtn(app.usagePanel, "1d").getAttribute("aria-pressed"), "true");
  assert.equal(app.usagePanel.textContent.includes("Loading usage history"), false);
  assert.ok(app.usagePanel.textContent.includes("3 calls"), "previous summary remains visible");
  assert.equal(app.pendingDelays().includes(150), true);

  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  assert.equal(app.flushTimersByDelay(150), 0, "150ms dim timer must be cancelled on fast completion");
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), null);
  assert.ok(app.usagePanel.textContent.includes("1 call"));

  // Cold miss 1d -> 30d taking >= 150ms
  app.resetUsageRenders();
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.getUsageRenders(), 1);
  const heroBeforeDim = app.usagePanel.querySelector(".hero-val");
  assert.ok(heroBeforeDim);

  // Fire 150ms dim timer -> sets .is-refreshing and aria-busy="true" WITHOUT replaceChildren()
  assert.equal(app.flushTimersByDelay(150), 1);
  assert.equal(app.getUsageRenders(), 1, "dimming at 150ms must not rebuild usage DOM");
  assert.equal(app.usagePanel.querySelector(".hero-val"), heroBeforeDim);
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), true);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), "true");

  // Resolve 30d -> clears .is-refreshing & aria-busy and renders 30d
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), null);
  assert.ok(app.usagePanel.textContent.includes("8 calls"));
});

test("cold-miss error clears stale previous-range summary and allows active-pill retry", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Cold miss 7d -> 30d fails
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.flushTimersByDelay(150), 1);
  await app.resolveNextUsage("30d", new Response("db locked", { status: 500 }));

  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.textContent.includes("3 calls"), false, "stale 7d data must be cleared");
  assert.ok(app.usagePanel.textContent.includes("Unable to load usage history"));

  // Clicking active 30d pill retries when usageError && !usageLoading
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.usagePanel.textContent.includes("Loading usage history"), true);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));
  assert.ok(app.usagePanel.textContent.includes("8 calls"));
});

test("serves stale sibling cache with 0ms SWR on active totals change & snapshot request delta while companion-refresh hard-evicts", async (t) => {
  const snapshotCopy = structuredClone(baseSnapshot);
  const app = await mountUsageApp(t, {
    getSettingsResponse: () => Response.json(structuredClone(snapshotCopy)),
  });

  // Populate 7d and 1d in cache
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 23, 23_000)));
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 11, 11_000)));

  // 1) Switch to 7d (warm hit), silent revalidation returns changed totals -> marks 1d sibling stale (SWR)
  rangeBtn(app.usagePanel, "7d").click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 24, 24_000)));
  assert.ok(app.usagePanel.textContent.includes("24 calls"));

  // Switching to 1d renders stale 11 calls immediately (0ms, zero 150ms dim timer) and silently refreshes
  app.resetUsageRenders();
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.getUsageRenders(), 1);
  assert.ok(app.usagePanel.textContent.includes("11 calls"), "stale 1d should render immediately");
  assert.equal(app.pendingDelays().includes(150), false, "SWR stale hit must not schedule 150ms dim timer");
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));

  // 2) Snapshot poll sees stats.usage.requests increment -> marks sibling caches stale (SWR)
  snapshotCopy.stats.usage.requests += 1;
  app.flushTimersByDelay(10_000);
  await setImmediate();
  await setImmediate();
  // Active 1d silent refresh starts from refreshSettings
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 13, 13_000)));

  // Clicking 7d renders stale 24 calls immediately (zero 150ms dim timer) and silently refreshes
  app.resetUsageRenders();
  rangeBtn(app.usagePanel, "7d").click();
  assert.equal(app.getUsageRenders(), 1);
  assert.ok(app.usagePanel.textContent.includes("24 calls"), "stale 7d should render immediately after snapshot delta");
  assert.equal(app.pendingDelays().includes(150), false, "snapshot delta SWR must not schedule 150ms dim timer");
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 25, 25_000)));
  assert.ok(app.usagePanel.textContent.includes("25 calls"));

  // 3) companion-refresh message still hard-evicts cache
  app.hostEvents.dispatchEvent(
    Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }),
  );
  await setImmediate();
  await setImmediate();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 25, 25_000)));

  // 1d was hard-evicted by companion-refresh -> cold miss
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.pendingDelays().includes(150), true, "1d should be cold miss after companion-refresh");
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 13, 13_000)));
});

test("stale sibling preserves summary if silent background refresh fails and cold-misses on local-date rollover", async (t) => {
  const app = await mountUsageApp(t, {
    initialNowMs: new Date(2026, 4, 15, 23, 59, 30).getTime(),
  });
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 23, 23_000)));
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 11, 11_000)));

  // 7d totals delta marks 1d stale
  rangeBtn(app.usagePanel, "7d").click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 24, 24_000)));

  // Switch to stale 1d -> renders immediately without dim timer; silent revalidation fails -> summary kept, no error card
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.pendingDelays().includes(150), false);
  assert.ok(app.usagePanel.textContent.includes("11 calls"));
  await app.resolveNextUsage("1d", new Response("boom", { status: 500 }));
  assert.ok(app.usagePanel.textContent.includes("11 calls"), "stale summary must remain visible on failed silent refresh");
  assert.equal(app.usagePanel.textContent.includes("Unable to load usage history"), false);

  // Switch back to 7d (mark 1d stale again via delta), then roll past local midnight within 60s TTL
  rangeBtn(app.usagePanel, "7d").click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 25, 25_000)));
  app.advanceNow(35_000); // 23:59:30 -> 00:00:05 next local day (< 60_000ms TTL)
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.pendingDelays().includes(150), true, "local-date rollover must force cold miss even when stale: true");
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 12, 12_000)));
});

test("401 session_expired clears usage cache and blocks stale reuse and usage fetches", async (t) => {
  let force401 = false;
  const app = await mountUsageApp(t, {
    getSettingsResponse: () =>
      force401
        ? new Response("unauthorized", { status: 401 })
        : Response.json(structuredClone(baseSnapshot)),
  });
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 13, 13_000)));
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 9, 9000)));
  rangeBtn(app.usagePanel, "7d").click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 13, 13_000)));

  // Expire session on 10s poll
  force401 = true;
  app.flushTimersByDelay(10_000);
  await setImmediate();
  await setImmediate();

  const callsBefore = app.usageCalls.length;
  // Clicking cached sibling 1d must NOT reuse stale cache or trigger get_usage
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.usageCalls.length, callsBefore, "session_expired must block get_usage on range switch");
  assert.equal(rangeBtn(app.usagePanel, "7d").getAttribute("aria-pressed"), "true");
  assert.equal(app.usagePanel.textContent.includes("9 calls"), false, "session_expired must clear/block sibling cache reuse");

  // Switching away and back to Usage must NOT reuse cache or trigger get_usage
  app.root.querySelector("#tab-monitor")!.click();
  app.root.querySelector("#tab-usage")!.click();
  assert.equal(app.usageCalls.length, callsBefore, "session_expired must block get_usage on tab re-entry");
});

test("Guardrail 5: poll skips while usageLoading, minCacheEpoch/rangeEpoch prevent stale cache writes, and dim timer cancels on hit/tab/401/pagehide", async (t) => {
  const snapshotCopy = structuredClone(baseSnapshot);
  let force401Settings = false;
  const app = await mountUsageApp(t, {
    getSettingsResponse: () => {
      if (force401Settings) {
        return new Response("unauthorized", { status: 401 });
      }
      return Response.json(structuredClone(snapshotCopy));
    },
  });

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Start cold miss to 30d
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.usageRequests.filter((r) => r.range === "30d").length, 1);

  // 10s poll fires while usageLoading is true -> applySnapshot sees request delta (bumps minCacheEpoch),
  // AND refreshSettings MUST NOT start a duplicate loadUsage call while usageLoading is true.
  snapshotCopy.stats.usage.requests += 1;
  const callsBeforePoll = app.usageCalls.length;
  app.flushTimersByDelay(10_000);
  await setImmediate();
  await setImmediate();
  assert.equal(app.usageCalls.length, callsBeforePoll, "refreshSettings must skip loadUsage while usageLoading is true");

  // In-flight 30d cold miss resolves -> clears usageLoading, does NOT write stale data into usageCache due to minCacheEpoch
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));
  // Switching to 1d and back to 30d proves 30d was NOT cached from the stale pre-invalidation fetch
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.pendingDelays().includes(150), true, "30d must remain uncached due to minCacheEpoch");

  // Warm hit cancels pending 150ms dim timer from 30d cold miss
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.flushTimersByDelay(150), 0, "warm hit must cancel pending 150ms dim timer");
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));

  // Out-of-order same-range requests: rangeEpoch prevents stale earlier 30d from overwriting fresher 30d
  app.advanceNow(70_000);
  rangeBtn(app.usagePanel, "30d").click(); // starts 30d #2 (stale-to-be)
  rangeBtn(app.usagePanel, "1d").click(); // cold miss after TTL
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  rangeBtn(app.usagePanel, "30d").click(); // starts 30d #3 (fresher)
  assert.equal(app.usageRequests.filter((r) => r.range === "30d").length, 3);
  // Resolve #1 (stale pre-invalidation), then #3 (fresher), then #2 (stale-to-be, out of order)
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 77, 77000)));
  assert.equal(app.usageRequests.filter((r) => r.range === "30d").length, 2);
  // Resolve #2 (older rangeEpoch) vs #3 (newest rangeEpoch): resolve newest (#3) first by taking index 1
  const pending30d = app.usageRequests.filter((r) => r.range === "30d");
  const req2 = pending30d[0];
  const req3 = pending30d[1];
  app.usageRequests.splice(app.usageRequests.indexOf(req3), 1);
  req3.deferred.resolve(Response.json(makeUsagePayload("30d", 8, 9000)));
  await setImmediate();
  await setImmediate();
  assert.ok(app.usagePanel.textContent.includes("8 calls"));
  app.usageRequests.splice(app.usageRequests.indexOf(req2), 1);
  req2.deferred.resolve(Response.json(makeUsagePayload("30d", 99, 99000)));
  await setImmediate();
  await setImmediate();
  assert.ok(app.usagePanel.textContent.includes("8 calls"), "stale out-of-order 30d must not clobber UI");
  // Re-click 1d then 30d (warm hit) to confirm usageCache['30d'] still holds 8 calls, not 99 calls
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  rangeBtn(app.usagePanel, "30d").click();
  assert.ok(app.usagePanel.textContent.includes("8 calls"), "usageRangeEpochs must block out-of-order cache overwrite");
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));

  // Tab switch away from usage cancels 150ms dim timer & clears .is-refreshing
  app.advanceNow(70_000);
  rangeBtn(app.usagePanel, "30d").click(); // same active pill -> no-op, click 1d for cold miss
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.flushTimersByDelay(150), 1);
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), true);
  app.root.querySelector("#tab-settings")!.click();
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), null);
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));

  // Switch back to usage, invalidate via companion-refresh so next switch is cold miss
  app.hostEvents.dispatchEvent(
    Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }),
  );
  await setImmediate();
  await setImmediate();
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));

  // 401 session expiration cancels 150ms dim timer
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.flushTimersByDelay(150), 1);
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), true);
  force401Settings = true;
  app.flushTimersByDelay(10_000);
  await setImmediate();
  await setImmediate();
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), null);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));
});

test("Guardrail 5: pagehide cancels pending 150ms dim timer and clears active refreshing state", async (t) => {
  const app = await mountUsageApp(t);
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Pending 150ms timer cancelled by pagehide
  rangeBtn(app.usagePanel, "1d").click();
  assert.equal(app.pendingDelays().includes(150), true);
  app.hostEvents.dispatchEvent(Object.assign(new FakeEvent("pagehide"), { persisted: true }));
  assert.equal(app.flushTimersByDelay(150), 0, "persisted pagehide must cancel pending 150ms dim timer");
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));

  // Active .is-refreshing cleared and destroyed pagehide ignores late response
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.flushTimersByDelay(150), 1);
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), true);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), "true");
  app.hostEvents.dispatchEvent(Object.assign(new FakeEvent("pagehide"), { persisted: false }));
  assert.equal(app.usagePanel.classList.contains("is-refreshing"), false);
  assert.equal(app.usagePanel.getAttribute("aria-busy"), null);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 8, 9000)));
});

test("Probe 2a-race: older slow 30d resolving after fresher 1d must not bypass monotonicity via completion timestamp", async (t) => {
  const app = await mountUsageApp(t);

  // 1. Initial 7d loads (requests: 3) at t = 0
  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));
  assert.ok(app.usagePanel.textContent.includes("3 calls"));

  // 2. t = 1000: click 30d (cold miss, slow query left pending)
  app.advanceNow(1000);
  rangeBtn(app.usagePanel, "30d").click();

  // 3. t = 2000: click 1d (cold miss, no prevCached) -> resolves with requests: 10
  app.advanceNow(1000);
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 10, 10_000)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // 4. t = 5000: older slow 30d resolves with stale requests: 3
  app.advanceNow(3000);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 3, 3500)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // 5. t = 6000: click 30d -> must NOT warm-hit stale 3 calls; must cold-miss instead
  app.advanceNow(1000);
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(
    app.usagePanel.textContent.includes("3 calls"),
    false,
    "30d must not warm-hit stale 3 calls when fresher 1d already cached 10 calls",
  );
  assert.equal(app.pendingDelays().includes(150), true, "30d should trigger a fresh cold miss");
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));
});

test("Probe 2a-race same-millisecond tie-breaking: 30d dispatched before 1d at same Date.now() resolves after 1d with stale totals", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Both 30d and 1d dispatched at exact same Date.now() (t = 1000)
  app.advanceNow(1000);
  rangeBtn(app.usagePanel, "30d").click();
  rangeBtn(app.usagePanel, "1d").click();

  // 1d resolves with 10 calls, then older 30d resolves at t = 4000 with stale 3 calls
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 10, 10_000)));
  app.advanceNow(3000);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 3, 3500)));

  // Clicking 30d must cold-miss instead of serving stale 3 calls
  app.advanceNow(1000);
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(app.usagePanel.textContent.includes("3 calls"), false);
  assert.equal(app.pendingDelays().includes(150), true);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));
});

test("in-flight loadUsage spanning local midnight stores dispatch localDate and does not serve stale pre-midnight data on next switch", async (t) => {
  const app = await mountUsageApp(t, {
    initialNowMs: new Date(2026, 4, 15, 23, 59, 58).getTime(),
  });

  // Dispatch 7d before local midnight (2026-05-15)
  app.root.querySelector("#tab-usage")!.click();
  // Response arrives after local midnight (2026-05-16)
  app.advanceNow(5_000);
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Switch to 1d on 2026-05-16 and back to 7d -> 7d must cold-miss because its request started on 2026-05-15
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 1, 1000)));
  rangeBtn(app.usagePanel, "7d").click();
  assert.equal(app.pendingDelays().includes(150), true);
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 1, 1000)));
});

test("Probe B2-variant1: silent 30d delta must not wipe fresher 1d cache entry", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  rangeBtn(app.usagePanel, "30d").click();
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 3, 3500)));
  assert.ok(app.usagePanel.textContent.includes("3 calls"));

  // Switch Monitor -> Usage to trigger silent 30d revalidation
  app.root.querySelector("#tab-monitor")!.click();
  app.root.querySelector("#tab-usage")!.click();

  // While silent 30d is in flight, user clicks uncached 1d and observes 10 calls
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 10, 10_000)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // Slow silent 30d resolves with 4 calls (!== prevCached 3 calls)
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 4, 4000)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // Clicking 30d must cold-miss rather than warm-hitting stale 4 calls
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(
    app.usagePanel.textContent.includes("4 calls"),
    false,
    "30d must not warm-hit stale 4 calls after fresher 1d cached 10 calls",
  );
  assert.equal(app.pendingDelays().includes(150), true);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));
});

test("Probe B2-variant2: expired 30d prevCached delta must not wipe fresher 1d cache entry", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));
  rangeBtn(app.usagePanel, "30d").click();
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 3, 3500)));

  // Expire cache (> 60_000ms) so 30d remains only as expired prevCached, reload 7d
  app.advanceNow(65_000);
  rangeBtn(app.usagePanel, "7d").click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));

  // Cold-miss expired 30d, then cold-miss uncached 1d (resolves 10 calls)
  rangeBtn(app.usagePanel, "30d").click();
  rangeBtn(app.usagePanel, "1d").click();
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 10, 10_000)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // Slow 30d resolves with 4 calls (!== expired prevCached 3 calls)
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 4, 4000)));

  // Clicking 30d must cold-miss rather than warm-hitting stale 4 calls
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(
    app.usagePanel.textContent.includes("4 calls"),
    false,
    "30d must not warm-hit stale 4 calls after expired prevCached delta",
  );
  assert.equal(app.pendingDelays().includes(150), true);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));
});

test("Probe B2-variant3: older 30d resolving first with delta must not block newer in-flight 1d from caching", async (t) => {
  const app = await mountUsageApp(t);

  app.root.querySelector("#tab-usage")!.click();
  await app.resolveNextUsage("7d", Response.json(makeUsagePayload("7d", 3, 3500)));
  rangeBtn(app.usagePanel, "30d").click();
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 3, 3500)));

  // Re-enter Usage tab -> silent 30d in flight, then click 1d while 30d is in flight
  app.root.querySelector("#tab-monitor")!.click();
  app.root.querySelector("#tab-usage")!.click();
  rangeBtn(app.usagePanel, "1d").click();

  // Older 30d resolves FIRST with 4 calls (!== prevCached 3 calls)
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 4, 4000)));

  // Newer 1d resolves SECOND with 10 calls -> must still be cached
  await app.resolveNextUsage("1d", Response.json(makeUsagePayload("1d", 10, 10_000)));
  assert.ok(app.usagePanel.textContent.includes("10 calls"));

  // Clicking 30d must cold-miss rather than warm-hitting stale 4 calls
  rangeBtn(app.usagePanel, "30d").click();
  assert.equal(
    app.usagePanel.textContent.includes("4 calls"),
    false,
    "30d must not warm-hit stale 4 calls when newer 1d resolved second with 10 calls",
  );
  assert.equal(app.pendingDelays().includes(150), true);
  await app.resolveNextUsage("30d", Response.json(makeUsagePayload("30d", 12, 12_000)));
  assert.ok(app.usagePanel.textContent.includes("12 calls"));
});

test("mountApp honors explicit { root: null } and ignores late in-flight get_settings after destroy and DOM teardown", async (t) => {
  let currentPending: ReturnType<typeof Promise.withResolvers<Response>> | null = null;
  let settingsCalls = 0;
  t.mock.method(globalThis, "fetch", async (path: string) => {
    assert.equal(path, "/_api/get_settings");
    settingsCalls += 1;
    assert.ok(currentPending);
    return currentPending.promise;
  });

  for (const [idx, outcome] of (["resolve-200", "resolve-401", "reject"] as const).entries()) {
    const env = installFakeDom();
    let tornDown = false;
    t.after(() => {
      if (!tornDown) env.teardown();
    });
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const appRoot = env.document.createElement("div");
    appRoot.id = "app";
    env.document.body.append(appRoot);

    const nullMount = mountApp({ root: null });
    nullMount?.destroy();
    assert.equal(nullMount, null);

    currentPending = Promise.withResolvers<Response>();
    const mounted = mountApp();
    assert.ok(mounted);
    assert.equal(settingsCalls, idx + 1);

    mounted.destroy();
    env.teardown();
    tornDown = true;

    if (outcome === "resolve-200") {
      currentPending.resolve(Response.json(structuredClone(baseSnapshot)));
    } else if (outcome === "resolve-401") {
      currentPending.resolve(new Response("unauthorized", { status: 401 }));
    } else {
      currentPending.reject(new TypeError("Failed to fetch"));
    }
    await setImmediate();
    await setImmediate();
  }
});

test("companion-refresh arriving while state.refreshing is true queues one follow-up get_settings refresh", async (t) => {
  const inFlightPoll = Promise.withResolvers<Response>();
  let settingsCalls = 0;
  let followUpResolved = false;

  const app = await mountUsageApp(t, {
    getSettingsResponse: () => {
      settingsCalls += 1;
      if (settingsCalls === 1) {
        return Response.json(structuredClone(baseSnapshot));
      }
      if (settingsCalls === 2) {
        return inFlightPoll.promise;
      }
      followUpResolved = true;
      const refreshed = structuredClone(baseSnapshot);
      refreshed.proxy_rss_bytes = 42 * 1024 * 1024;
      return Response.json(refreshed);
    },
  });

  assert.equal(settingsCalls, 1);

  // Trigger 10s background poll so state.refreshing is true
  assert.equal(app.flushTimersByDelay(10_000), 1);
  assert.equal(settingsCalls, 2);

  // companion-refresh arrives while poll #2 is in flight -> queued instead of dropped
  app.hostEvents.dispatchEvent(
    Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }),
  );
  assert.equal(settingsCalls, 2, "must not start overlapping get_settings while refreshing");

  // Poll #2 settles -> queued companion-refresh runs exactly once
  inFlightPoll.resolve(Response.json(structuredClone(baseSnapshot)));
  await setImmediate();
  await setImmediate();

  assert.equal(settingsCalls, 3);
  assert.equal(followUpResolved, true);
  assert.ok(app.root.querySelector(".footer-ram")?.textContent.includes("42 MB RAM"));
});

test("Gemini handleTestConnection uses pendingFeedback identity so concurrent Clear feedback is not overwritten", async (t) => {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    env.teardown();
  });
  const hostEvents = env.document.createElement("div");
  Object.assign(env.window, {
    location: new URL("https://example.test/?token=fake-sidecar-token"),
    addEventListener: hostEvents.addEventListener.bind(hostEvents),
  });
  const root = env.document.createElement("div");
  root.id = "app";
  env.document.body.append(root);

  const testCall = Promise.withResolvers<Response>();
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_opencode_go") {
      return Response.json({
        api_key_configured: false,
        api_key_hint: null,
        enabled_models: [],
        supported_models: [],
      });
    }
    if (path === "/_api/get_settings") {
      return Response.json(structuredClone(baseSnapshot));
    }
    if (path === "/_api/test_connection") {
      return testCall.promise;
    }
    if (path === "/_api/save_settings") {
      const body = JSON.parse(String(init?.body ?? "{}"));
      assert.equal(body.providers?.gemini?.api_key, "clear");
      const cleared = structuredClone(baseSnapshot);
      cleared.config.providers.gemini.api_key_configured = false;
      cleared.config.providers.gemini.api_key_hint = null;
      return Response.json(cleared);
    }
    throw new Error(`unexpected call ${path}`);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  await setImmediate();

  root.querySelector("#tab-settings")!.click();
  const card = root.querySelector('[data-provider="gemini"]')!;
  const button = (label: string) =>
    card.querySelectorAll("button").find((node) => node.textContent === label)!;

  // Start Gemini Test and keep it in flight
  button("Test").click();
  assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Testing connection\u2026");

  // Clear Gemini key while test_connection is still pending -> sets "Key cleared"
  button("Clear").click();
  button("Confirm clear").click();
  await setImmediate();
  await setImmediate();
  assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Key cleared");

  // Stale test_connection resolves afterwards -> must NOT overwrite "Key cleared"
  testCall.resolve(Response.json({ ok: true, message: "Connected to Google AI Studio" }));
  await setImmediate();
  await setImmediate();
  assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Key cleared");
});

test("OpenCode Go controls recover enabled state after save_opencode_go settles following mid-flight updateSettingsViews()", async (t) => {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    env.teardown();
  });
  const hostEvents = env.document.createElement("div");
  Object.assign(env.window, {
    location: new URL("https://example.test/?token=fake-sidecar-token"),
    addEventListener: hostEvents.addEventListener.bind(hostEvents),
  });
  const root = env.document.createElement("div");
  root.id = "app";
  env.document.body.append(root);

  const saveOpenCodeGoCall = Promise.withResolvers<Response>();
  let testOpenCodeGoCalls = 0;
  const ocgoStatus = (enabledModels: string[]) => ({
    api_key_configured: true,
    api_key_hint: "sk-o...1234",
    enabled_models: enabledModels,
    supported_models: [
      { id: "glm-5.4", display_name: "GLM 5.4" },
      { id: "kimi-k3.1-pro", display_name: "Kimi K3.1 Pro" },
    ],
    ls_catalog_refreshed: false,
  });

  t.mock.method(globalThis, "fetch", async (path: string) => {
    if (path === "/_api/get_settings") {
      return Response.json(structuredClone(baseSnapshot));
    }
    if (path === "/_api/get_opencode_go") {
      return Response.json(ocgoStatus(["glm-5.4"]));
    }
    if (path === "/_api/test_opencode_go") {
      testOpenCodeGoCalls += 1;
      return Response.json({ ok: true, message: "Connected", usage: null });
    }
    if (path === "/_api/save_opencode_go") {
      return saveOpenCodeGoCall.promise;
    }
    throw new Error(`unexpected call ${path}`);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  await setImmediate();

  root.querySelector("#tab-settings")!.click();
  await setImmediate();

  const ocgoCard = root.querySelector('[data-provider="opencode-go"]')!;
  const ocgoTestBtn = () =>
    ocgoCard.querySelectorAll("button").find((node) => node.textContent === "Test")!;
  const ocgoChips = () => ocgoCard.querySelectorAll(".m-chip");

  assert.equal(ocgoTestBtn().disabled, false);
  assert.equal(ocgoChips()[1]!.disabled, false);

  // Start OpenCode Go model toggle (save_opencode_go remains pending)
  ocgoChips()[1]!.click();
  assert.equal(ocgoTestBtn().disabled, true);
  assert.equal(ocgoChips()[1]!.disabled, true);

  // Trigger companion-refresh while save_opencode_go is still in flight -> calls updateSettingsViews() -> openCodeGoCard.update(isWriteInFlight(state))
  hostEvents.dispatchEvent(
    Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }),
  );
  await setImmediate();
  await setImmediate();
  assert.equal(ocgoTestBtn().disabled, true);

  // Resolve save_opencode_go -> OpenCode Go controls must re-enable and remain responsive
  saveOpenCodeGoCall.resolve(Response.json(ocgoStatus(["glm-5.4", "kimi-k3.1-pro"])));
  await setImmediate();
  await setImmediate();

  assert.equal(ocgoTestBtn().disabled, false, "OpenCode Go Test button must not stay latched disabled");
  assert.equal(ocgoChips()[1]!.disabled, false, "OpenCode Go model chips must not stay latched disabled");

  const testsBeforeClick = testOpenCodeGoCalls;
  ocgoTestBtn().click();
  await setImmediate();
  await setImmediate();
  assert.equal(testOpenCodeGoCalls, testsBeforeClick + 1, "OpenCode Go Test button must remain clickable");
});

for (const provider of ["gemini", "ollama"] as const) {
  test(`C3: ${provider} Clear after Replace wipes secret draft & DOM input, while Day-0 unconfigured typing survives 10s polls`, async (t) => {
    const env = installFakeDom();
    let mounted: ReturnType<typeof mountApp> = null;
    t.after(() => {
      mounted?.destroy();
      env.teardown();
    });
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const root = env.document.createElement("div");
    root.id = "app";
    env.document.body.append(root);

    let configured = true;
    let saveCalls = 0;
    const makeSnap = (isConfigured: boolean) => {
      const snap = structuredClone(baseSnapshot);
      snap.config.providers[provider].api_key_configured = isConfigured;
      snap.config.providers[provider].api_key_hint = isConfigured ? `${provider}...1234` : null;
      return snap;
    };

    t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
      if (path === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      if (path === "/_api/get_settings") {
        return Response.json(makeSnap(configured));
      }
      if (path === "/_api/save_settings") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        saveCalls += 1;
        assert.equal(body.providers?.[provider]?.api_key, "clear");
        configured = false;
        return Response.json(makeSnap(false));
      }
      throw new Error(`unexpected call ${path}`);
    });

    mounted = mountApp();
    assert.ok(mounted);
    await setImmediate();
    await setImmediate();

    root.querySelector("#tab-settings")!.click();
    const card = root.querySelector(`[data-provider="${provider}"]`)!;
    const button = (label: string) =>
      card.querySelectorAll("button").find((node) => node.textContent === label)!;
    const input = () => card.querySelector(`#${provider}-api-key`)!;

    // 1. Open Replace, type secret draft, then click Clear -> Confirm clear
    button("Replace").click();
    input().value = `${provider}-unsubmitted-draft-1234`;
    input().dispatchEvent(new FakeEvent("input", { bubbles: true }));

    button("Clear").click();
    assert.equal(input().value, "", `opening ${provider} Clear confirmation must wipe DOM input`);

    button("Confirm clear").click();
    await setImmediate();
    await setImmediate();

    assert.equal(saveCalls, 1);
    assert.equal(input().value, "", `C3: ${provider} unsubmitted draft must not reappear when unconfigured`);
    button("Save").click();
    await setImmediate();
    assert.equal(saveCalls, 1, `C3: ${provider} draft must also be cleared so Save cannot submit stale draft`);

    // 2. Day-0 unconfigured typing survives 10s get_settings polls
    const day0Draft = `${provider}-day0-typing-5678`;
    input().value = day0Draft;
    input().dispatchEvent(new FakeEvent("input", { bubbles: true }));
    env.flushTimers();
    await setImmediate();
    await setImmediate();
    assert.equal(
      input().value,
      day0Draft,
      `${provider} Day-0 unconfigured draft must survive 10s get_settings polls`,
    );
  });
}

test("mountApp ignores late in-flight save_opencode_go and test_opencode_go settlements after destroy and DOM teardown", async (t) => {
  let fetchHandler: (path: string) => Promise<Response> = async (path) => {
    throw new Error(`unexpected call ${path}`);
  };
  t.mock.method(globalThis, "fetch", async (path: string) => fetchHandler(path));

  for (const op of ["save_opencode_go", "test_opencode_go"] as const) {
    const env = installFakeDom();
    let tornDown = false;
    t.after(() => {
      if (!tornDown) env.teardown();
    });
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const root = env.document.createElement("div");
    root.id = "app";
    env.document.body.append(root);

    let holdOp = false;
    const pendingOp = Promise.withResolvers<Response>();
    const ocgoStatus = (enabledModels: string[]) => ({
      api_key_configured: true,
      api_key_hint: "sk-o...1234",
      enabled_models: enabledModels,
      supported_models: [
        { id: "glm-5.4", display_name: "GLM 5.4" },
        { id: "kimi-k3.1-pro", display_name: "Kimi K3.1 Pro" },
      ],
      ls_catalog_refreshed: false,
    });

    fetchHandler = async (path: string) => {
      if (path === "/_api/get_settings") {
        return Response.json(structuredClone(baseSnapshot));
      }
      if (path === "/_api/get_opencode_go") {
        return Response.json(ocgoStatus(["glm-5.4"]));
      }
      if (path === "/_api/test_opencode_go") {
        if (holdOp && op === "test_opencode_go") {
          return pendingOp.promise;
        }
        return Response.json({ ok: true, message: "Connected", usage: null });
      }
      if (path === "/_api/save_opencode_go") {
        if (holdOp && op === "save_opencode_go") {
          return pendingOp.promise;
        }
        return Response.json(ocgoStatus(["glm-5.4", "kimi-k3.1-pro"]));
      }
      throw new Error(`unexpected call ${path}`);
    };

    const mounted = mountApp();
    assert.ok(mounted);
    await setImmediate();
    await setImmediate();

    root.querySelector("#tab-settings")!.click();
    await setImmediate();
    const ocgoCard = root.querySelector('[data-provider="opencode-go"]')!;

    holdOp = true;
    if (op === "save_opencode_go") {
      ocgoCard.querySelectorAll(".m-chip")[1]!.click();
    } else {
      ocgoCard.querySelectorAll("button").find((node) => node.textContent === "Test")!.click();
    }

    mounted.destroy();
    env.teardown();
    tornDown = true;

    pendingOp.resolve(
      Response.json(
        op === "save_opencode_go"
          ? ocgoStatus(["glm-5.4", "kimi-k3.1-pro"])
          : { ok: true, message: "Connected", usage: null },
      ),
    );
    await setImmediate();
    await setImmediate();
  }
});

test("initial OpenCode Go hydration routes settings -> monitor without pinning tabPinnedByUser and repaints Monitor on live price arrival", async (t) => {
  let fetchHandler: (path: string) => Promise<Response> = async (path) => {
    throw new Error(`unexpected call ${path}`);
  };
  t.mock.method(globalThis, "fetch", async (path: string) => fetchHandler(path));

  for (const [sessionModel, userClickedSettingsFirst] of [
    ["ocgo-future-ocgo-live", false],
    ["ocgo-future-ocgo-live", true],
    ["future-ocgo-live", false],
  ] as const) {
    const env = installFakeDom();
    let tornDown = false;
    let mounted: ReturnType<typeof mountApp> = null;
    try {
      const hostEvents = env.document.createElement("div");
      Object.assign(env.window, {
        location: new URL("https://example.test/?token=fake-sidecar-token"),
        addEventListener: hostEvents.addEventListener.bind(hostEvents),
      });
      const root = env.document.createElement("div");
      root.id = "app";
      env.document.body.append(root);

      const ocgoCall = Promise.withResolvers<Response>();
      const snap = structuredClone(day0Snapshot);
      snap.proxy.reachable = true;
      snap.session_usage = {
        scope: {
          conversation_id: "conv-ocgo-live",
          root_conversation_id: "conv-ocgo-live",
          is_subagent: false,
          conversation_count: 1,
        },
        totals: {
          requests: 1,
          input: 1_000_000,
          cached: 0,
          output: 100_000,
          reasoning: 0,
          cache_hit_ratio: 0,
        },
        by_model: [
          {
            provider: "opencode-go",
            source: "proxy",
            model: sessionModel,
            model_display_name: "Future Ocgo Live",
            requests: 1,
            input_tokens: 1_000_000,
            cached_tokens: 0,
            output_tokens: 100_000,
            reasoning_tokens: 0,
            total_latency_ms: 120,
          },
        ],
        generated_at_utc: "2026-05-15T12:00:00Z",
      };

      fetchHandler = async (path: string) => {
        if (path === "/_api/get_settings") {
          return Response.json(structuredClone(snap));
        }
        if (path === "/_api/get_opencode_go") {
          return ocgoCall.promise;
        }
        if (path === "/_api/test_opencode_go") {
          return Response.json({ ok: true, message: "Connected", usage: null });
        }
        throw new Error(`unexpected call ${path}`);
      };

      mounted = mountApp();
      assert.ok(mounted);
      await setImmediate();
      await setImmediate();

      // Initially get_settings has no configured BYOM provider -> lands on settings
      assert.equal(root.querySelector("#tab-settings")!.getAttribute("aria-selected"), "true");
      if (userClickedSettingsFirst) {
        root.querySelector("#tab-settings")!.click();
      }

      // get_opencode_go resolves with api_key_configured: true and live pricing for future-ocgo-live
      ocgoCall.resolve(
        Response.json({
          api_key_configured: true,
          api_key_hint: "sk-o...1234",
          enabled_models: ["future-ocgo-live"],
          supported_models: [
            {
              id: "future-ocgo-live",
              display_name: "Future Ocgo Live",
              context_window: 512_000,
              input_per_m: 2.0,
              cached_per_m: 0.2,
              output_per_m: 8.0,
            },
          ],
          ls_catalog_refreshed: false,
        }),
      );
      await setImmediate();
      await setImmediate();

      if (userClickedSettingsFirst) {
        assert.equal(
          root.querySelector("#tab-settings")!.getAttribute("aria-selected"),
          "true",
          "explicit user click on #tab-settings must keep tabPinnedByUser=true",
        );
      } else {
        assert.equal(
          root.querySelector("#tab-monitor")!.getAttribute("aria-selected"),
          "true",
          "initial OpenCode Go hydration must auto-route settings -> monitor",
        );
        // Monitor must repaint with newly arrived live OpenCode Go USD pricing ($2.00 + $0.80 = $2.80)
        assert.ok(
          root.querySelector("#panel-monitor")!.textContent.includes("Future Ocgo Live"),
          `Monitor must render Future Ocgo Live label for ${sessionModel}`,
        );
        assert.ok(
          root.querySelector("#panel-monitor")!.textContent.includes("$2.80"),
          `Monitor must repaint with live OpenCode Go pricing for ${sessionModel}`,
        );
      }
    } finally {
      mounted?.destroy();
      resetLiveOpenCodeGoModelPrices();
      if (!tornDown) {
        env.teardown();
        tornDown = true;
      }
    }
  }
});

test("UsageLoader.destroy() skips post-destroy state/cache mutations and renderActiveTab on late resolve or reject", async (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  const makeLoaderState = (): AppState => {
    const snapshot = parseSettingsSnapshot(structuredClone(baseSnapshot));
    assert.ok(snapshot);
    return {
      connected: true,
      standalone: false,
      hydratedFromInitialResult: true,
      initialTabApplied: true,
      tabPinnedByUser: false,
      activeTab: "usage",
      snapshot,
      snapshotEpoch: 1,
      loadError: null,
      refreshing: false,
      saving: false,
      testing: false,
      clearing: false,
      updatingIntegration: false,
      reopenBusy: false,
      unhealthyStreak: 0,
      apiKeyDraft: "",
      geminiKeyEditOpen: false,
      clearConfirmOpen: false,
      disableProxyConfirmOpen: false,
      advOpen: false,
      keyFeedback: null,
      modelFeedback: null,
      advFeedback: null,
      catalogRefreshReminder: null,
      codexBusy: false,
      codexTesting: false,
      codexAuthorizeUrl: null,
      codexManualFallbackOpen: false,
      codexManualInputDraft: "",
      codexSignOutConfirmOpen: false,
      codexFeedback: null,
      codexModelFeedback: null,
      ollamaApiKeyDraft: "",
      ollamaKeyEditOpen: false,
      ollamaClearConfirmOpen: false,
      ollamaSaving: false,
      ollamaTesting: false,
      ollamaClearing: false,
      ollamaKeyFeedback: null,
      ollamaModelFeedback: null,
      openrouterApiKeyDraft: "",
      openrouterKeyEditOpen: false,
      openrouterClearConfirmOpen: false,
      openrouterSaving: false,
      openrouterTesting: false,
      openrouterClearing: false,
      openrouterKeyFeedback: null,
      openrouterModelFeedback: null,
      openrouterKeyStatus: null,
      openrouterKeyStaleError: null,
      openrouterCatalog: null,
      openrouterCatalogTotalCount: 0,
      openrouterCatalogCodingReadyCount: 0,
      openrouterCatalogLoading: false,
      openrouterCatalogError: null,
      openrouterCatalogNote: null,
      openrouterZdrFetched: false,
      openrouterZdrError: null,
      openrouterZdrSaving: false,
      opencodeGoBusy: false,
      openCodeGoConfigured: false,
      usageRange: "7d",
      usageUnit: "usd",
      usageGroup: "model",
      usageSummary: null,
      usageLoading: false,
      usageError: null,
      usageEpoch: 0,
      toastMessage: null,
    };
  };

  // Case 1: destroy() while callGetUsage is pending -> late resolve must NOT mutate state or call renderActiveTab
  {
    const usagePanel = env.document.createElement("div");
    const state = makeLoaderState();
    const pending = Promise.withResolvers<SidecarApiOutcome<UsageSummary>>();
    let renderCalls = 0;

    const loader = createUsageLoader({
      state,
      usagePanel: usagePanel as unknown as HTMLElement,
      isDestroyed: () => false,
      callGetUsage: () => pending.promise,
      renderActiveTab: () => {
        renderCalls += 1;
      },
    });

    const loadPromise = loader.load("7d", false);
    assert.equal(state.usageLoading, true);
    renderCalls = 0;

    loader.destroy();

    const summary = parseUsageSummary(makeUsagePayload("7d", 7, 7000));
    assert.ok(summary);
    pending.resolve({ ok: true, data: summary });
    await loadPromise;

    assert.equal(renderCalls, 0, "renderActiveTab must not be called after loader.destroy()");
    assert.equal(state.usageSummary, null, "state.usageSummary must not mutate after loader.destroy()");
    assert.equal(state.usageLoading, true, "state.usageLoading must not mutate after loader.destroy()");
  }

  // Case 2: destroy() while callGetUsage is pending -> late rejection must settle cleanly without rejecting load()
  {
    const usagePanel = env.document.createElement("div");
    const state = makeLoaderState();
    const pending = Promise.withResolvers<SidecarApiOutcome<UsageSummary>>();
    let renderCalls = 0;

    const loader = createUsageLoader({
      state,
      usagePanel: usagePanel as unknown as HTMLElement,
      isDestroyed: () => false,
      callGetUsage: () => pending.promise,
      renderActiveTab: () => {
        renderCalls += 1;
      },
    });

    const loadPromise = loader.load("7d", false);
    renderCalls = 0;
    loader.destroy();

    pending.reject(new Error("transport aborted"));
    await loadPromise;
    assert.equal(renderCalls, 0, "renderActiveTab must not be called after rejected fetch post-destroy");
    assert.equal(state.usageError, null, "state.usageError must not mutate after loader.destroy()");
  }
});
