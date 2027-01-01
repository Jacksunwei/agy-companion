import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createAntigravityCard } from "../src/antigravity_quota.ts";
import { buildQuotaRow, createCodexLimitsView, createOllamaLimitsView } from "../src/codex_limits.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import {
  createSettingsHarness,
  loadActiveSnapshot,
  loadFixture,
  loadOfflineSnapshot,
  makeState,
} from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("Quota views & Antigravity subscription", () => {
  const makeHarness = () => createSettingsHarness(env);

  describe("Codex usage limits", () => {
    const now = new Date(2026, 3, 6, 12, 0).getTime();
    const today = new Date(2026, 3, 6, 20, 20);
    const wednesday = new Date(2026, 3, 8, 9, 0);
    const timeLabel = (date: Date) =>
      date.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
    const window = (used_percent: unknown, reset?: Date | null, observed_at_ms = now) => ({
      used_percent,
      resets_at: reset ? reset.getTime() / 1000 : reset,
      observed_at_ms,
    });
    const snapshotFor = (limits?: unknown, authenticated = true, pending = false) => {
      const base = loadActiveSnapshot();
      const snapshot = parseSettingsSnapshot({
        ...base,
        codex_usage_limits: limits,
        codex_login_pending: pending,
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: { ...base.config.providers.codex, authenticated },
          },
        },
      });
      assert.ok(snapshot, "optional usage limits must not invalidate Settings");
      return snapshot;
    };

    it("shows 2-column fill-meter tiles with compact reset times and instant hover/focus popovers", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      view.update(makeState({
        snapshot: snapshotFor({ five_hour: window(26, today), weekly: window(80, wednesday) }),
      }));
      const card = root.querySelector('[data-provider="codex"]')!;
      const limits = card.querySelector('section[aria-labelledby="codex-limits-title"]')!;
      assert.ok(limits && !limits.hidden);
      assert.deepEqual(card.querySelectorAll("h4").map((heading) => heading.textContent), [
        "Enabled models",
        "Context window",
        "Usage limits",
      ]);
      const grid = limits.querySelector(".quota-grid");
      assert.ok(grid, "Expected 2-column .quota-grid container");
      const tiles = grid.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.deepEqual(tiles.map((tile) => [
        tile.getAttribute("aria-label"),
        tile.getAttribute("aria-valuemin"),
        tile.getAttribute("aria-valuemax"),
        tile.getAttribute("aria-valuenow"),
        tile.getAttribute("tabindex"),
        tile.getAttribute("title"),
      ]), [
        ["5-hour limit remaining", "0", "100", "74", "0", null],
        ["Weekly limit remaining", "0", "100", "20", "0", null],
      ]);
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-label")?.textContent), [
        "5h limit",
        "Weekly limit",
      ]);
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-pct")?.textContent), [
        "74%",
        "20%",
      ]);
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-fill")?.style.width), [
        "74%",
        "20%",
      ]);
      const wedShort = wednesday.toLocaleDateString(undefined, { weekday: "short" });
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-subtext")), [null, null]);
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-reset")?.textContent), [
        timeLabel(today),
        `${wedShort} ${timeLabel(wednesday)}`,
      ]);
      assert.equal(limits.querySelector("progress"), null, "Legacy <progress> bars should be replaced by fill-meter tiles");
    });

    it("renders only valid windows, omits reset placeholder when absent, and removes tiles when telemetry or auth disappears", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const limits = root.querySelector("section[aria-labelledby=codex-limits-title]")!;
      const data = { five_hour: window(101, today), weekly: { ...window(0), resets_at: "bad" } };
      view.update(makeState({ snapshot: snapshotFor(data) }));
      assert.ok(limits && !limits.hidden);
      assert.deepEqual(
        limits.querySelectorAll('[role="progressbar"]').map((tile) => tile.getAttribute("aria-label")),
        ["Weekly limit remaining"],
      );
      assert.doesNotMatch(limits.textContent, /5h limit/);
      assert.equal(limits.querySelectorAll(".codex-limit").length, 1);
      assert.match(limits.textContent, /100%/);
      const weeklyTile = limits.querySelector('[role="progressbar"]')!;
      assert.equal(weeklyTile.querySelector(".quota-reset"), null, "Must omit reset line with no em-dash placeholder");
      assert.equal(weeklyTile.textContent.includes("\u2014"), false);

      for (const missing of [undefined, { five_hour: window(30, null, NaN), weekly: null }]) {
        view.update(makeState({ snapshot: snapshotFor(missing) }));
        assert.equal(limits.hidden, false);
        assert.equal(limits.querySelectorAll('[role="progressbar"]').length, 0);
        assert.match(limits.textContent, /Usage limits unavailable/);
      }

      for (const snapshot of [snapshotFor(data, false), snapshotFor(data, true, true)]) {
        view.update(makeState({ snapshot }));
        assert.equal(limits.hidden, true);
      }
    });

    it("resets elapsed Codex windows to 100% with no stale note, and renders >30m un-elapsed windows normally", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const limits = root.querySelector("section[aria-labelledby=codex-limits-title]")!;
      const yesterday = new Date(2026, 3, 5, 9, 0);
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(25, yesterday),
        weekly: window(55, wednesday, now - 31 * 60_000),
      }) }));
      assert.doesNotMatch(limits.textContent, /may be out of date/i);
      assert.equal(limits.querySelector("#codex-limits-stale"), null);
      const tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.equal(tiles.length, 2);

      // Elapsed 5h window resets cleanly to 100% with no reset line
      assert.equal(tiles[0].getAttribute("aria-valuenow"), "100");
      assert.equal(tiles[0].querySelector(".quota-pct")?.textContent, "100%");
      assert.equal(tiles[0].querySelector(".quota-fill")?.style.width, "100%");
      assert.equal(tiles[0].querySelector(".quota-reset"), null);
      assert.equal(tiles[0].classList.contains("is-warn"), false);
      assert.equal(tiles[0].classList.contains("is-danger"), false);

      // >30m old un-elapsed weekly window renders normally (45% remaining, future reset, no stale state)
      assert.equal(tiles[1].getAttribute("aria-valuenow"), "45");
      assert.equal(tiles[1].querySelector(".quota-pct")?.textContent, "45%");
      assert.equal(tiles[1].querySelector(".quota-fill")?.style.width, "45%");
      const wedShort = wednesday.toLocaleDateString(undefined, { weekday: "short" });
      assert.equal(tiles[1].querySelector(".quota-reset")?.textContent, `${wedShort} ${timeLabel(wednesday)}`);
    });

    it("caps 5-hour limit to 0% when active weekly limit is 0% (including elapsed 5h), unless weekly itself elapsed or is <1%", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const limits = root.querySelector("section[aria-labelledby=codex-limits-title]")!;
      const yesterday = new Date(2026, 3, 5, 9, 0);

      // Active future weekly reset at 100% used caps non-elapsed 5h (74% -> 0% muted disabled)
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(26, today),
        weekly: window(100, wednesday),
      }) }));
      let tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.equal(tiles[0].getAttribute("aria-valuenow"), "0");
      assert.equal(tiles[0].querySelector(".quota-pct")?.textContent, "0%");
      assert.equal(tiles[0].querySelector(".quota-fill")?.style.width, "0%");
      assert.equal(tiles[0].classList.contains("is-disabled"), true);
      assert.equal(tiles[0].classList.contains("is-danger"), false);
      assert.equal(tiles[0].querySelector(".quota-reset")?.textContent, timeLabel(today));
      assert.equal(tiles[1].querySelector(".quota-pct")?.textContent, "0%");
      assert.equal(tiles[1].classList.contains("is-danger"), true);

      tiles[0].dispatchEvent(new FakeEvent("mouseenter"));
      const pop = env.document.getElementById("quota-popover")!;
      assert.equal(pop.querySelector(".quota-pop-pct")?.textContent, "0% left");
      assert.equal(pop.querySelector(".quota-pop-note")?.textContent, "Blocked by weekly limit");
      tiles[0].dispatchEvent(new FakeEvent("mouseleave"));

      // Null weekly reset at 100% used also caps elapsed 5h (otherwise 100%) to 0% disabled
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(40, yesterday),
        weekly: window(100, null),
      }) }));
      tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.equal(tiles[0].getAttribute("aria-valuenow"), "0");
      assert.equal(tiles[0].querySelector(".quota-pct")?.textContent, "0%");
      assert.equal(tiles[0].querySelector(".quota-fill")?.style.width, "0%");
      assert.equal(tiles[0].classList.contains("is-disabled"), true);
      assert.equal(tiles[0].querySelector(".quota-reset"), null);

      // When five_hour itself is already 100% used (0% remaining), is-danger stays without disabled note
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(100, today),
        weekly: window(100, wednesday),
      }) }));
      tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.equal(tiles[0].querySelector(".quota-pct")?.textContent, "0%");
      assert.equal(tiles[0].classList.contains("is-danger"), true);
      assert.equal(tiles[0].classList.contains("is-disabled"), false);
      tiles[0].dispatchEvent(new FakeEvent("mouseenter"));
      assert.equal(pop.querySelector(".quota-pop-note"), null);
      tiles[0].dispatchEvent(new FakeEvent("mouseleave"));

      // When weekly reset has elapsed (<= now), both weekly and 5h render 100%
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(100, yesterday),
        weekly: window(100, yesterday),
      }) }));
      tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-pct")?.textContent), ["100%", "100%"]);
      assert.deepEqual(tiles.map((tile) => tile.classList.contains("is-disabled")), [false, false]);

      // <1% weekly (99.6% used -> 0.4% remaining) must NOT zero 5-hour limit
      view.update(makeState({ snapshot: snapshotFor({
        five_hour: window(26, today),
        weekly: window(99.6, wednesday),
      }) }));
      tiles = limits.querySelectorAll('.codex-limit[role="progressbar"]');
      assert.deepEqual(tiles.map((tile) => tile.querySelector(".quota-pct")?.textContent), ["74%", "<1%"]);
      assert.equal(tiles[0].classList.contains("is-disabled"), false);
    });
  });

  describe("Antigravity subscription card", () => {
    const now = new Date(2026, 3, 6, 12, 0).getTime();
    const today = new Date(2026, 3, 6, 20, 20);
    const wednesday = new Date(2026, 3, 8, 9, 0);
    const timeLabel = (date: Date) =>
      date.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
    const subscription = () => {
      const raw = loadFixture<{
        email: string | null;
        groups: Array<{ buckets: Array<{ resets_at_ms: number | null }> }>;
      }>("settings_antigravity_subscription.json");
      for (const group of raw.groups) {
        group.buckets[0].resets_at_ms = today.getTime();
        group.buckets[1].resets_at_ms = wednesday.getTime();
      }
      return raw;
    };
    const snapshotFor = (sub: unknown, subState?: unknown) => {
      const snapshot = parseSettingsSnapshot({
        ...loadFixture<Record<string, unknown>>("settings_snapshot_active.json"),
        antigravity_subscription: sub,
        ...(subState !== undefined ? { antigravity_subscription_state: subState } : {}),
      });
      assert.ok(snapshot);
      return snapshot;
    };

    it("leads the Master view with a static Antigravity card showing tier, email and per-group quota micro-bars", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      view.update(makeState({ snapshot: snapshotFor(subscription()) }));
      const card = root.querySelector('[data-settings-row="antigravity"][data-provider="antigravity"]')!;
      const sec = card.closest("section.master-sec")!;
      assert.equal(sec.hidden, false);
      assert.equal(card.tagName, "DIV");
      assert.equal(card.classList.contains("is-static"), true);
      assert.equal(card.querySelector(".row-chev"), null);
      assert.equal(card.querySelector(".row-title")?.textContent, "Antigravity");
      const meta = card.querySelector(".row-status-meta")!;
      assert.equal(meta.textContent, "Google AI Pro \u00b7 user@example.com");
      assert.equal(card.querySelectorAll("button").length, 0);
      assert.deepEqual(card.querySelectorAll(".l1-quota-grp").map((h) => h.textContent), [
        "Gemini",
        "Claude & GPT",
      ]);
      const items = card.querySelectorAll(".l1-q-item");
      assert.equal(items.length, 4);
      assert.deepEqual(items.map((item) => item.querySelector(".l1-q-lbl")?.textContent), [
        "5h", "Wk", "5h", "Wk",
      ]);
      assert.deepEqual(items.map((item) => item.querySelector(".l1-q-val")?.textContent), [
        "0%", "0%", "100%", "37%",
      ]);
      assert.deepEqual(items.map((item) => item.querySelector(".l1-q-fill")?.style.width), [
        "0%", "0%", "100%", "36.778185%",
      ]);
      assert.deepEqual(items.map((item) => item.classList.contains("is-disabled")), [
        true, false, false, false,
      ]);
      assert.ok(
        items[0].getAttribute("title")?.includes(timeLabel(today)),
        "a disabled bucket still exposes its reset time in the hover title",
      );
      const wedShort = wednesday.toLocaleDateString(undefined, { weekday: "short" });
      assert.ok(items[3].getAttribute("title")?.includes(`Resets ${wedShort} at ${timeLabel(wednesday)}`));
      assert.equal(card.querySelector("progress"), null);
    });

    it("drops the email from the badge when absent and hides the whole section when the field is null", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const sub = subscription();
      sub.email = null;
      sub.groups[0].buckets[0].resets_at_ms = null;
      view.update(makeState({ snapshot: snapshotFor(sub) }));
      const card = root.querySelector('[data-provider="antigravity"]')!;
      const sec = card.closest("section.master-sec")!;
      assert.equal(card.querySelector(".row-status-meta")?.textContent, "Google AI Pro");
      const firstItem = card.querySelectorAll(".l1-q-item")[0];
      assert.equal(firstItem.getAttribute("title")?.includes("Resets"), false);
      assert.equal(firstItem.textContent.includes("\u2014"), false);

      for (const absent of [null, undefined]) {
        view.update(makeState({ snapshot: snapshotFor(absent) }));
        assert.equal(sec.hidden, true);
      }
      view.update(makeState({ snapshot: null }));
      assert.equal(sec.hidden, true);
    });

    it("caps raw unnormalized 5h buckets to 0% per group when weekly is 0%, without affecting <1% weekly or other groups", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      view.update(makeState({
        snapshot: snapshotFor({
          tier_name: "Google AI Pro",
          email: "user@example.com",
          groups: [
            {
              display_name: "Unflagged 5h Weekly Zero",
              buckets: [
                { window: "5h", remaining_fraction: 1.0, resets_at_ms: today.getTime(), disabled: false },
                { window: "weekly", remaining_fraction: 0.0, resets_at_ms: wednesday.getTime(), disabled: false },
              ],
            },
            {
              display_name: "Flagged 5h Weekly Zero",
              buckets: [
                { window: "5h", remaining_fraction: 0.95, resets_at_ms: today.getTime(), disabled: true },
                { window: "weekly", remaining_fraction: 0.0, resets_at_ms: wednesday.getTime(), disabled: false },
              ],
            },
            {
              display_name: "Already Zero 5h",
              buckets: [
                { window: "5h", remaining_fraction: 0.0, resets_at_ms: today.getTime(), disabled: false },
                { window: "weekly", remaining_fraction: 0.0, resets_at_ms: wednesday.getTime(), disabled: false },
              ],
            },
            {
              display_name: "Under One Percent Weekly",
              buckets: [
                { window: "5h", remaining_fraction: 0.8, resets_at_ms: today.getTime(), disabled: false },
                { window: "weekly", remaining_fraction: 0.004, resets_at_ms: wednesday.getTime(), disabled: false },
              ],
            },
            {
              display_name: "Missing Weekly",
              buckets: [
                { window: "5h", remaining_fraction: 0.65, resets_at_ms: today.getTime(), disabled: false },
              ],
            },
          ],
        }),
      }));

      const card = root.querySelector('[data-provider="antigravity"]')!;
      const items = card.querySelectorAll(".l1-q-item");
      assert.deepEqual(items.map((r) => r.querySelector(".l1-q-val")?.textContent), [
        "0%", "0%",
        "0%", "0%",
        "0%", "0%",
        "80%", "<1%",
        "65%",
      ]);
      assert.deepEqual(items.map((r) => r.querySelector(".l1-q-fill")?.style.width), [
        "0%", "0%",
        "0%", "0%",
        "0%", "0%",
        "80%", "0.4%",
        "65%",
      ]);
      assert.deepEqual(items.map((r) => r.classList.contains("is-disabled")), [
        true, false,
        true, false,
        false, false,
        false, false,
        false,
      ]);
    });

    it("renders loading, unavailable, transitions (loading->ready, loading->unavailable, ready->hidden), and respects sidecar status", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const card = root.querySelector('[data-provider="antigravity"]')!;
      const sec = card.closest("section.master-sec")!;
      const meta = card.querySelector(".row-status-meta")!;
      const note = card.querySelector(".ag-l1-note")!;

      // 1) Cold-start loading state
      view.update(makeState({ snapshot: snapshotFor(null, "loading") }));
      assert.equal(sec.hidden, false);
      assert.equal(meta.classList.contains("is-muted"), true);
      assert.equal(meta.textContent, "Loading\u2026");
      assert.equal(meta.getAttribute("title"), null);
      assert.equal(card.querySelectorAll("button").length, 0);
      assert.equal(card.querySelectorAll(".l1-q-item").length, 0);
      assert.equal(note.hidden, false);
      assert.equal(note.textContent, "Loading usage limits\u2026");

      // 2) Transition loading -> ready
      view.update(makeState({ snapshot: snapshotFor(subscription(), "ready") }));
      assert.equal(sec.hidden, false);
      assert.equal(meta.classList.contains("is-muted"), false);
      assert.equal(meta.textContent, "Google AI Pro \u00b7 user@example.com");
      assert.equal(meta.getAttribute("title"), "Google AI Pro \u00b7 user@example.com");
      assert.equal(note.hidden, true);
      assert.equal(card.querySelectorAll(".l1-q-item").length, 4);

      // 3) Transition ready -> hidden
      view.update(makeState({ snapshot: snapshotFor(null, null) }));
      assert.equal(sec.hidden, true);

      // 4) Transition loading -> unavailable
      view.update(makeState({ snapshot: snapshotFor(null, "loading") }));
      assert.equal(meta.textContent, "Loading\u2026");
      view.update(makeState({ snapshot: snapshotFor(null, "unavailable") }));
      assert.equal(sec.hidden, false);
      assert.equal(meta.classList.contains("is-muted"), true);
      assert.equal(meta.textContent, "Unavailable");
      assert.equal(meta.getAttribute("title"), null);
      assert.equal(card.querySelectorAll("button").length, 0);
      assert.equal(card.querySelectorAll(".l1-q-item").length, 0);
      assert.equal(note.hidden, false);
      assert.equal(note.textContent, "Usage limits unavailable");

      // 5) Sidecar session_expired / disconnected suppresses uncached loading/unavailable,
      //    while preserving any already-cached subscription.
      for (const sidecarStatus of ["session_expired", "disconnected"] as const) {
        view.update(makeState({ sidecarStatus, snapshot: snapshotFor(null, "loading") }));
        assert.equal(sec.hidden, true, `${sidecarStatus} must hide uncached loading state`);

        view.update(makeState({ sidecarStatus, snapshot: snapshotFor(null, "unavailable") }));
        assert.equal(sec.hidden, true, `${sidecarStatus} must hide uncached unavailable state`);

        view.update(makeState({ sidecarStatus, snapshot: snapshotFor(subscription(), "ready") }));
        assert.equal(sec.hidden, false, `${sidecarStatus} must preserve cached subscription`);
        assert.equal(meta.classList.contains("is-muted"), false);
        assert.equal(meta.textContent, "Google AI Pro \u00b7 user@example.com");
      }
    });

    it("defers ready -> unavailable header and body update while #quota-popover or focus is inside body", (t) => {
      t.mock.method(Date, "now", () => now);
      const card = createAntigravityCard();
      t.after(() => card.destroy());
      const cardRoot = card.root as unknown as FakeElement;
      const host = env.document.createElement("div");
      host.append(cardRoot);
      env.document.body.append(host);

      const pill = cardRoot.querySelector(".prov-hdr .tag")!;
      const dot = pill.querySelector(".sdot")!;
      const statusText = pill.querySelector(".codex-status-text")!;

      // 1) Defer ready -> unavailable while #quota-popover is open on hover
      card.update(subscription() as never, "ready");
      const tile = cardRoot.querySelector(".codex-limit")!;
      tile.dispatchEvent(new FakeEvent("mouseenter"));
      const pop = env.document.getElementById("quota-popover")!;
      assert.equal(pop.classList.contains("visible"), true);

      card.update(null, "unavailable");
      assert.equal(pill.className, "tag tag-ok codex-status-tag");
      assert.equal(dot.hidden, false);
      assert.equal(statusText.textContent, "Google AI Pro \u00b7 user@example.com");
      assert.equal(cardRoot.querySelectorAll(".codex-limit").length, 4);

      tile.dispatchEvent(new FakeEvent("mouseleave"));
      assert.equal(pop.classList.contains("visible"), false);
      assert.equal(pill.className, "tag codex-status-tag");
      assert.equal(dot.hidden, true);
      assert.equal(statusText.textContent, "Unavailable");
      assert.equal(pill.getAttribute("title"), null);
      assert.equal(
        cardRoot.querySelector(".codex-limit-note")?.textContent,
        "Usage limits unavailable",
      );

      // 2) Defer ready -> loading while a tile has keyboard focus
      card.update(subscription() as never, "ready");
      const tile2 = cardRoot.querySelector(".codex-limit")!;
      tile2.focus();
      assert.equal(env.document.activeElement, tile2);

      card.update(null, "loading");
      assert.equal(pill.className, "tag tag-ok codex-status-tag");
      assert.equal(dot.hidden, false);
      assert.equal(statusText.textContent, "Google AI Pro \u00b7 user@example.com");
      assert.equal(cardRoot.querySelectorAll(".codex-limit").length, 4);

      tile2.blur(null);
      assert.equal(pill.className, "tag codex-status-tag");
      assert.equal(dot.hidden, true);
      assert.equal(statusText.textContent, "Loading\u2026");
      assert.equal(pill.getAttribute("title"), null);
      assert.equal(
        cardRoot.querySelector(".codex-limit-note")?.textContent,
        "Loading usage limits\u2026",
      );
    });
  });

  describe("buildQuotaRow fill-meter tiles, threshold severity & instant popover", () => {
    const now = new Date(2026, 3, 6, 12, 0);
    const today = new Date(2026, 3, 6, 21, 23);
    const wednesday = new Date(2026, 3, 8, 23, 2);
    const timeLabel = (date: Date) =>
      date.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
    const makeRow = (overrides: {
      label?: string;
      remainingPercent: number;
      resetsAtMs?: number | null;
      disabled?: boolean;
    }) =>
      buildQuotaRow(
        {
          label: "5-hour limit",
          ariaLabel: "5-hour limit remaining",
          resetsAtMs: null,
          ...overrides,
        },
        now,
      ) as unknown as FakeElement;

    it("applies is-warn (<=20%) and is-danger (<=5%, incl. <1%) based on rounded display percent", () => {
      const cases: Array<{
        remainingPercent: number;
        expectedPct: string;
        expectedFill: string;
        expectedClass: "none" | "is-warn" | "is-danger";
      }> = [
        { remainingPercent: 21, expectedPct: "21%", expectedFill: "21%", expectedClass: "none" },
        { remainingPercent: 20.5, expectedPct: "21%", expectedFill: "20.5%", expectedClass: "none" },
        { remainingPercent: 20.4, expectedPct: "20%", expectedFill: "20.4%", expectedClass: "is-warn" },
        { remainingPercent: 20, expectedPct: "20%", expectedFill: "20%", expectedClass: "is-warn" },
        { remainingPercent: 5.5, expectedPct: "6%", expectedFill: "5.5%", expectedClass: "is-warn" },
        { remainingPercent: 5.4, expectedPct: "5%", expectedFill: "5.4%", expectedClass: "is-danger" },
        { remainingPercent: 5, expectedPct: "5%", expectedFill: "5%", expectedClass: "is-danger" },
        { remainingPercent: 0.4, expectedPct: "<1%", expectedFill: "0.4%", expectedClass: "is-danger" },
        { remainingPercent: 0, expectedPct: "0%", expectedFill: "0%", expectedClass: "is-danger" },
      ];

      for (const tc of cases) {
        const tile = makeRow({ remainingPercent: tc.remainingPercent });
        assert.equal(tile.getAttribute("role"), "progressbar");
        assert.equal(tile.getAttribute("aria-valuemin"), "0");
        assert.equal(tile.getAttribute("aria-valuemax"), "100");
        assert.equal(tile.getAttribute("aria-valuenow"), String(Math.round(tc.remainingPercent)));
        assert.equal(tile.getAttribute("tabindex"), "0");
        assert.equal(tile.getAttribute("title"), null);
        assert.equal(tile.querySelector(".quota-label")?.textContent, "5h limit");
        assert.equal(
          tile.querySelector(".quota-pct")?.textContent,
          tc.expectedPct,
          `pct for ${tc.remainingPercent}%`,
        );
        assert.equal(
          tile.querySelector(".quota-fill")?.style.width,
          tc.expectedFill,
          `fill width for ${tc.remainingPercent}%`,
        );
        assert.equal(
          tile.classList.contains("is-warn"),
          tc.expectedClass === "is-warn",
          `is-warn for ${tc.remainingPercent}%`,
        );
        assert.equal(
          tile.classList.contains("is-danger"),
          tc.expectedClass === "is-danger",
          `is-danger for ${tc.remainingPercent}%`,
        );
      }
    });

    it("keeps disabled tiles muted without warn or danger classes even at low percentages", () => {
      for (const pct of [0, 0.4, 5, 15]) {
        const disabledTile = makeRow({ remainingPercent: pct, disabled: true });
        assert.equal(disabledTile.classList.contains("is-disabled"), true, `disabled ${pct}%`);
        assert.equal(disabledTile.classList.contains("is-warn"), false, `disabled !is-warn ${pct}%`);
        assert.equal(disabledTile.classList.contains("is-danger"), false, `disabled !is-danger ${pct}%`);
      }
    });

    it("omits reset line when reset is absent and shows full details in instant hover/focus popover", () => {
      const host = env.document.createElement("div");
      env.document.body.append(host);

      const tileToday = makeRow({ label: "5-hour limit", remainingPercent: 18, resetsAtMs: today.getTime() });
      const tileWeekly = makeRow({ label: "Weekly limit", remainingPercent: 4, resetsAtMs: wednesday.getTime() });
      const tileNoReset = makeRow({ label: "5-hour limit", remainingPercent: 74, resetsAtMs: null });
      const tileDisabled = makeRow({ label: "5-hour limit", remainingPercent: 100, resetsAtMs: today.getTime(), disabled: true });
      host.append(tileToday, tileWeekly, tileNoReset, tileDisabled);

      assert.equal(tileNoReset.querySelector(".quota-reset"), null);
      assert.equal(tileNoReset.textContent.includes("\u2014"), false);

      // Hover shows instant popover with full label, warn tone, and full reset time
      tileToday.dispatchEvent(new FakeEvent("mouseenter"));
      const pop = env.document.getElementById("quota-popover")!;
      assert.ok(pop, "Expected shared #quota-popover element");
      assert.equal(pop.classList.contains("visible"), true);
      assert.equal(pop.getAttribute("aria-hidden"), "false");
      assert.equal(tileToday.getAttribute("aria-describedby"), "quota-popover");
      assert.equal(pop.querySelector(".quota-pop-hdr")?.children[0]?.textContent, "5-hour limit");
      const popPct = pop.querySelector(".quota-pop-pct")!;
      assert.equal(popPct.textContent, "18% left");
      assert.equal(popPct.classList.contains("is-warn"), true);
      assert.equal(pop.querySelector(".quota-pop-detail")?.textContent, `Resets today at ${timeLabel(today)}`);
      assert.equal(pop.querySelector(".quota-pop-note"), null);

      // Mouseleave hides cleanly
      tileToday.dispatchEvent(new FakeEvent("mouseleave"));
      assert.equal(pop.classList.contains("visible"), false);
      assert.equal(pop.getAttribute("aria-hidden"), "true");
      assert.equal(tileToday.getAttribute("aria-describedby"), null);

      // Focus on danger weekly tile shows full weekday reset and danger pct
      tileWeekly.dispatchEvent(new FakeEvent("focus"));
      assert.equal(pop.classList.contains("visible"), true);
      assert.equal(pop.querySelector(".quota-pop-hdr")?.children[0]?.textContent, "Weekly limit");
      assert.equal(pop.querySelector(".quota-pop-pct")?.textContent, "4% left");
      assert.equal(pop.querySelector(".quota-pop-pct")?.classList.contains("is-danger"), true);
      const wedShort = wednesday.toLocaleDateString(undefined, { weekday: "short" });
      assert.equal(
        pop.querySelector(".quota-pop-detail")?.textContent,
        `Resets ${wedShort} at ${timeLabel(wednesday)}`,
      );

      // Escape dismisses open popover
      env.document.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
      assert.equal(pop.classList.contains("visible"), false);
      assert.equal(tileWeekly.getAttribute("aria-describedby"), null);

      // Focus on no-reset tile shows "No active reset window" in muted style
      tileNoReset.dispatchEvent(new FakeEvent("focus"));
      assert.equal(pop.classList.contains("visible"), true);
      const noResetDetail = pop.querySelector(".quota-pop-detail")!;
      assert.equal(noResetDetail.textContent, "No active reset window");
      assert.equal(noResetDetail.classList.contains("is-muted"), true);

      // Blur hides cleanly
      tileNoReset.dispatchEvent(new FakeEvent("blur"));
      assert.equal(pop.classList.contains("visible"), false);

      // Disabled tile shows "Blocked by weekly limit" note and muted pct
      tileDisabled.dispatchEvent(new FakeEvent("mouseenter"));
      assert.equal(pop.classList.contains("visible"), true);
      assert.equal(pop.querySelector(".quota-pop-pct")?.classList.contains("is-disabled"), true);
      assert.equal(pop.querySelector(".quota-pop-note")?.textContent, "Blocked by weekly limit");

      // Single shared popover element (no duplicates leaked)
      assert.equal(env.document.querySelectorAll("#quota-popover").length, 1);
    });

    it("hides an open quota popover cleanly when parent container re-renders", (t) => {
      t.mock.method(Date, "now", () => now.getTime());
      const { root, view } = makeHarness();
      const base = loadActiveSnapshot();
      const snap = parseSettingsSnapshot({
        ...base,
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: { ...base.config.providers.codex, authenticated: true },
          },
        },
        codex_usage_limits: {
          five_hour: { used_percent: 26, resets_at: Math.floor(today.getTime() / 1000), observed_at_ms: now.getTime() },
          weekly: { used_percent: 50, resets_at: Math.floor(wednesday.getTime() / 1000), observed_at_ms: now.getTime() },
        },
      });
      assert.ok(snap);
      view.update(makeState({ snapshot: snap }));
      const tile = root.querySelector('.codex-limit[role="progressbar"]')!;
      tile.dispatchEvent(new FakeEvent("mouseenter"));
      const pop = env.document.getElementById("quota-popover")!;
      assert.equal(pop.classList.contains("visible"), true);

      // Clearing/transitioning the parent limits container hides the open popover without leaks
      view.update(makeState({ snapshot: loadOfflineSnapshot() }));
      assert.equal(pop.classList.contains("visible"), false);
      assert.equal(env.document.querySelectorAll("#quota-popover").length, 1);
    });
  });


  it("renders buildQuotaRow subtext/detailLines and createOllamaLimitsView across USD, legacy, loading, error, and disconnected states", (t) => {
    const now = new Date(2026, 3, 6, 12, 0);
    t.mock.method(Date, "now", () => now.getTime());
    const todayReset = new Date(2026, 3, 6, 20, 20);
    const futureReset = new Date(2026, 3, 8, 23, 0);
    const futureIso = futureReset.toISOString();
    const sameYearMonthReset = new Date(2026, 4, 15, 1, 57);
    const farOutReset = new Date(2027, 0, 2, 1, 57);
    const decNow = new Date(2026, 11, 8, 12, 0);
    const crossYearReset = new Date(2027, 0, 2, 1, 57);

    const timeLabel = (date: Date) =>
      date.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
    const weekdayLabel = (date: Date) =>
      date.toLocaleDateString(undefined, { weekday: "short" });
    const monthDayLabel = (date: Date, includeYear: boolean) =>
      date.toLocaleDateString(
        undefined,
        includeYear
          ? { month: "short", day: "numeric", year: "numeric" }
          : { month: "short", day: "numeric" },
      );

    // 1. buildQuotaRow subtext + detailLines + paired reset windows + USD severity thresholds
    const host = env.document.createElement("div");
    env.document.body.append(host);
    const usdWarnRow = buildQuotaRow(
      {
        label: "Included credits",
        ariaLabel: "Included credits remaining",
        remainingPercent: 20,
        resetsAtMs: null,
        subtext: "$12.00 / $60.00",
        detailLines: ["$12.00 / $60.00 remaining"],
      },
      now,
    ) as unknown as FakeElement;
    host.append(usdWarnRow);
    assert.equal(usdWarnRow.classList.contains("is-warn"), true);
    assert.equal(usdWarnRow.querySelector(".quota-bottom .quota-subtext")?.textContent, "$12.00 / $60.00");
    assert.equal(usdWarnRow.querySelector(".quota-reset"), null);

    usdWarnRow.dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    const detailEls = pop.querySelectorAll(".quota-pop-detail");
    assert.equal(detailEls.length, 1);
    assert.equal(detailEls[0].textContent, "$12.00 / $60.00 remaining");
    assert.equal(detailEls[0].classList.contains("is-muted"), false);
    usdWarnRow.dispatchEvent(new FakeEvent("mouseleave"));

    const pairedCases: Array<{
      name: string;
      resetMs: number;
      refNow: Date;
      expectedReset: string | null;
    }> = [
      {
        name: "same day",
        resetMs: todayReset.getTime(),
        refNow: now,
        expectedReset: `Resets ${timeLabel(todayReset)}`,
      },
      {
        name: "within 7 days",
        resetMs: futureReset.getTime(),
        refNow: now,
        expectedReset: `Resets ${weekdayLabel(futureReset)} ${timeLabel(futureReset)}`,
      },
      {
        name: ">= 7 days and < 180 days (same year)",
        resetMs: sameYearMonthReset.getTime(),
        refNow: now,
        expectedReset: `Resets ${monthDayLabel(sameYearMonthReset, false)} ${timeLabel(sameYearMonthReset)}`,
      },
      {
        name: ">= 7 days and < 180 days (cross-year omits year)",
        resetMs: crossYearReset.getTime(),
        refNow: decNow,
        expectedReset: `Resets ${monthDayLabel(crossYearReset, false)} ${timeLabel(crossYearReset)}`,
      },
      {
        name: ">= 180 days (includes year)",
        resetMs: farOutReset.getTime(),
        refNow: now,
        expectedReset: `Resets ${monthDayLabel(farOutReset, true)} ${timeLabel(farOutReset)}`,
      },
      {
        name: "elapsed at now",
        resetMs: now.getTime(),
        refNow: now,
        expectedReset: null,
      },
      {
        name: "elapsed before now",
        resetMs: now.getTime() - 60_000,
        refNow: now,
        expectedReset: null,
      },
    ];

    for (const tc of pairedCases) {
      const row = buildQuotaRow(
        {
          label: "Included credits",
          ariaLabel: "Included credits remaining",
          remainingPercent: 65,
          resetsAtMs: tc.resetMs,
          subtext: "$39.25 / $60.00",
        },
        tc.refNow,
      ) as unknown as FakeElement;
      assert.ok(row.querySelector(".quota-bottom"), `missing .quota-bottom (${tc.name})`);
      assert.equal(
        row.querySelector(".quota-bottom .quota-subtext")?.textContent,
        "$39.25 / $60.00",
        `subtext (${tc.name})`,
      );
      assert.equal(
        row.querySelector(".quota-bottom .quota-reset")?.textContent ?? null,
        tc.expectedReset,
        `reset (${tc.name})`,
      );
    }

    // 2. createOllamaLimitsView states
    const limitsView = createOllamaLimitsView();
    const limitsRoot = limitsView.root as unknown as FakeElement;
    host.append(limitsRoot);

    limitsView.update(false, null);
    assert.equal(limitsRoot.hidden, true);

    limitsView.update(true, {
      snapshot: null,
      fetched_at_ms: null,
      next_allowed_poll_at_ms: 0,
      last_error: null,
      last_attempt_at_ms: null,
      refreshing: true,
    });
    assert.equal(limitsRoot.hidden, false);
    assert.equal(limitsRoot.querySelector(".codex-limit-note")?.textContent, "Loading usage limits\u2026");

    limitsView.update(true, {
      snapshot: null,
      fetched_at_ms: null,
      next_allowed_poll_at_ms: 0,
      last_error: "Ollama Cloud rate limit exceeded (HTTP 429)",
      last_attempt_at_ms: 1000,
      refreshing: false,
    });
    assert.equal(
      limitsRoot.querySelector(".codex-limit-note")?.textContent,
      "Ollama Cloud rate limit exceeded (HTTP 429)",
    );

    const expectedPairedReset = `Resets ${weekdayLabel(futureReset)} ${timeLabel(futureReset)}`;
    const expectedFullReset = `Resets ${weekdayLabel(futureReset)} at ${timeLabel(futureReset)}`;

    // USD included (5% -> is-danger) + purchased top-up (non-progressbar) + stale error note
    limitsView.update(true, {
      snapshot: {
        included: {
          balance_usd: 3.0,
          allowance_usd: 60.0,
          period_until: futureIso,
        },
        purchased_balance_usd: 12.5,
        plan_tier: "pro",
      },
      fetched_at_ms: 1000,
      next_allowed_poll_at_ms: 2000,
      last_error: "Stale warning",
      last_attempt_at_ms: 1500,
      refreshing: false,
    });
    const tiles = limitsRoot.querySelectorAll(".codex-limit");
    assert.equal(tiles.length, 2);
    assert.equal(tiles[0].getAttribute("role"), "progressbar");
    assert.equal(tiles[0].classList.contains("is-danger"), true);
    assert.equal(tiles[0].querySelector(".quota-pct")?.textContent, "5%");
    assert.ok(tiles[0].querySelector(".quota-bottom"));
    assert.equal(tiles[0].querySelector(".quota-bottom .quota-subtext")?.textContent, "$3.00 / $60.00");
    assert.equal(tiles[0].querySelector(".quota-bottom .quota-reset")?.textContent, expectedPairedReset);

    tiles[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(pop.classList.contains("visible"), true);
    const includedDetails = pop.querySelectorAll(".quota-pop-detail").map((el) => el.textContent);
    assert.equal(includedDetails.length, 2);
    assert.equal(includedDetails.includes("$3.00 / $60.00 remaining"), true);
    assert.equal(includedDetails.includes(expectedFullReset), true);
    tiles[0].dispatchEvent(new FakeEvent("mouseleave"));

    assert.equal(tiles[1].getAttribute("role"), null);
    assert.equal(tiles[1].querySelector(".quota-label")?.textContent, "Purchased");
    assert.equal(tiles[1].querySelector(".quota-pct")?.textContent, "$12.50");
    assert.equal(tiles[1].querySelector(".quota-subtext"), null);
    assert.equal(tiles[1].querySelector(".quota-reset")?.textContent, "Top-up balance");
    assert.equal(limitsRoot.querySelector(".codex-limit-note")?.textContent, "Stale warning");

    tiles[1].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(pop.classList.contains("visible"), true);
    assert.equal(pop.querySelector(".quota-pop-pct")?.textContent, "$12.50");
    assert.equal(
      pop.querySelector(".quota-pop-detail")?.textContent,
      "Purchased credits drain after monthly included credits.",
    );
    tiles[1].dispatchEvent(new FakeEvent("mouseleave"));

    // Legacy session/weekly % windows (no subtext -> omits .quota-subtext, keeps formatCompactResetTime without "Resets ")
    limitsView.update(true, {
      snapshot: {
        session: { remaining_percent: 18, resets_at: futureIso },
        weekly: { remaining_percent: 4, resets_at: futureIso },
      },
      fetched_at_ms: 1000,
      next_allowed_poll_at_ms: 2000,
      last_error: null,
      last_attempt_at_ms: 1000,
      refreshing: false,
    });
    const legacyTiles = limitsRoot.querySelectorAll(".codex-limit");
    assert.equal(legacyTiles.length, 2);
    assert.equal(legacyTiles[0].classList.contains("is-warn"), true);
    assert.equal(legacyTiles[1].classList.contains("is-danger"), true);
    assert.equal(legacyTiles[0].querySelector(".quota-subtext"), null);
    assert.equal(
      legacyTiles[0].querySelector(".quota-reset")?.textContent,
      `${weekdayLabel(futureReset)} ${timeLabel(futureReset)}`,
    );

    // Single usage limit tile (included only, no purchased/session/weekly) renders a single child in .quota-grid
    limitsView.update(true, {
      snapshot: {
        included: {
          balance_usd: 59.9,
          allowance_usd: 60.0,
          period_until: futureIso,
        },
        purchased_balance_usd: null,
        session: null,
        weekly: null,
        plan_tier: "pro",
      },
      fetched_at_ms: 1000,
      next_allowed_poll_at_ms: 2000,
      last_error: null,
      last_attempt_at_ms: 1000,
      refreshing: false,
    });
    assert.equal(limitsRoot.querySelectorAll(".quota-grid").length, 1);
    const singleTiles = limitsRoot.querySelectorAll(".quota-grid > .codex-limit");
    assert.equal(singleTiles.length, 1);
    assert.equal(singleTiles[0].querySelector(".quota-label")?.textContent, "Included");
    assert.equal(singleTiles[0].querySelector(".quota-pct")?.textContent, ">99%");
    assert.ok(singleTiles[0].querySelector(".quota-bottom"));
    assert.equal(singleTiles[0].querySelector(".quota-bottom .quota-subtext")?.textContent, "$59.90 / $60.00");
    assert.equal(singleTiles[0].querySelector(".quota-bottom .quota-reset")?.textContent, expectedPairedReset);
  });

});

describe("Quota views focus-safe and #quota-popover-safe polling (Codex, Ollama, Antigravity)", () => {
  for (const kind of ["codex", "ollama", "antigravity"] as const) {
    it(`${kind} quota view preserves #quota-popover and focused tile across identical polls and defers changed updates until hide/blur`, (t) => {
      const nowMs = Date.UTC(2026, 4, 15, 12, 0, 0);
      t.mock.method(Date, "now", () => nowMs);
      const host = env.document.createElement("div");
      env.document.body.append(host);

      let root: FakeElement;
      let renderVal: (pctRemaining: number) => void;
      let destroyView: () => void;

      if (kind === "codex") {
        const view = createCodexLimitsView();
        root = view.root as unknown as FakeElement;
        destroyView = view.destroy;
        renderVal = (pctRemaining) =>
          view.update(true, {
            five_hour: { used_percent: 100 - pctRemaining, observed_at_ms: nowMs },
            weekly: { used_percent: 10, observed_at_ms: nowMs },
          });
      } else if (kind === "ollama") {
        const view = createOllamaLimitsView();
        root = view.root as unknown as FakeElement;
        destroyView = view.destroy;
        renderVal = (pctRemaining) =>
          view.update(true, {
            snapshot: {
              included: {
                balance_usd: pctRemaining,
                allowance_usd: 100,
                period_until: "2099-01-01T00:00:00Z",
              },
              session: {
                remaining_percent: 65,
                resets_at: "2099-01-01T05:00:00Z",
              },
              plan_tier: "pro",
            },
            fetched_at_ms: nowMs,
            next_allowed_poll_at_ms: nowMs + 60_000,
            last_error: null,
            last_attempt_at_ms: nowMs,
            refreshing: false,
          });
      } else {
        const card = createAntigravityCard();
        root = card.root as unknown as FakeElement;
        destroyView = card.destroy;
        renderVal = (pctRemaining) =>
          card.update({
            tier_name: "Pro",
            email: "user@example.test",
            groups: [
              {
                display_name: "Gemini",
                buckets: [
                  {
                    window: "5h",
                    remaining_fraction: pctRemaining / 100,
                    resets_at_ms: nowMs + 3_600_000,
                    disabled: false,
                  },
                  {
                    window: "weekly",
                    remaining_fraction: 0.9,
                    resets_at_ms: nowMs + 86_400_000,
                    disabled: false,
                  },
                ],
              },
            ],
          });
      }
      t.after(() => destroyView());

      host.append(root);
      renderVal(80);
      const tile1 = root.querySelector(".codex-limit")!;
      assert.equal(tile1.getAttribute("aria-valuenow"), "80");

      // Open #quota-popover and focus tile1
      tile1.dispatchEvent(new FakeEvent("mouseenter"));
      tile1.focus();
      const pop = env.document.getElementById("quota-popover")!;
      assert.equal(pop.classList.contains("visible"), true);
      assert.equal(env.document.activeElement, tile1);

      // 1) Identical 10s poll preserves DOM identity, #quota-popover, and focus
      renderVal(80);
      assert.equal(root.querySelector(".codex-limit"), tile1);
      assert.equal(pop.classList.contains("visible"), true);
      assert.equal(env.document.activeElement, tile1);

      // 2) Blur tile1 and re-open via hover-only mouseenter, then send changed poll -> deferred until mouseleave
      tile1.blur();
      tile1.dispatchEvent(new FakeEvent("mouseenter"));
      assert.equal(pop.classList.contains("visible"), true);
      renderVal(55);
      assert.equal(
        root.querySelector(".codex-limit"),
        tile1,
        `${kind}: changed poll must defer DOM rebuild while #quota-popover is open`,
      );
      assert.equal(tile1.getAttribute("aria-valuenow"), "80");

      tile1.dispatchEvent(new FakeEvent("mouseleave"));
      assert.equal(pop.classList.contains("visible"), false);
      const tile2 = root.querySelector(".codex-limit")!;
      assert.equal(
        tile2.getAttribute("aria-valuenow"),
        "55",
        `${kind}: deferred update must commit once #quota-popover closes`,
      );

      // 3) Focus tile2 (which also opens #quota-popover), move focus to sibling tile inside body, then blur out of body
      tile2.focus();
      assert.equal(env.document.activeElement, tile2);
      renderVal(30);
      assert.equal(root.querySelector(".codex-limit"), tile2);
      assert.equal(tile2.getAttribute("aria-valuenow"), "55");
      assert.equal(env.document.activeElement, tile2);

      const tileB = root.querySelectorAll(".codex-limit")[1]!;
      tile2.blur(tileB);
      tileB.focus();
      assert.equal(
        root.querySelectorAll(".codex-limit")[0],
        tile2,
        `${kind}: focus move between tiles inside body must keep deferred update pending`,
      );
      assert.equal(root.querySelectorAll(".codex-limit")[1], tileB);
      assert.equal(tile2.getAttribute("aria-valuenow"), "55");
      assert.equal(env.document.activeElement, tileB);

      tileB.blur(null);
      const tile3 = root.querySelector(".codex-limit")!;
      assert.equal(
        tile3.getAttribute("aria-valuenow"),
        "30",
        `${kind}: deferred update must commit once focus leaves body`,
      );

      // 4) destroy() detaches focusout / popover listeners and prevents post-destroy DOM mutations
      tile3.dispatchEvent(new FakeEvent("mouseenter"));
      tile3.focus();
      renderVal(12);
      assert.equal(tile3.getAttribute("aria-valuenow"), "30");
      destroyView();
      tile3.blur(null);
      tile3.dispatchEvent(new FakeEvent("mouseleave"));
      renderVal(9);
      assert.equal(
        root.querySelector(".codex-limit"),
        tile3,
        `${kind}: post-destroy blur/hide/update must not mutate DOM`,
      );
      assert.equal(tile3.getAttribute("aria-valuenow"), "30");
    });
  }
});

