import assert from "node:assert/strict";
import fs from "node:fs";
import { describe, it } from "node:test";
import {
  FOCUS_RECHECK_MIN_GAP_MS,
  createLifecycleController,
  dispatchHostMessage,
  type LifecycleController,
  type LifecycleControllerDeps,
  type LifecycleDocument,
  type LifecycleState,
  type LifecycleWindow,
  type WakeRefreshOptions,
} from "../src/lifecycle.ts";
import {
  ANTIGRAVITY_LOADING_POLL_MS,
  CODEX_PENDING_POLL_MS,
  HEALTHY_POLL_MS,
  TIMER_DRIFT_WAKE_THRESHOLD_MS,
  UNHEALTHY_BACKOFF_MS,
} from "../src/state.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import { type AntigravitySubscriptionState, type SettingsSnapshot } from "../src/types.ts";

type ListenerFn = (event: unknown) => void;

const ACTIVE_SNAPSHOT_RAW: unknown = JSON.parse(
  fs.readFileSync(
    new URL("./fixtures/settings_snapshot_active.json", import.meta.url),
    "utf8",
  ),
);

function makeSnapshot(opts: {
  reachable?: boolean;
  codexLoginPending?: boolean;
  codexAuthenticated?: boolean;
  antigravitySubscriptionState?: AntigravitySubscriptionState | null;
  withAntigravitySubscription?: boolean;
} = {}): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(structuredClone(ACTIVE_SNAPSHOT_RAW));
  if (parsed === null) {
    throw new Error("Expected valid settings snapshot fixture");
  }
  return {
    ...parsed,
    proxy: {
      ...parsed.proxy,
      reachable: opts.reachable ?? true,
    },
    codex_login_pending: opts.codexLoginPending ?? false,
    antigravity_subscription: opts.withAntigravitySubscription
      ? {
          tier_name: "Google AI Pro",
          email: null,
          groups: [
            {
              display_name: "Gemini",
              buckets: [
                { window: "5h", remaining_fraction: 0.9, resets_at_ms: null, disabled: false },
              ],
            },
          ],
        }
      : null,
    antigravity_subscription_state: opts.antigravitySubscriptionState ?? null,
    config: {
      ...parsed.config,
      providers: {
        ...parsed.config.providers,
        codex: {
          ...parsed.config.providers.codex,
          authenticated: opts.codexAuthenticated ?? false,
        },
      },
    },
  };
}

interface ScheduledTimer {
  id: number;
  cb: () => void;
  delay: number;
  cleared: boolean;
}

class FakeEventBus {
  private readonly listeners = new Map<string, Set<ListenerFn>>();

  add(type: string, listener: ListenerFn): void {
    let bucket = this.listeners.get(type);
    if (!bucket) {
      bucket = new Set<ListenerFn>();
      this.listeners.set(type, bucket);
    }
    bucket.add(listener);
  }

  remove(type: string, listener: ListenerFn): void {
    const bucket = this.listeners.get(type);
    if (!bucket) return;
    bucket.delete(listener);
    if (bucket.size === 0) {
      this.listeners.delete(type);
    }
  }

  dispatch(type: string, event: unknown = {}): void {
    const bucket = this.listeners.get(type);
    if (!bucket) return;
    for (const listener of Array.from(bucket)) {
      listener(event);
    }
  }

  count(type?: string): number {
    if (type !== undefined) {
      return this.listeners.get(type)?.size ?? 0;
    }
    let total = 0;
    for (const bucket of this.listeners.values()) {
      total += bucket.size;
    }
    return total;
  }
}

interface HarnessOptions {
  state?: Partial<LifecycleState>;
  enableHostMessages?: boolean;
  includeRemoveEventListener?: boolean;
  withEscapeHandler?: boolean;
  hidden?: boolean;
  initialNowMs?: number;
  focusRecheckMinGapMs?: number;
}

interface RefreshCall {
  isBackgroundPoll: boolean;
  wakeOpts: WakeRefreshOptions | undefined;
}

interface LifecycleHarness {
  state: LifecycleState;
  controller: LifecycleController;
  winEvents: FakeEventBus;
  docEvents: FakeEventBus;
  setHidden: (hidden: boolean) => void;
  now: () => number;
  advance: (ms: number) => void;
  timers: ScheduledTimer[];
  activeTimers: () => ScheduledTimer[];
  clearedIds: number[];
  refreshes: RefreshCall[];
  wakes: number[];
  pageHides: boolean[];
  destroys: number[];
  hostThemes: Array<"dark" | "light">;
  hostRefreshes: number[];
  escapes: number[];
  appliedCssVars: Array<[string, string]>;
}

function createHarness(opts: HarnessOptions = {}): LifecycleHarness {
  let currentNowMs = opts.initialNowMs ?? 1_000_000;
  let hidden = opts.hidden ?? false;
  let nextTimerId = 1;

  const timers: ScheduledTimer[] = [];
  const clearedIds: number[] = [];
  const winEvents = new FakeEventBus();
  const docEvents = new FakeEventBus();
  const appliedCssVars: Array<[string, string]> = [];

  const includeRemove = opts.includeRemoveEventListener ?? true;

  const win: LifecycleWindow = {
    setTimeout(cb: () => void, delay = 0): number {
      const id = nextTimerId++;
      timers.push({ id, cb, delay, cleared: false });
      return id;
    },
    clearTimeout(id: number): void {
      clearedIds.push(id);
      const entry = timers.find((t) => t.id === id);
      if (entry) {
        entry.cleared = true;
      }
    },
    addEventListener(type: string, listener: ListenerFn): void {
      winEvents.add(type, listener);
    },
    ...(includeRemove
      ? {
          removeEventListener(type: string, listener: ListenerFn): void {
            winEvents.remove(type, listener);
          },
        }
      : {}),
  };

  const doc: LifecycleDocument = {
    get hidden(): boolean {
      return hidden;
    },
    documentElement: {
      style: {
        setProperty(name: string, value: string): void {
          appliedCssVars.push([name, value]);
        },
      },
    },
    addEventListener(type: string, listener: ListenerFn): void {
      docEvents.add(type, listener);
    },
    ...(includeRemove
      ? {
          removeEventListener(type: string, listener: ListenerFn): void {
            docEvents.remove(type, listener);
          },
        }
      : {}),
  };

  const state: LifecycleState = {
    connected: true,
    standalone: false,
    sidecarStatus: "connected",
    snapshot: makeSnapshot(),
    unhealthyStreak: 0,
    codexAuthorizeUrl: null,
    ...opts.state,
  };

  const refreshes: RefreshCall[] = [];
  const wakes: number[] = [];
  const pageHides: boolean[] = [];
  const destroys: number[] = [];
  const hostThemes: Array<"dark" | "light"> = [];
  const hostRefreshes: number[] = [];
  const escapes: number[] = [];

  const deps: LifecycleControllerDeps = {
    state,
    enableHostMessages: opts.enableHostMessages ?? true,
    onRefresh(isBackgroundPoll: boolean, wakeOpts?: WakeRefreshOptions): void {
      refreshes.push({ isBackgroundPoll, wakeOpts });
    },
    onWake(): void {
      wakes.push(currentNowMs);
    },
    onPageHide(persisted: boolean): void {
      pageHides.push(persisted);
    },
    onDestroy(): void {
      destroys.push(currentNowMs);
    },
    onHostTheme(theme: "dark" | "light"): void {
      hostThemes.push(theme);
    },
    onHostRefresh(): void {
      hostRefreshes.push(currentNowMs);
    },
    ...(opts.withEscapeHandler === false
      ? {}
      : {
          onEscapeKey(): void {
            escapes.push(currentNowMs);
          },
        }),
    win,
    doc,
    nowMs: () => currentNowMs,
    ...(opts.focusRecheckMinGapMs !== undefined
      ? { focusRecheckMinGapMs: opts.focusRecheckMinGapMs }
      : {}),
  };

  const controller = createLifecycleController(deps);

  return {
    state,
    controller,
    winEvents,
    docEvents,
    setHidden(nextHidden: boolean): void {
      hidden = nextHidden;
    },
    now: () => currentNowMs,
    advance(ms: number): void {
      currentNowMs += ms;
    },
    timers,
    activeTimers: () => timers.filter((t) => !t.cleared),
    clearedIds,
    refreshes,
    wakes,
    pageHides,
    destroys,
    hostThemes,
    hostRefreshes,
    escapes,
    appliedCssVars,
  };
}

describe("ui/src/lifecycle.ts lifecycle controller", () => {
  it("enforces polling schedule guards, single-timer replacement, pollEpoch rejection, markPollCompleted, and clearPollTimer", () => {
    const h = createHarness({ initialNowMs: 50_000 });

    // Schedule guardrails: skip when disconnected, standalone, hidden, or session_expired.
    h.state.connected = false;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, 0);

    h.state.connected = true;
    h.state.standalone = true;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, 0);

    h.state.standalone = false;
    h.setHidden(true);
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, 0);

    h.setHidden(false);
    h.state.sidecarStatus = "session_expired";
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, 0);

    // Healthy cadence (10s) and single-timer replacement + pollEpoch stale-callback rejection.
    h.state.sidecarStatus = "connected";
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, 1);
    assert.equal(h.timers[0].delay, HEALTHY_POLL_MS);

    const staleTimer = h.timers[0];
    // Codex pending via snapshot flag -> 2s cadence, replacing the previous timer.
    h.state.snapshot = makeSnapshot({ codexLoginPending: true });
    h.controller.scheduleNextPoll();
    assert.equal(staleTimer.cleared, true);
    assert.deepEqual(h.clearedIds, [staleTimer.id]);
    assert.equal(h.activeTimers().length, 1);
    assert.equal(h.timers[1].delay, CODEX_PENDING_POLL_MS);

    // Even if a custom timer implementation invokes the cancelled callback, pollEpoch ignores it.
    staleTimer.cb();
    assert.equal(h.refreshes.length, 0);

    // Codex pending via codexAuthorizeUrl when not yet authenticated -> 2s cadence.
    h.state.snapshot = makeSnapshot({
      codexLoginPending: false,
      codexAuthenticated: false,
    });
    h.state.codexAuthorizeUrl = "https://auth.example.test/codex";
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, CODEX_PENDING_POLL_MS);

    // Once authenticated with codex_login_pending=false, cadence returns to 10s.
    h.state.snapshot = makeSnapshot({
      codexLoginPending: false,
      codexAuthenticated: true,
    });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, HEALTHY_POLL_MS);

    // Unhealthy backoff schedule when proxy is unreachable.
    h.state.codexAuthorizeUrl = null;
    h.state.snapshot = makeSnapshot({ reachable: false });
    h.state.unhealthyStreak = 1;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, UNHEALTHY_BACKOFF_MS[0]);

    h.state.unhealthyStreak = 2;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, UNHEALTHY_BACKOFF_MS[1]);

    h.state.unhealthyStreak = 5;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, UNHEALTHY_BACKOFF_MS[2]);

    // clearPollTimer cancels pending timer, is idempotent, and rejects stale callback via pollEpoch.
    const toClear = h.timers.at(-1)!;
    const clearedBefore = h.clearedIds.length;
    h.controller.clearPollTimer();
    h.controller.clearPollTimer();
    assert.equal(toClear.cleared, true);
    assert.equal(h.clearedIds.length, clearedBefore + 1);
    assert.equal(h.activeTimers().length, 0);
    toClear.cb();
    assert.equal(h.refreshes.length, 0);

    // Firing-time guards: state flips after scheduling suppress onRefresh.
    h.state.snapshot = makeSnapshot({ reachable: true });
    h.state.unhealthyStreak = 0;
    const firingGuardMutations: Array<{ mutate: () => void; restore: () => void }> = [
      {
        mutate: () => {
          h.state.connected = false;
        },
        restore: () => {
          h.state.connected = true;
        },
      },
      {
        mutate: () => {
          h.state.standalone = true;
        },
        restore: () => {
          h.state.standalone = false;
        },
      },
      {
        mutate: () => {
          h.setHidden(true);
        },
        restore: () => {
          h.setHidden(false);
        },
      },
      {
        mutate: () => {
          h.state.sidecarStatus = "session_expired";
        },
        restore: () => {
          h.state.sidecarStatus = "connected";
        },
      },
    ];
    for (const guard of firingGuardMutations) {
      h.controller.scheduleNextPoll();
      const pending = h.timers.at(-1)!;
      guard.mutate();
      pending.cb();
      assert.equal(h.refreshes.length, 0);
      guard.restore();
    }

    // markPollCompleted(atMs?) uses explicit finite atMs or falls back to injected nowMs().
    h.controller.markPollCompleted(h.now() - FOCUS_RECHECK_MIN_GAP_MS);
    h.controller.triggerWakeRecheck(false);
    assert.equal(h.refreshes.length, 1);

    h.controller.markPollCompleted(); // uses now() = 50_000
    h.advance(FOCUS_RECHECK_MIN_GAP_MS - 1);
    h.controller.triggerWakeRecheck(false);
    assert.equal(h.refreshes.length, 1); // throttled inside gap

    // Non-finite atMs falls back to now(), resetting the gap window to current clock.
    h.controller.markPollCompleted(Number.NaN);
    h.advance(500);
    h.controller.triggerWakeRecheck(false);
    assert.equal(h.refreshes.length, 1);

    h.controller.markPollCompleted(Number.POSITIVE_INFINITY);
    h.advance(FOCUS_RECHECK_MIN_GAP_MS);
    h.controller.triggerWakeRecheck(false);
    assert.equal(h.refreshes.length, 2);

    // Destroyed controller refuses to schedule polls.
    h.controller.destroy();
    const countAfterDestroy = h.timers.length;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.length, countAfterDestroy);
  });

  it("scheduleNextPoll uses ANTIGRAVITY_LOADING_POLL_MS (1s) while cold-loading, returns to 10s on ready/unavailable/null, and preserves codex/unhealthy priority", () => {
    const h = createHarness({ initialNowMs: 70_000 });

    // Cold loading -> 1_000ms
    h.state.snapshot = makeSnapshot({ antigravitySubscriptionState: "loading" });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, ANTIGRAVITY_LOADING_POLL_MS);

    // codexLoginPending (2_000ms) takes priority over antigravityLoading
    h.state.snapshot = makeSnapshot({
      codexLoginPending: true,
      antigravitySubscriptionState: "loading",
    });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, CODEX_PENDING_POLL_MS);

    // UNHEALTHY_BACKOFF_MS takes priority when unreachable or unhealthyStreak > 0
    h.state.snapshot = makeSnapshot({
      reachable: false,
      antigravitySubscriptionState: "loading",
    });
    h.state.unhealthyStreak = 2;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, UNHEALTHY_BACKOFF_MS[1]);

    h.state.snapshot = makeSnapshot({
      reachable: true,
      antigravitySubscriptionState: "loading",
    });
    h.state.unhealthyStreak = 1;
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, UNHEALTHY_BACKOFF_MS[0]);

    // Healthy again, resolves to ready -> 10_000ms
    h.state.unhealthyStreak = 0;
    h.state.snapshot = makeSnapshot({
      withAntigravitySubscription: true,
      antigravitySubscriptionState: "ready",
    });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, HEALTHY_POLL_MS);

    // Even if state says loading while cached subscription is already present -> 10_000ms
    h.state.snapshot = makeSnapshot({
      withAntigravitySubscription: true,
      antigravitySubscriptionState: "loading",
    });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, HEALTHY_POLL_MS);

    // Unavailable or null -> 10_000ms
    h.state.snapshot = makeSnapshot({ antigravitySubscriptionState: "unavailable" });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, HEALTHY_POLL_MS);

    h.state.snapshot = makeSnapshot({ antigravitySubscriptionState: null });
    h.controller.scheduleNextPoll();
    assert.equal(h.timers.at(-1)?.delay, HEALTHY_POLL_MS);

    h.controller.destroy();
  });

  it("distinguishes normal poll ticks from timer-drift wake rechecks", () => {
    const h = createHarness({ initialNowMs: 100_000 });

    // Normal poll firing right on schedule -> wakeOpts is undefined.
    h.controller.scheduleNextPoll();
    const first = h.timers.at(-1)!;
    assert.equal(first.delay, HEALTHY_POLL_MS);
    h.advance(HEALTHY_POLL_MS);
    first.cb();
    assert.deepEqual(h.refreshes, [{ isBackgroundPoll: true, wakeOpts: undefined }]);

    // Firing exactly at the drift threshold boundary is still a normal poll (strict >).
    h.controller.scheduleNextPoll();
    const boundary = h.timers.at(-1)!;
    h.advance(HEALTHY_POLL_MS + TIMER_DRIFT_WAKE_THRESHOLD_MS);
    boundary.cb();
    assert.deepEqual(h.refreshes[1], { isBackgroundPoll: true, wakeOpts: undefined });

    // Firing past delay + threshold signals system sleep/wake drift -> { wake: true }.
    h.controller.scheduleNextPoll();
    const drifted = h.timers.at(-1)!;
    h.advance(HEALTHY_POLL_MS + TIMER_DRIFT_WAKE_THRESHOLD_MS + 1);
    drifted.cb();
    assert.deepEqual(h.refreshes[2], { isBackgroundPoll: true, wakeOpts: { wake: true } });
  });

  it("handles visibilitychange, focus debouncing, online bypass, and bfcache pageshow wakes", () => {
    assert.equal(FOCUS_RECHECK_MIN_GAP_MS, 2_000);
    const h = createHarness({ initialNowMs: 200_000 });

    // visibilitychange -> hidden clears pending poll timer and triggers no wake/refresh.
    h.controller.scheduleNextPoll();
    assert.equal(h.activeTimers().length, 1);
    h.setHidden(true);
    h.docEvents.dispatch("visibilitychange");
    assert.equal(h.activeTimers().length, 0);
    assert.equal(h.wakes.length, 0);
    assert.equal(h.refreshes.length, 0);

    // visibilitychange -> visible after >= FOCUS_RECHECK_MIN_GAP_MS triggers wake + immediate refresh.
    h.setHidden(false);
    h.docEvents.dispatch("visibilitychange");
    assert.equal(h.wakes.length, 1);
    assert.deepEqual(h.refreshes, [{ isBackgroundPoll: true, wakeOpts: { wake: true } }]);

    // Inside FOCUS_RECHECK_MIN_GAP_MS after poll completion, focus calls onWake() and reschedules without refreshing.
    h.controller.markPollCompleted();
    h.advance(FOCUS_RECHECK_MIN_GAP_MS - 1);
    h.winEvents.dispatch("focus");
    assert.equal(h.wakes.length, 2);
    assert.equal(h.refreshes.length, 1);
    assert.equal(h.activeTimers().length, 1);

    // Once gap reaches FOCUS_RECHECK_MIN_GAP_MS, focus refreshes immediately.
    h.advance(1);
    h.winEvents.dispatch("focus");
    assert.equal(h.wakes.length, 3);
    assert.deepEqual(h.refreshes[1], { isBackgroundPoll: true, wakeOpts: { wake: true } });

    // online bypasses the 2s debounce window immediately after markPollCompleted().
    h.controller.markPollCompleted();
    h.advance(10);
    h.winEvents.dispatch("online");
    assert.equal(h.wakes.length, 4);
    assert.deepEqual(h.refreshes[2], {
      isBackgroundPoll: true,
      wakeOpts: { wake: true, online: true },
    });

    // pageshow ignores persisted: false and triggers wake on persisted: true.
    h.winEvents.dispatch("pageshow", { persisted: false });
    assert.equal(h.wakes.length, 4);
    assert.equal(h.refreshes.length, 3);

    h.advance(FOCUS_RECHECK_MIN_GAP_MS);
    h.winEvents.dispatch("pageshow", { persisted: true });
    assert.equal(h.wakes.length, 5);
    assert.deepEqual(h.refreshes[3], { isBackgroundPoll: true, wakeOpts: { wake: true } });

    // Wake events no-op when hidden or session_expired or standalone or disconnected.
    h.setHidden(true);
    h.winEvents.dispatch("focus");
    h.winEvents.dispatch("online");
    h.winEvents.dispatch("pageshow", { persisted: true });
    assert.equal(h.wakes.length, 5);

    h.setHidden(false);
    h.state.sidecarStatus = "session_expired";
    h.winEvents.dispatch("online");
    assert.equal(h.wakes.length, 5);

    h.state.sidecarStatus = "connected";
    h.state.standalone = true;
    h.winEvents.dispatch("online");
    assert.equal(h.wakes.length, 5);

    h.state.standalone = false;
    h.state.connected = false;
    h.winEvents.dispatch("online");
    assert.equal(h.wakes.length, 5);
  });

  it("handles pagehide bfcache pause vs permanent teardown and suppresses all post-destroy events", () => {
    // 1. With removeEventListener present: bfcache pause + resume, then permanent teardown.
    const h = createHarness({ initialNowMs: 300_000, includeRemoveEventListener: true });
    assert.ok(h.winEvents.count() > 0);
    assert.ok(h.docEvents.count() > 0);

    h.controller.scheduleNextPoll();
    assert.equal(h.activeTimers().length, 1);

    // pagehide with persisted: true pauses polling without destroying or detaching listeners.
    h.winEvents.dispatch("pagehide", { persisted: true });
    assert.equal(h.activeTimers().length, 0);
    assert.deepEqual(h.pageHides, [true]);
    assert.equal(h.controller.isDestroyed(), false);
    assert.equal(h.destroys.length, 0);

    // pageshow with persisted: true resumes wake recheck.
    h.winEvents.dispatch("pageshow", { persisted: true });
    assert.equal(h.wakes.length, 1);
    assert.equal(h.refreshes.length, 1);

    // pagehide with persisted: false tears down permanently and detaches every listener.
    h.controller.scheduleNextPoll();
    assert.equal(h.activeTimers().length, 1);
    h.winEvents.dispatch("pagehide", { persisted: false });
    assert.equal(h.activeTimers().length, 0);
    assert.deepEqual(h.pageHides, [true, false]);
    assert.equal(h.controller.isDestroyed(), true);
    assert.equal(h.destroys.length, 1);
    assert.equal(h.winEvents.count(), 0);
    assert.equal(h.docEvents.count(), 0);

    // Repeated destroy() is idempotent.
    h.controller.destroy();
    assert.equal(h.destroys.length, 1);

    // 2. Without removeEventListener (matching main.ts test harnesses): no throw + uniform post-destroy suppression.
    const noRemove = createHarness({
      initialNowMs: 400_000,
      includeRemoveEventListener: false,
      enableHostMessages: true,
    });
    noRemove.controller.scheduleNextPoll();
    const pendingBeforeDestroy = noRemove.timers.at(-1)!;

    assert.doesNotThrow(() => {
      noRemove.winEvents.dispatch("pagehide", { persisted: false });
    });
    assert.equal(noRemove.controller.isDestroyed(), true);
    assert.deepEqual(noRemove.pageHides, [false]);
    assert.equal(noRemove.destroys.length, 1);

    // Listeners remain registered on the mock bus, yet every post-destroy event is suppressed.
    noRemove.winEvents.dispatch("pagehide", { persisted: false });
    noRemove.winEvents.dispatch("pagehide", { persisted: true });
    noRemove.winEvents.dispatch("pageshow", { persisted: true });
    noRemove.docEvents.dispatch("visibilitychange");
    noRemove.winEvents.dispatch("focus");
    noRemove.winEvents.dispatch("online");
    noRemove.docEvents.dispatch("keydown", { key: "Escape" });
    noRemove.winEvents.dispatch("message", { data: { type: "companion-refresh" } });
    noRemove.winEvents.dispatch("message", {
      data: { type: "theme-change", payload: { cssVariables: { "--background": "#121316" } } },
    });
    pendingBeforeDestroy.cb();
    noRemove.controller.triggerWakeRecheck(true);
    noRemove.controller.scheduleNextPoll();

    assert.deepEqual(noRemove.pageHides, [false]);
    assert.equal(noRemove.destroys.length, 1);
    assert.equal(noRemove.wakes.length, 0);
    assert.equal(noRemove.refreshes.length, 0);
    assert.equal(noRemove.escapes.length, 0);
    assert.equal(noRemove.hostRefreshes.length, 0);
    assert.equal(noRemove.hostThemes.length, 0);
    assert.equal(noRemove.appliedCssVars.length, 0);
  });

  it("delegates Escape keydown events, ignores non-Escape keys, and respects optional onEscapeKey", () => {
    const h = createHarness({ withEscapeHandler: true });
    assert.equal(h.docEvents.count("keydown"), 1);

    h.docEvents.dispatch("keydown", { key: "Enter" });
    h.docEvents.dispatch("keydown", { key: "ArrowRight" });
    h.docEvents.dispatch("keydown", { key: "a" });
    h.docEvents.dispatch("keydown", null);
    assert.equal(h.escapes.length, 0);

    h.docEvents.dispatch("keydown", { key: "Escape" });
    assert.equal(h.escapes.length, 1);

    h.controller.destroy();
    h.docEvents.dispatch("keydown", { key: "Escape" });
    assert.equal(h.escapes.length, 1);

    // Omitting onEscapeKey does not attach a keydown listener.
    const withoutEscape = createHarness({ withEscapeHandler: false });
    assert.equal(withoutEscape.docEvents.count("keydown"), 0);
  });

  it("sanitizes host postMessage payloads in dispatchHostMessage and gates listener via enableHostMessages", () => {
    const applied: Array<[string, string]> = [];
    const themes: Array<"dark" | "light"> = [];
    let refreshCount = 0;

    const handlers = {
      applyCssVar(key: string, value: string): void {
        applied.push([key, value]);
      },
      onHostTheme(theme: "dark" | "light"): void {
        themes.push(theme);
      },
      onHostRefresh(): void {
        refreshCount += 1;
      },
    };

    // Non-object / unknown / malformed payloads are safely ignored without throwing.
    for (const payload of [
      null,
      undefined,
      "theme-change",
      42,
      true,
      [],
      {},
      { type: "unknown-event" },
      { type: "theme-change" },
      { type: "theme-change", payload: null },
      { type: "theme-change", payload: { cssVariables: null } },
      { type: "theme-change", payload: { cssVariables: "#111111" } },
      { type: "theme-change", payload: { cssVariables: ["--background", "#111111"] } },
    ]) {
      assert.doesNotThrow(() => dispatchHostMessage(payload, handlers));
    }
    assert.equal(applied.length, 0);
    assert.equal(themes.length, 0);
    assert.equal(refreshCount, 0);

    // Non-string --background alone must not throw inside inferThemeFromCssVars and emits no theme.
    assert.doesNotThrow(() =>
      dispatchHostMessage(
        { type: "theme-change", payload: { cssVariables: { "--background": 123 } } },
        handlers,
      ),
    );
    assert.equal(applied.length, 0);
    assert.equal(themes.length, 0);

    // Mixed valid/invalid cssVariables: applies only --* string entries and infers theme from sanitizedVars.
    assert.doesNotThrow(() =>
      dispatchHostMessage(
        {
          type: "theme-change",
          payload: {
            cssVariables: {
              "--background": 123,
              "--color-background-primary": "#121316",
              "--accent": "#4f8cff",
              background: "#ffffff",
              "--null-val": null,
              "--obj-val": { nested: true },
            },
          },
        },
        handlers,
      ),
    );
    assert.deepEqual(applied, [
      ["--color-background-primary", "#121316"],
      ["--accent", "#4f8cff"],
    ]);
    assert.deepEqual(themes, ["dark"]);

    // Light theme inference + companion-refresh dispatch.
    dispatchHostMessage(
      {
        type: "theme-change",
        payload: { cssVariables: { "--background": "rgb(250, 250, 250)" } },
      },
      handlers,
    );
    assert.deepEqual(themes, ["dark", "light"]);

    dispatchHostMessage({ type: "companion-refresh" }, handlers);
    assert.equal(refreshCount, 1);

    // Controller enableHostMessages: false does not attach a window "message" listener.
    const disabled = createHarness({ enableHostMessages: false });
    assert.equal(disabled.winEvents.count("message"), 0);
    disabled.winEvents.dispatch("message", { data: { type: "companion-refresh" } });
    assert.equal(disabled.hostRefreshes.length, 0);

    // Controller enableHostMessages: true attaches listener and forwards sanitized events.
    const enabled = createHarness({ enableHostMessages: true });
    assert.equal(enabled.winEvents.count("message"), 1);
    assert.doesNotThrow(() => {
      enabled.winEvents.dispatch("message", {
        data: {
          type: "theme-change",
          payload: {
            cssVariables: {
              "--background": 123,
              "--vscode-sideBar-background": "#f8f9fa",
              color: "red",
            },
          },
        },
      });
    });
    assert.deepEqual(enabled.appliedCssVars, [["--vscode-sideBar-background", "#f8f9fa"]]);
    assert.deepEqual(enabled.hostThemes, ["light"]);

    enabled.winEvents.dispatch("message", { data: { type: "companion-refresh" } });
    assert.equal(enabled.hostRefreshes.length, 1);
  });
});
