import assert from "node:assert/strict";
import fs from "node:fs";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createAntigravityCard } from "../src/antigravity_quota.ts";
import { buildBannerNode, computeBannerSignature } from "../src/banners.ts";
import {
  buildQuotaRow,
  createCodexLimitsView,
  createOllamaLimitsView,
} from "../src/codex_limits.ts";
import {
  createBrandMarkSvg,
  createToastController,
  createTooltipController,
} from "../src/dom.ts";
import { createFooterController } from "../src/footer.ts";
import {
  applyVisibleCallWindow,
  buildMonitorView,
  computeMonitorSignature,
  resetMonitorTotalsGuard,
  computeVisibleCallWindow,
  createMonitorController,
} from "../src/monitor.ts";
import { formatCodexStatusBadge } from "../src/codex_settings.ts";
import { createSettingsView } from "../src/settings.ts";
import { getModelListPrice } from "../src/pricing.ts";
import {
  CURATED_CODEX_MODEL_CATALOG,
  CURATED_MODEL_CATALOG,
  CURATED_OLLAMA_MODEL_CATALOG,
} from "../src/catalogs.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import {
  type AppState,
  type SettingsSnapshot,
  type UsageBucket,
  type UsageRange,
  type UsageSummary,
} from "../src/types.ts";
import { parseUsageSummary } from "../src/usage_decoders.ts";
import { buildUsageView, computeUsageSignature, createUsageController } from "../src/usage.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

function loadFixture<T>(name: string): T {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as T;
}

function loadActiveSnapshot(): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(loadFixture("settings_snapshot_active.json"));
  assert.ok(parsed !== null);
  return parsed;
}

function loadOfflineSnapshot(): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(loadFixture("settings_snapshot_day0_offline.json"));
  assert.ok(parsed !== null);
  return parsed;
}

function loadUsage7d(): UsageSummary {
  const parsed = parseUsageSummary(loadFixture("usage_summary_7d.json"));
  assert.ok(parsed !== null);
  return parsed;
}

/** Fixture-only mirror: legacy fixtures describe a session through `stats`, so this copies
 * those numbers into a `session_usage` block to keep the old DOM assertions meaningful.
 * It must never be used to build a payload for a new test — write a log-shaped
 * `session_usage` instead, or a fold total can creep back into a rendered number. */
function legacySessionUsageFromFold(stats: SettingsSnapshot["stats"]): SettingsSnapshot["session_usage"] {
  if (!stats) return null;
  const usage = stats.usage;
  const input = Math.max(0, usage.prompt_tokens);
  const cached = Math.min(input, Math.max(0, usage.cached_tokens));
  const byModel = stats.by_model ?? [];
  const isSubagent =
    byModel.length > 0 &&
    byModel.every(
      (row) => row.subagent != null && (row.subagent.requests ?? 0) >= (row.requests ?? 0),
    );
  return {
    scope: {
      conversation_id: "test-conversation",
      root_conversation_id: "test-root-conversation",
      is_subagent: isSubagent,
      conversation_count: 1,
      since_utc: null,
    },
    totals: {
      requests: usage.requests,
      input,
      cached,
      output: usage.output_tokens,
      reasoning: usage.reasoning_tokens,
      cache_hit_ratio: usage.cache_hit_ratio,
    },
    by_model: byModel,
    generated_at_utc: "2026-05-15T10:00:00Z",
    last_persisted_at_utc: "2026-05-15T10:00:00Z",
  };
}

function makeState(overrides: Partial<AppState> = {}): AppState {
  const base = {
    connected: true,
    standalone: false,
    hydratedFromInitialResult: true,
    initialTabApplied: true,
    tabPinnedByUser: false,
    activeTab: "monitor",
    snapshot: loadActiveSnapshot(),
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

    usageRange: "7d",
    usageUnit: "usd",
    usageGroup: "model",
    usageSummary: null,
    usageLoading: false,
    usageError: null,
    usageEpoch: 0,

    toastMessage: null,
    ...overrides,
  } as AppState;
  const state = base;
  if (state.snapshot && state.snapshot.session_usage == null) {
    state.snapshot = { ...state.snapshot, session_usage: legacySessionUsageFromFold(state.snapshot.stats) };
  }
  return state;
}

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("buildBannerNode priority queue & interactions", () => {
  const noopActions = () => {
    const calls = {
      recheck: 0,
      enableProxy: 0,
      dismissCatalog: 0,
      reloadPanel: 0,
      reopen: 0,
      cancelReopen: 0,
      toasts: [] as string[],
    };
    return {
      calls,
      actions: {
        onRecheck: () => {
          calls.recheck += 1;
        },
        onEnableProxy: () => {
          calls.enableProxy += 1;
        },
        onDismissCatalogReminder: () => {
          calls.dismissCatalog += 1;
        },
        onToast: (msg: string) => {
          calls.toasts.push(msg);
        },
        onReloadPanel: () => {
          calls.reloadPanel += 1;
        },
        onReopenWithCompanion: () => {
          calls.reopen += 1;
        },
        onCancelReopen: () => {
          calls.cancelReopen += 1;
        },
      },
    };
  };

  it("Windows !hybrid_active offers one-click Reopen with Companion, manual steps, and a cancellable pending state", () => {
    const { actions, calls } = noopActions();
    const base = loadActiveSnapshot();
    const winIdle: SettingsSnapshot = {
      ...base,
      platform: "windows",
      reopen_pending: false,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, hybrid_active: false }
        : null,
    };

    // Idle: explains why and offers the one-click fix
    const idle = buildBannerNode(makeState({ snapshot: winIdle }), actions) as unknown as FakeElement;
    assert.equal(idle.tagName, "ASIDE");
    assert.equal(idle.className, "banner warn");
    assert.equal(idle.getAttribute("aria-label"), "Reopen Antigravity");
    assert.equal(idle.querySelector("b")?.textContent, "Your enabled models aren't loaded yet");
    assert.equal(
      idle.querySelector(".sub")?.textContent,
      "This Antigravity window was opened from the taskbar or the regular Antigravity shortcut, which skips Companion.",
    );
    assert.equal(idle.textContent.includes("Reopen Antigravity via Companion shortcut"), false);
    const buttons = idle.querySelectorAll("button");
    assert.equal(buttons.length, 1);
    const reopenBtn = buttons[0];
    assert.equal(reopenBtn.textContent, "Reopen with Companion");
    assert.equal(reopenBtn.className, "btn btn-primary btn-sm");
    assert.equal(reopenBtn.disabled, false);
    reopenBtn.click();
    assert.equal(calls.reopen, 1);

    // Manual fallback lives in a collapsed native <details>
    const details = idle.querySelector("details");
    assert.ok(details);
    assert.equal(details.getAttribute("open"), null);
    assert.ok(details.querySelector("summary")?.textContent.includes("Prefer to do it yourself?"));
    const steps = details.querySelectorAll("li").map((li) => li.textContent);
    assert.deepEqual(steps, [
      "Fully quit Antigravity \u2014 File \u2192 Exit, or right-click its tray icon \u2192 Quit.",
      "Open Antigravity (Companion) from the Start Menu.",
      "Tip: right-click that shortcut \u2192 Pin to taskbar, and unpin the regular Antigravity icon so this doesn't happen again.",
    ]);

    // Write in flight (or disconnected) disables the action
    const busy = buildBannerNode(
      makeState({ snapshot: winIdle, reopenBusy: true }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(busy.querySelector("button")?.disabled, true);
    const otherWrite = buildBannerNode(
      makeState({ snapshot: winIdle, saving: true }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(otherWrite.querySelector("button")?.disabled, true);
    const offline = buildBannerNode(
      makeState({ snapshot: winIdle, connected: false }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(offline.querySelector("button")?.disabled, true);

    // Pending: helper is waiting for the user to quit; Cancel stops it
    const winPending: SettingsSnapshot = { ...winIdle, reopen_pending: true };
    const pending = buildBannerNode(makeState({ snapshot: winPending }), actions) as unknown as FakeElement;
    assert.equal(pending.className, "banner info");
    assert.equal(pending.getAttribute("role"), "status");
    assert.ok(pending.querySelector(".ic .spin"));
    assert.equal(pending.querySelector("b")?.textContent, "Waiting for Antigravity to quit\u2026");
    assert.equal(
      pending.querySelector(".sub")?.textContent,
      "Quit Antigravity (File \u2192 Exit or tray icon \u2192 Quit). Companion will reopen it with your models automatically.",
    );
    assert.equal(pending.querySelector("details"), null);
    const pendingButtons = pending.querySelectorAll("button");
    assert.equal(pendingButtons.length, 1);
    assert.equal(pendingButtons[0].textContent, "Cancel");
    assert.equal(pendingButtons[0].className, "btn btn-sm");
    pendingButtons[0].click();
    assert.equal(calls.cancelReopen, 1);
    const pendingBusy = buildBannerNode(
      makeState({ snapshot: winPending, reopenBusy: true }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(pendingBusy.querySelector("button")?.disabled, true);

    // Signature tracks pending + busy so the banner re-renders on each transition
    const sigs = new Set([
      computeBannerSignature(makeState({ snapshot: winIdle })),
      computeBannerSignature(makeState({ snapshot: winIdle, reopenBusy: true })),
      computeBannerSignature(makeState({ snapshot: winPending })),
      computeBannerSignature(makeState({ snapshot: winPending, reopenBusy: true })),
    ]);
    assert.equal(sigs.size, 4);

    // Hybrid active: banner disappears even if a stale pending flag lingers
    const winHybrid: SettingsSnapshot = {
      ...winPending,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, hybrid_active: true }
        : null,
    };
    assert.equal(buildBannerNode(makeState({ snapshot: winHybrid }), actions), null);
  });

  it("enforces Priority 0 session_expired (401) and disconnected sidecar banners even when a pre-sleep snapshot exists", () => {
    const { actions, calls } = noopActions();
    const offline = loadOfflineSnapshot();

    // Priority 0a: session_expired preempts manual_required & proxy_offline
    const expired = buildBannerNode(
      makeState({ snapshot: offline, sidecarStatus: "session_expired" }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(expired);
    assert.equal(expired.className, "banner warn");
    assert.equal(expired.getAttribute("role"), "alert");
    assert.ok(expired.textContent.includes("Session expired"));
    assert.ok(
      expired.textContent.includes(
        "Close and reopen the Antigravity Companion panel to reconnect with a fresh session token.",
      ),
    );
    const reloadBtn = expired.querySelector("button");
    assert.ok(reloadBtn);
    assert.equal(reloadBtn.textContent, "Reload panel");
    reloadBtn.click();
    assert.equal(calls.reloadPanel, 1);
    assert.equal(
      computeBannerSignature(makeState({ snapshot: offline, sidecarStatus: "session_expired" })),
      "session_expired",
    );

    // Priority 0b: disconnected preempts P1-P5 and wires Re-check
    const disc = buildBannerNode(
      makeState({ snapshot: offline, sidecarStatus: "disconnected", refreshing: false }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(disc);
    assert.equal(disc.className, "banner warn");
    assert.equal(disc.getAttribute("role"), "alert");
    assert.ok(disc.textContent.includes("Companion sidecar unreachable"));
    const recheckBtn = disc.querySelector("button");
    assert.ok(recheckBtn);
    assert.equal(recheckBtn.textContent, "Re-check");
    assert.equal(recheckBtn.disabled, false);
    recheckBtn.click();
    assert.equal(calls.recheck, 1);

    assert.notEqual(
      computeBannerSignature(makeState({ sidecarStatus: "disconnected", refreshing: false })),
      computeBannerSignature(makeState({ sidecarStatus: "disconnected", refreshing: true })),
    );
  });

  it("handles standalone, loadError + Re-check, and null snapshot", () => {
    const { actions, calls } = noopActions();

    const standalone = buildBannerNode(makeState({ standalone: true }), actions) as unknown as FakeElement;
    assert.ok(standalone);
    assert.equal(standalone.tagName, "ASIDE");
    assert.equal(standalone.getAttribute("role"), null);
    assert.equal(standalone.getAttribute("aria-label"), "Preview mode");
    assert.equal(standalone.className, "banner info");
    assert.ok(standalone.textContent.includes("Preview mode"));

    const errBanner = buildBannerNode(
      makeState({ snapshot: null, loadError: "Sidecar timeout", refreshing: false }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(errBanner);
    assert.equal(errBanner.getAttribute("role"), "alert");
    assert.ok(errBanner.textContent.includes("Unable to load companion state"));
    assert.ok(errBanner.textContent.includes("Sidecar timeout"));
    const retryBtn = errBanner.querySelector("button");
    assert.ok(retryBtn);
    assert.equal(retryBtn.disabled, false);
    retryBtn.click();
    assert.equal(calls.recheck, 1);

    const refreshingBanner = buildBannerNode(
      makeState({ snapshot: null, loadError: "Sidecar timeout", refreshing: true }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(refreshingBanner.querySelector("button")?.disabled, true);

    assert.equal(buildBannerNode(makeState({ snapshot: null, loadError: null }), actions), null);
  });

  it("enforces priority 1 (manual_required) over offline/disabled/!hybrid_active with Copy & Re-check", async () => {
    const { actions, calls } = noopActions();
    const offline = loadOfflineSnapshot(); // has manual_required + !reachable + !enabled + !hybrid_active
    let copiedText = "";
    env.mockClipboard(async (text) => {
      copiedText = text;
    });

    const node = buildBannerNode(makeState({ snapshot: offline }), actions) as unknown as FakeElement;
    assert.ok(node);
    assert.equal(node.getAttribute("role"), "status");
    assert.ok(node.textContent.includes("One manual step needed"));
    const code = node.querySelector("code");
    assert.ok(code && code.textContent.includes("env.sh"));

    const buttons = node.querySelectorAll("button");
    assert.equal(buttons.length, 2);
    const [copyBtn, recheckBtn] = buttons;
    assert.equal(copyBtn.textContent, "Copy");
    copyBtn.click();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(copiedText, offline.launcher_integration?.manual_snippet);
    assert.equal(copyBtn.textContent, "Copied");
    assert.equal(env.pendingTimerCount(), 1);
    env.flushTimers();
    assert.equal(copyBtn.textContent, "Copy");

    recheckBtn.click();
    assert.equal(calls.recheck, 1);

    // When clipboard fails and execCommand returns false, fires onToast fallback
    env.mockClipboard(async () => {
      throw new Error("denied");
    });
    env.document.execCommandResult = false;
    copyBtn.click();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(calls.toasts.length, 1);
    assert.ok(calls.toasts[0].includes("manually"));

    // Fallback snippet when manual_snippet is null
    const noSnippet: SettingsSnapshot = {
      ...offline,
      launcher_integration: offline.launcher_integration
        ? { ...offline.launcher_integration, manual_snippet: null }
        : null,
    };
    const fallbackNode = buildBannerNode(
      makeState({ snapshot: noSnippet }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(
      fallbackNode
        .querySelector("code")
        ?.textContent.includes('$HOME/.local/share/agy-companion/env.sh'),
    );
  });

  it("enforces priority 2 (!reachable) > priority 3 (Unix !enabled) > priority 4 (!hybrid_active Windows/Unix)", () => {
    const { actions, calls } = noopActions();
    const base = loadActiveSnapshot();

    // Priority 2: !reachable overrides !enabled & !hybrid_active
    const offlineDisabled: SettingsSnapshot = {
      ...base,
      proxy: { ...base.proxy, reachable: false },
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    const p2 = buildBannerNode(makeState({ snapshot: offlineDisabled }), actions) as unknown as FakeElement;
    assert.equal(p2.getAttribute("role"), "alert");
    assert.ok(p2.textContent.includes("Local proxy offline"));
    assert.ok(p2.textContent.includes("\u2318Q"));

    // Priority 3b (Journey 4b): Unix !enabled && !hybrid_active overrides !hybrid_active
    const unixDisabled: SettingsSnapshot = {
      ...base,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    const p3 = buildBannerNode(makeState({ snapshot: unixDisabled }), actions) as unknown as FakeElement;
    assert.equal(p3.getAttribute("role"), "status");
    assert.ok(p3.textContent.includes("Local proxy is disabled"));
    assert.ok(p3.textContent.includes("Your enabled models won't appear in Antigravity."));
    const enableBtn = p3.querySelector("button");
    assert.ok(enableBtn);
    assert.equal(enableBtn.textContent, "Re-enable proxy");
    enableBtn.click();
    assert.equal(calls.enableProxy, 1);

    // Priority 3a (Journey 4a): Unix !enabled && hybrid_active (disabled for next launch, still active this session)
    const unixDisabledHybrid: SettingsSnapshot = {
      ...base,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
        : null,
    };
    const p3Hybrid = buildBannerNode(
      makeState({ snapshot: unixDisabledHybrid }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(p3Hybrid.getAttribute("role"), "status");
    assert.ok(p3Hybrid.textContent.includes("Local proxy disabled for next launch"));
    assert.ok(
      p3Hybrid.textContent.includes(
        "Enabled models still work in this session, but won't load after you reopen Antigravity.",
      ),
    );
    const enableHybridBtn = p3Hybrid.querySelector("button");
    assert.ok(enableHybridBtn);
    assert.equal(enableHybridBtn.textContent, "Re-enable proxy");
    enableHybridBtn.click();
    assert.equal(calls.enableProxy, 2);

    const p3Busy = buildBannerNode(
      makeState({ snapshot: unixDisabled, updatingIntegration: true }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(p3Busy.querySelector("button")?.textContent, "Re-enabling\u2026");
    assert.equal(p3Busy.querySelector("button")?.disabled, true);

    // Priority 4a: Windows !hybrid_active (even when enabled: false) -> Companion shortcut banner
    const winNotHybrid: SettingsSnapshot = {
      ...base,
      platform: "windows",
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    const p4Win = buildBannerNode(makeState({ snapshot: winNotHybrid }), actions) as unknown as FakeElement;
    assert.equal(p4Win.tagName, "ASIDE");
    assert.equal(p4Win.getAttribute("role"), null);
    assert.equal(p4Win.getAttribute("aria-label"), "Reopen Antigravity");
    assert.ok(p4Win.textContent.includes("Your enabled models aren't loaded yet"));

    // Priority 4b: macOS enabled && !hybrid_active
    const macNotHybrid: SettingsSnapshot = {
      ...base,
      platform: "macos",
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    const p4Mac = buildBannerNode(makeState({ snapshot: macNotHybrid }), actions) as unknown as FakeElement;
    assert.equal(p4Mac.tagName, "ASIDE");
    assert.equal(p4Mac.getAttribute("role"), null);
    assert.equal(p4Mac.getAttribute("aria-label"), "Reopen Antigravity");
    assert.ok(p4Mac.textContent.includes("Quit (\u2318Q) and reopen Antigravity"));

    // Priority 4c: Linux enabled && !hybrid_active (no ⌘Q)
    const linuxNotHybrid: SettingsSnapshot = {
      ...macNotHybrid,
      platform: "linux",
    };
    const p4Linux = buildBannerNode(makeState({ snapshot: linuxNotHybrid }), actions) as unknown as FakeElement;
    assert.ok(p4Linux.textContent.includes("Quit and reopen Antigravity"));
    assert.equal(p4Linux.textContent.includes("\u2318Q"), false);

    // Healthy + hybrid_active (including with version_skew: true) -> null (no banner)
    assert.equal(buildBannerNode(makeState({ snapshot: base }), actions), null);
    assert.equal(
      buildBannerNode(makeState({ snapshot: { ...base, version_skew: true } }), actions),
      null,
    );

    // ls_telemetry_active WITHOUT any BYOM key configured:
    // suppresses Priority 3 (Unix disabled) & Priority 4 (!hybrid_active), keeps Priority 1 & 2
    const lsNoByomBase: SettingsSnapshot = {
      ...base,
      ls_telemetry_active: true,
      config: {
        ...base.config,
        providers: {
          ...base.config.providers,
          gemini: { ...base.config.providers.gemini, api_key_configured: false, api_key_hint: null },
          codex: { ...base.config.providers.codex, authenticated: false },
        },
      },
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    assert.equal(buildBannerNode(makeState({ snapshot: lsNoByomBase }), actions), null);
    assert.equal(
      buildBannerNode(
        makeState({
          snapshot: {
            ...lsNoByomBase,
            launcher_integration: lsNoByomBase.launcher_integration
              ? { ...lsNoByomBase.launcher_integration, state: "disabled", enabled: false }
              : null,
          },
        }),
        actions,
      ),
      null,
    );
    assert.equal(
      buildBannerNode(makeState({ snapshot: { ...lsNoByomBase, platform: "windows" } }), actions),
      null,
    );
    // Priority 1 manual_required & Priority 2 !reachable remain active even when ls_telemetry_active
    const lsManual = buildBannerNode(
      makeState({
        snapshot: {
          ...lsNoByomBase,
          launcher_integration: lsNoByomBase.launcher_integration
            ? { ...lsNoByomBase.launcher_integration, state: "manual_required" }
            : null,
        },
      }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(lsManual.textContent.includes("One manual step needed"));
    const lsOffline = buildBannerNode(
      makeState({
        snapshot: {
          ...lsNoByomBase,
          proxy: { ...lsNoByomBase.proxy, reachable: false },
        },
      }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(lsOffline.textContent.includes("Local proxy offline"));

    // ls_telemetry_active WITH BYOM key configured STILL shows "Quit (⌘Q) and reopen Antigravity" when !hybrid_active
    const lsWithKeyNotHybrid = buildBannerNode(
      makeState({
        snapshot: {
          ...macNotHybrid,
          ls_telemetry_active: true,
        },
      }),
      actions,
    ) as unknown as FakeElement;
    assert.ok(lsWithKeyNotHybrid.textContent.includes("Quit (\u2318Q) and reopen Antigravity"));
  });

  it("renders Priority 5 catalog refresh reminder with platform copy, wait hint, Dismiss button, and P1-P4 preemption", () => {
    const { actions, calls } = noopActions();
    const base = loadActiveSnapshot(); // last_catalog_refresh_at_ms = 1_747_299_990_000
    const reminder = {
      baselineCatalogRefreshAtMs: base.last_catalog_refresh_at_ms,
      changedAtMs: 1_747_300_100_000,
      lsCacheWarmed: false,
    };

    // macOS with live countdown (~3m when 120s elapsed -> 180s remaining)
    const macNode = buildBannerNode(
      makeState({ snapshot: base, catalogRefreshReminder: reminder }),
      actions,
      1_747_299_990_000 + 120_000,
    ) as unknown as FakeElement;
    assert.ok(macNode);
    assert.equal(macNode.className, "banner info banner-dismissible");
    assert.equal(macNode.getAttribute("role"), "status");
    assert.ok(macNode.textContent.includes("Model list updated"));
    assert.ok(
      macNode.textContent.includes(
        "Quit (\u2318Q) & reopen Antigravity, or wait ~3m for the model list to update.",
      ),
    );
    const dismissBtn = macNode.querySelector("button.banner-dismiss")!;
    assert.ok(dismissBtn);
    assert.equal(dismissBtn.getAttribute("aria-label"), "Dismiss");
    assert.equal(/refresh/i.test(dismissBtn.getAttribute("aria-label") ?? ""), false);
    dismissBtn.click();
    assert.equal(calls.dismissCatalog, 1);

    // Linux & Windows omit ⌘Q and fall back to "up to ~5m" when timestamp is null
    for (const platform of ["linux", "windows"] as const) {
      const node = buildBannerNode(
        makeState({
          snapshot: { ...base, platform, last_catalog_refresh_at_ms: null },
          catalogRefreshReminder: {
            baselineCatalogRefreshAtMs: null,
            changedAtMs: 1_747_300_100_000,
            lsCacheWarmed: false,
          },
        }),
        actions,
        1_747_300_100_000,
      ) as unknown as FakeElement;
      assert.ok(node);
      assert.ok(
        node.textContent.includes(
          "Quit & reopen Antigravity, or wait up to ~5m for the model list to update.",
        ),
      );
      assert.equal(node.textContent.includes("\u2318Q"), false);
    }

    // Still renders after clearing last BYOM key when ls_telemetry_active && hybrid_active
    const lsClearedLastProvider = buildBannerNode(
      makeState({
        snapshot: {
          ...base,
          ls_telemetry_active: true,
          config: {
            ...base.config,
            providers: {
              ...base.config.providers,
              gemini: { ...base.config.providers.gemini, api_key_configured: false, api_key_hint: null },
              codex: { ...base.config.providers.codex, authenticated: false },
            },
          },
        },
        catalogRefreshReminder: reminder,
      }),
      actions,
      1_747_299_990_000 + 250_000,
    ) as unknown as FakeElement;
    assert.ok(lsClearedLastProvider);
    assert.ok(lsClearedLastProvider.textContent.includes("wait <1m"));

    // Preempted by Priority 4 (!hybrid_active) — zero duplicate banners
    const p4Wins = buildBannerNode(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, hybrid_active: false }
            : null,
        },
        catalogRefreshReminder: reminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p4Wins);
    assert.ok(p4Wins.textContent.includes("Quit (\u2318Q) and reopen Antigravity"));
    assert.equal(p4Wins.textContent.includes("Model list updated"), false);

    // Preempted by Priority 2 (!reachable)
    const p2Wins = buildBannerNode(
      makeState({
        snapshot: { ...base, proxy: { ...base.proxy, reachable: false } },
        catalogRefreshReminder: reminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p2Wins.textContent.includes("Local proxy offline"));
    assert.equal(p2Wins.textContent.includes("Model list updated"), false);

    // macOS lsCacheWarmed=true prompts ⌘R / View → Reload with Dismiss button
    const warmedReminder = {
      baselineCatalogRefreshAtMs: base.last_catalog_refresh_at_ms,
      changedAtMs: 1_747_300_100_000,
      lsCacheWarmed: true,
    };
    const macWarmedNode = buildBannerNode(
      makeState({ snapshot: { ...base, platform: "macos" }, catalogRefreshReminder: warmedReminder }),
      actions,
      1_747_299_990_000 + 120_000,
    ) as unknown as FakeElement;
    assert.ok(macWarmedNode);
    assert.equal(macWarmedNode.className, "banner info banner-dismissible");
    assert.equal(macWarmedNode.getAttribute("role"), "status");
    assert.ok(macWarmedNode.textContent.includes("Model list updated"));
    assert.ok(
      macWarmedNode.textContent.includes(
        "Reload Antigravity (\u2318R or View \u2192 Reload) to update the model list.",
      ),
    );
    assert.equal(macWarmedNode.textContent.includes("\u2318Q"), false);
    const warmedDismissBtn = macWarmedNode.querySelector("button.banner-dismiss")!;
    assert.ok(warmedDismissBtn);
    assert.equal(warmedDismissBtn.getAttribute("aria-label"), "Dismiss");
    warmedDismissBtn.click();
    assert.equal(calls.dismissCatalog, 2);

    // Non-macOS falls back to Quit & reopen copy even if lsCacheWarmed is defensively true
    for (const platform of ["linux", "windows"] as const) {
      const nonMacNode = buildBannerNode(
        makeState({
          snapshot: { ...base, platform, last_catalog_refresh_at_ms: null },
          catalogRefreshReminder: warmedReminder,
        }),
        actions,
        1_747_300_100_000,
      ) as unknown as FakeElement;
      assert.ok(nonMacNode);
      assert.ok(
        nonMacNode.textContent.includes(
          "Quit & reopen Antigravity, or wait up to ~5m for the model list to update.",
        ),
      );
      assert.equal(nonMacNode.textContent.includes("\u2318R"), false);
    }

    // Priority 1–4 still preempt lsCacheWarmed=true
    const p1OverWarmed = buildBannerNode(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, state: "manual_required" }
            : null,
        },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p1OverWarmed.textContent.includes("One manual step needed"));
    assert.equal(p1OverWarmed.textContent.includes("Model list updated"), false);

    const p2OverWarmed = buildBannerNode(
      makeState({
        snapshot: { ...base, proxy: { ...base.proxy, reachable: false } },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p2OverWarmed.textContent.includes("Local proxy offline"));
    assert.equal(p2OverWarmed.textContent.includes("Model list updated"), false);

    const p3OverWarmed = buildBannerNode(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
            : null,
        },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p3OverWarmed.textContent.includes("Local proxy disabled for next launch"));
    assert.equal(p3OverWarmed.textContent.includes("Model list updated"), false);

    const p4OverWarmed = buildBannerNode(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, hybrid_active: false }
            : null,
        },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(p4OverWarmed.textContent.includes("Quit (\u2318Q) and reopen Antigravity"));
    assert.equal(p4OverWarmed.textContent.includes("Model list updated"), false);
  });

  it("computeBannerSignature stays stable across unrelated poll updates and flips when banner state changes", () => {
    const offline = loadOfflineSnapshot();
    const s1 = makeState({ snapshot: offline, refreshing: false });
    const s2 = makeState({
      snapshot: {
        ...offline,
        proxy_rss_bytes: 99_999_999,
      },
      refreshing: false,
    });
    assert.equal(computeBannerSignature(s1, 1000), computeBannerSignature(s2, 1000));
    assert.notEqual(
      computeBannerSignature(s1, 1000),
      computeBannerSignature(makeState({ snapshot: offline, refreshing: true }), 1000),
    );

    const active = loadActiveSnapshot();
    const reminder = {
      baselineCatalogRefreshAtMs: active.last_catalog_refresh_at_ms,
      changedAtMs: 1_747_300_100_000,
      lsCacheWarmed: false,
    };
    const remState = makeState({ snapshot: active, catalogRefreshReminder: reminder });
    const t0 = 1_747_299_990_000 + 120_000; // ~3m
    const tSameBucket = t0 + 10_000; // still ~3m
    const tLaterBucket = 1_747_299_990_000 + 250_000; // <1m
    assert.equal(computeBannerSignature(remState, t0), computeBannerSignature(remState, tSameBucket));
    assert.notEqual(
      computeBannerSignature(remState, t0),
      computeBannerSignature(remState, tLaterBucket),
    );

    // lsCacheWarmed=true on macOS stays stable across time ticks and flips when toggling lsCacheWarmed
    const warmedState = makeState({
      snapshot: { ...active, platform: "macos" },
      catalogRefreshReminder: { ...reminder, lsCacheWarmed: true },
    });
    assert.equal(
      computeBannerSignature(warmedState, t0),
      computeBannerSignature(warmedState, tLaterBucket),
    );
    assert.notEqual(
      computeBannerSignature(warmedState, t0),
      computeBannerSignature(remState, t0),
    );

    // Priority 3 signature flips between Journey 4a (hybrid_active=true) and 4b (hybrid_active=false)
    const disabledHybrid: SettingsSnapshot = {
      ...active,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
        : null,
    };
    const disabledNotHybrid: SettingsSnapshot = {
      ...active,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    assert.notEqual(
      computeBannerSignature(makeState({ snapshot: disabledHybrid }), 1000),
      computeBannerSignature(makeState({ snapshot: disabledNotHybrid }), 1000),
    );
  });

  it("computeBannerSignature and buildBannerNode lock banner actions during OpenRouter and OpenCode Go writes", () => {
    const { actions } = noopActions();
    const active = loadActiveSnapshot();
    const unixDisabled: SettingsSnapshot = {
      ...active,
      platform: "macos",
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    const winNotHybrid: SettingsSnapshot = {
      ...active,
      platform: "windows",
      reopen_pending: false,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    const idleSigUnix = computeBannerSignature(makeState({ snapshot: unixDisabled }), 1000);
    const idleSigWin = computeBannerSignature(makeState({ snapshot: winNotHybrid }), 1000);

    for (const flag of [
      "openrouterSaving",
      "openrouterClearing",
      "openrouterZdrSaving",
      "opencodeGoBusy",
    ] as const) {
      const busyUnixState = makeState({ snapshot: unixDisabled, [flag]: true });
      assert.notEqual(
        computeBannerSignature(busyUnixState, 1000),
        idleSigUnix,
        `${flag} must flip Priority 3 banner signature`,
      );
      const unixNode = buildBannerNode(busyUnixState, actions) as unknown as FakeElement;
      const enableBtn = unixNode.querySelectorAll("button").find((b) => b.textContent === "Re-enable proxy");
      assert.ok(enableBtn, `${flag}: expected Re-enable proxy button`);
      assert.equal(enableBtn.disabled, true, `${flag} must disable Re-enable proxy`);

      const busyWinState = makeState({ snapshot: winNotHybrid, [flag]: true });
      assert.notEqual(
        computeBannerSignature(busyWinState, 1000),
        idleSigWin,
        `${flag} must flip Priority 4 Windows banner signature`,
      );
      const winNode = buildBannerNode(busyWinState, actions) as unknown as FakeElement;
      const reopenBtn = winNode
        .querySelectorAll("button")
        .find((b) => b.textContent === "Reopen with Companion");
      assert.ok(reopenBtn, `${flag}: expected Reopen with Companion button`);
      assert.equal(reopenBtn.disabled, true, `${flag} must disable Reopen with Companion`);
    }
  });
});

describe("createFooterController health-only popover, RAM indicator & interactions", () => {
  it("renders Live pill, right-side RAM, and strictly 4 health-only rows when healthy", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const ctrl = createFooterController(container as unknown as HTMLElement);
    ctrl.update(makeState());

    const footer = ctrl.footer as unknown as FakeElement;
    const popover = ctrl.popover as unknown as FakeElement;

    const trigger = footer.querySelector(".status-trigger")!;
    assert.equal(trigger.textContent, "Live");
    assert.ok(trigger.querySelector(".sdot.ok"));

    const ram = footer.querySelector(".footer-ram")!;
    assert.equal(ram.hidden, false);
    assert.equal(ram.textContent, "24 MB RAM");

    const popTitle = popover.querySelector(".pop-hdr")?.children[0];
    const popTag = popover.querySelector(".pop-hdr .tag");
    assert.equal(popTitle?.textContent, "Companion");
    assert.equal(popTag?.textContent, "Live");

    const rows = popover.querySelectorAll(".kv-row");
    const visibleKeys = rows
      .filter((r) => !r.hidden)
      .map((r) => r.querySelector(".kv-k")?.textContent);
    assert.deepEqual(visibleKeys, ["Address", "Plan", "Version", "Memory"]);

    const visibleValues = rows
      .filter((r) => !r.hidden)
      .map((r) => r.querySelector(".kv-v")?.textContent);
    assert.equal(visibleValues[1], "Organization (Auto)");
    assert.equal(visibleValues[2], "v0.1.0");
    assert.equal(visibleValues[3], "24 MB");

    // Strictly health-only: never leaks settings/session/platform clutter into popover
    for (const forbidden of ["Enabled models", "Session", "Platform"]) {
      assert.equal(popover.textContent.includes(forbidden), false);
    }

    ctrl.destroy();
  });

  it("hides RAM when unreachable, null, or 0, and surfaces connecting/preview/offline/disabled/version_skew states", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const ctrl = createFooterController(container as unknown as HTMLElement);
    const footer = ctrl.footer as unknown as FakeElement;
    const popover = ctrl.popover as unknown as FakeElement;
    const base = loadActiveSnapshot();
    const popTitle = () => popover.querySelector(".pop-hdr")?.children[0]?.textContent;
    const popTag = () => popover.querySelector(".pop-hdr .tag")?.textContent;
    const kvVal = (idx: number) => popover.querySelectorAll(".kv-row")[idx]?.querySelector(".kv-v")?.textContent;

    // Connecting (!snap, !standalone) -> Connecting… pill, Companion | Connecting, Auto-detect, —
    ctrl.update(makeState({ snapshot: null, standalone: false }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Connecting\u2026");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Connecting");
    assert.equal(kvVal(1), "Auto-detect");
    assert.equal(kvVal(2), "\u2014");

    // Preview (!snap, standalone) -> Preview pill, Companion | Preview
    ctrl.update(makeState({ snapshot: null, standalone: true }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Preview");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Preview");

    // proxy_rss_bytes: null -> RAM hidden, Memory shows em-dash
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          proxy_rss_bytes: null,
          stats: base.stats ? { ...base.stats, proxy_rss_bytes: null } : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.ok(popover.textContent.includes("Memory\u2014"));

    // proxy_rss_bytes: 0 -> RAM hidden
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          proxy_rss_bytes: 0,
          stats: base.stats ? { ...base.stats, proxy_rss_bytes: 0 } : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);

    // Offline -> Proxy offline · Retrying…, Companion | Offline, Version shows CLI version only, Issue visible
    ctrl.update(makeState({ snapshot: loadOfflineSnapshot() }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Proxy offline \u00b7 Retrying\u2026");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Offline");
    assert.equal(kvVal(2), `v${loadOfflineSnapshot().binary_version}`);
    const issueRow = popover.querySelectorAll(".kv-row")[4];
    assert.equal(issueRow.hidden, false);
    assert.ok(issueRow.textContent.includes("connection refused"));

    // Offline without explicit error -> friendly fallback issue copy
    const offlineNoErr = loadOfflineSnapshot();
    ctrl.update(
      makeState({
        snapshot: {
          ...offlineNoErr,
          binary_version: "",
          proxy: { ...offlineNoErr.proxy, error: null },
        },
      }),
    );
    assert.equal(kvVal(2), "\u2014");
    assert.equal(issueRow.hidden, false);
    assert.equal(
      kvVal(4),
      `Not responding on ${offlineNoErr.config.proxy.host}:${offlineNoErr.config.proxy.port}. Retrying automatically.`,
    );

    // Unix disabled -> Proxy disabled, Companion | Disabled
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, state: "disabled", enabled: false }
            : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Proxy disabled");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Disabled");

    // Version skew -> Reopen needed pill & badge, Version shows both, Issue row uses platform reopen copy
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          platform: "macos",
          binary_version: "0.2.0",
          version_skew: true,
          proxy: { ...base.proxy, version: "0.1.0" },
        },
      }),
    );
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Reopen needed");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Reopen needed");
    assert.equal(kvVal(2), "v0.1.0 (CLI v0.2.0)");
    assert.equal(issueRow.hidden, false);
    assert.equal(
      kvVal(4),
      "Running v0.1.0 \u2014 quit (\u2318Q) and reopen Antigravity to use v0.2.0.",
    );

    // Sidecar 401 session_expired drops ● Live, hides RAM, and shows Session expired
    ctrl.update(makeState({ snapshot: base, sidecarStatus: "session_expired" }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Session expired");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTag(), "Session expired");
    assert.equal(issueRow.hidden, false);
    assert.ok(kvVal(4)?.includes("Close and reopen"));

    // Sidecar disconnected drops ● Live, hides RAM, and shows Disconnected
    ctrl.update(makeState({ snapshot: base, sidecarStatus: "disconnected" }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Disconnected");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTag(), "Disconnected");
    assert.equal(issueRow.hidden, false);
    assert.ok(kvVal(4)?.includes("unreachable"));

    ctrl.destroy();
  });

  it("supports trigger click toggle, outside-click dismissal, inside-click retention, hover & closePopover/destroy", () => {
    assert.equal("popover" in HTMLElement.prototype, false);
    const container = env.document.createElement("div");
    const outside = env.document.createElement("div");
    env.document.body.append(container, outside);

    const ctrl = createFooterController(container as unknown as HTMLElement);
    ctrl.update(makeState());
    const trigger = (ctrl.footer as unknown as FakeElement).querySelector(".status-trigger")!;
    const popover = ctrl.popover as unknown as FakeElement;

    assert.equal(popover.getAttribute("popover"), "auto");
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.hidden, true);

    // Click trigger opens
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    assert.equal(popover.hidden, false);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    // Click inside popover keeps it open
    popover.click();
    assert.equal(ctrl.isPopoverOpen(), true);

    // Click outside closes it via document click listener
    outside.click();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Hover opens and mouseleave schedules close
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(ctrl.isPopoverOpen(), true);
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    assert.equal(env.pendingTimerCount(), 1);
    env.flushTimers();
    assert.equal(ctrl.isPopoverOpen(), false);

    // Trigger toggle open then closePopover() (Escape hook)
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    ctrl.closePopover();
    assert.equal(ctrl.isPopoverOpen(), false);

    ctrl.destroy();
    assert.equal(container.children.length, 0);
  });

  it("uses native Popover API (popover=auto, popovertarget, toggle sync) when supported without setting hidden=true", () => {
    env.enableNativePopover();
    assert.equal("popover" in HTMLElement.prototype, true);

    const container = env.document.createElement("div");
    env.document.body.append(container);

    const ctrl = createFooterController(container as unknown as HTMLElement);
    ctrl.update(makeState());
    const trigger = (ctrl.footer as unknown as FakeElement).querySelector(".status-trigger")!;
    const popover = ctrl.popover as unknown as FakeElement;

    assert.equal(popover.getAttribute("popover"), "auto");
    assert.equal(trigger.getAttribute("popovertarget"), "status-popover");
    assert.equal(popover.hidden, false, "Native popover must NOT set hidden=true");
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Simulated pointer sequence (mouseenter -> mousedown -> focus -> click) opens cleanly without double-toggling
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.focus();
    trigger.click();
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(ctrl.isPopoverOpen(), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    // Second click on trigger immediately toggles closed via popovertarget
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.click();
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Third click on trigger while hovered re-opens via popovertarget
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.click();
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");
    ctrl.closePopover();

    // Hover opens via showPopover(), native light-dismiss (hidePopover) syncs aria-expanded via toggle event
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    (popover as unknown as { hidePopover: () => void }).hidePopover();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Hover open -> mouseleave timer closes via hidePopover()
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(ctrl.isPopoverOpen(), true);
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    env.flushTimers();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // closePopover() and destroy() clean up without throwing
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    ctrl.closePopover();
    assert.equal(ctrl.isPopoverOpen(), false);

    ctrl.destroy();
    assert.equal(container.children.length, 0);
  });
});

describe("createToastController fallback & native popover=manual paths", () => {
  it("toggles hidden on fallback path, resets timer on rapid re-show, and cleans up on destroy", () => {
    assert.equal("popover" in HTMLElement.prototype, false);
    const container = env.document.createElement("div");
    env.document.body.append(container);

    const toast = createToastController(container as unknown as HTMLElement);
    const el = toast.element as unknown as FakeElement;
    assert.equal(el.getAttribute("popover"), "manual");
    assert.equal(el.getAttribute("role"), "status");
    assert.equal(el.hidden, true);
    assert.equal(toast.isOpen(), false);

    let hiddenCount = 0;
    toast.show("Copied", 1000, () => {
      hiddenCount += 1;
    });
    assert.equal(el.textContent, "Copied");
    assert.equal(el.hidden, false);
    assert.equal(toast.isOpen(), true);
    assert.equal(env.pendingTimerCount(), 1);

    toast.show("Updated", 1000, () => {
      hiddenCount += 1;
    });
    assert.equal(el.textContent, "Updated");
    assert.equal(env.pendingTimerCount(), 1);

    env.flushTimers();
    assert.equal(el.hidden, true);
    assert.equal(toast.isOpen(), false);
    assert.equal(hiddenCount, 1);

    toast.show("Closing");
    toast.destroy();
    assert.equal(env.pendingTimerCount(), 0);
    assert.equal(container.children.length, 0);
  });

  it("uses native showPopover()/hidePopover() with popover=manual and hidden=false when supported", () => {
    env.enableNativePopover();
    const container = env.document.createElement("div");
    env.document.body.append(container);

    const toast = createToastController(container as unknown as HTMLElement);
    const el = toast.element as unknown as FakeElement;
    assert.equal(el.getAttribute("popover"), "manual");
    assert.equal(el.getAttribute("role"), "status");
    assert.equal(el.hidden, false, "Native popover=manual toast must NOT set hidden=true");
    assert.equal(toast.isOpen(), false);
    assert.equal(el.matches(":popover-open"), false);

    toast.show("Saved", 2000);
    assert.equal(el.textContent, "Saved");
    assert.equal(el.matches(":popover-open"), true);
    assert.equal(toast.isOpen(), true);

    env.flushTimers();
    assert.equal(el.matches(":popover-open"), false);
    assert.equal(toast.isOpen(), false);

    toast.show("Still open");
    assert.equal(el.matches(":popover-open"), true);
    toast.destroy();
    assert.equal(el.matches(":popover-open"), false);
    assert.equal(container.children.length, 0);
  });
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
        "group:model",
        "group:provider",
        "group:project",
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

    // Click Provider and Project switchers
    const groupButtons = usdHost.querySelectorAll('[aria-label="Breakdown grouping"] button');
    assert.equal(groupButtons.length, 3);
    assert.equal(groupButtons[0].getAttribute("aria-pressed"), "true");
    assert.equal(groupButtons[1].getAttribute("aria-pressed"), "false");
    assert.equal(groupButtons[2].getAttribute("aria-pressed"), "false");
    groupButtons[1].click();
    groupButtons[2].click();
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

    // 4. Bucket-count thresholds: <= 8 shows labels, 9..=14 omits labels without .is-dense, > 14 sets .is-dense and omits labels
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
      expectDense: boolean;
    }> = [
      { range: "1d", n: 8, hourly: true, expectBarVals: true, expectDense: false },
      { range: "1d", n: 9, hourly: true, expectBarVals: false, expectDense: false },
      { range: "30d", n: 14, expectBarVals: false, expectDense: false },
      { range: "1d", n: 24, hourly: true, expectBarVals: false, expectDense: true },
      { range: "30d", n: 30, expectBarVals: false, expectDense: true },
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
        wrap.classList.contains("is-dense"),
        tc.expectDense,
        `${tc.n} buckets is-dense`,
      );
      assert.equal(
        wrap.querySelectorAll(".dbar-val").length,
        tc.expectBarVals ? 1 : 0,
        `${tc.n} buckets .dbar-val count`,
      );
      mounted.tooltip.destroy();
    }

    // 5. All-zero buckets (maxVal === 0) omits .has-bar-vals and .dbar-val even when bucket count <= 8
    const allZeroSummary: UsageSummary = {
      ...makeSummaryFromBuckets("7d", [
        makeBucket("2026-05-13", 0, 0, 0, 0),
        makeBucket("2026-05-14", 0, 0, 0, 0),
        makeBucket("2026-05-15", 0, 0, 0, 0),
      ]),
      totals: makeBucket("", 1, 100, 0, 10),
    };
    const allZero = mountUsage(
      makeState({ usageRange: "7d", usageUnit: "usd", usageSummary: allZeroSummary }),
    );
    const zeroWrap = allZero.panel.querySelector(".daily-bars")!;
    assert.equal(zeroWrap.classList.contains("has-bar-vals"), false);
    assert.equal(zeroWrap.querySelectorAll(".dbar-val").length, 0);
    allZero.tooltip.destroy();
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
      "10K in (100% cache) \u00b7 500 out \u00b7 200 think",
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

describe("createSettingsView API key lifecycle, enabled_models, Advanced plan & Unix/Windows proxy", () => {
  const makeHarness = () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const calls: string[] = [];
    const view = createSettingsView({
      advanced: {
        onSelectAccountPlan: (p) => calls.push(`plan:${p}`),
        onToggleAutoCheckUpdates: (enabled) => calls.push(`autoCheckUpdates:${enabled}`),
        onToggleAdvOpen: (o) => calls.push(`advOpen:${o}`),
        onRecheckIntegration: () => calls.push("recheck"),
        onOpenDisableProxyConfirm: () => calls.push("openDisableConfirm"),
        onCancelDisableProxy: () => calls.push("cancelDisable"),
        onDisableProxy: () => calls.push("disableProxy"),
        onEnableProxy: () => calls.push("enableProxy"),
      },
      providers: {
        gemini: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`draft:${d}`),
          onOpenKeyEdit: () => calls.push("openGeminiKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelGeminiKeyEdit"),
          onSaveKey: () => calls.push("saveKey"),
          onTestConnection: () => calls.push("testConn"),
          onToggleClearConfirm: () => calls.push("toggleClear"),
          onCancelClear: () => calls.push("cancelClear"),
          onClearKey: () => calls.push("clearKey"),
          onToggleModel: (id) => calls.push(`toggleModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreDefaults"),
        },
        codex: {
          onStartCodexLogin: () => calls.push("codexStart"),
          onOpenPendingCodexUrl: () => calls.push("codexOpenPending"),
          onCopyPendingCodexUrl: () => calls.push("codexCopyPending"),
          onCancelCodexLogin: () => calls.push("codexCancel"),
          onToggleCodexFallbackOpen: (o) => calls.push(`codexFallbackOpen:${o}`),
          onCodexManualInputChange: (d) => calls.push(`codexDraft:${d}`),
          onCompleteCodexLogin: () => calls.push("codexComplete"),
          onTestCodexConnection: () => calls.push("codexTest"),
          onToggleCodexSignOutConfirm: () => calls.push("codexToggleSignOut"),
          onCancelCodexSignOut: () => calls.push("codexCancelSignOut"),
          onDisconnectCodex: () => calls.push("codexDisconnect"),
          onToggleCodexModel: (id) => calls.push(`codexToggleModel:${id}`),
          onRestoreDefaultCodexModels: () => calls.push("codexRestoreDefaults"),
        },
        ollama: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`ollamaDraft:${d}`),
          onOpenKeyEdit: () => calls.push("openOllamaKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelOllamaKeyEdit"),
          onSaveKey: () => calls.push("saveOllamaKey"),
          onTestConnection: () => calls.push("testOllamaConn"),
          onToggleClearConfirm: () => calls.push("toggleOllamaClear"),
          onCancelClear: () => calls.push("cancelOllamaClear"),
          onClearKey: () => calls.push("clearOllamaKey"),
          onToggleModel: (id) => calls.push(`toggleOllamaModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreOllamaDefaults"),
        },
        openrouter: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`openrouterDraft:${d}`),
          onOpenKeyEdit: () => calls.push("openOpenRouterKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelOpenRouterKeyEdit"),
          onSaveKey: () => calls.push("saveOpenRouterKey"),
          onTestConnection: () => calls.push("testOpenRouterConn"),
          onToggleClearConfirm: () => calls.push("toggleOpenRouterClear"),
          onCancelClear: () => calls.push("cancelOpenRouterClear"),
          onClearKey: () => calls.push("clearOpenRouterKey"),
          onToggleZdr: (enabled) => calls.push(`openrouterZdr:${enabled}`),
          onToggleModel: (id) => calls.push(`toggleOpenRouterModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreOpenRouterDefaults"),
          onRefreshCatalog: () => calls.push("refreshOpenRouterCatalog"),
        },
      },
      openCodeGo: {
        callTool: async () => ({ ok: false, error: "stub" }),
        onOpenExternalUrl: (url) => calls.push(`open:${url}`),
        tooltip,
      },
      tooltip,
    });
    container.append(view.root as unknown as FakeElement);
    return { view, root: view.root as unknown as FakeElement, calls, tooltip };
  };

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
      assert.match(limits.textContent, /5h limit.*Unavailable/);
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
    const snapshotFor = (sub: unknown) => {
      const snapshot = parseSettingsSnapshot({
        ...loadFixture<Record<string, unknown>>("settings_snapshot_active.json"),
        antigravity_subscription: sub,
      });
      assert.ok(snapshot);
      return snapshot;
    };

    it("leads the provider stack with tier, email and per-group quota rows", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      view.update(makeState({ snapshot: snapshotFor(subscription()) }));
      const stack = root.querySelector(".provider-stack")!;
      assert.equal(stack.children[0].getAttribute("data-provider"), "antigravity");
      const card = root.querySelector('.card.prov-card[data-provider="antigravity"]')!;
      assert.equal(card.hidden, false);
      assert.equal(card.querySelector("h3.prov-title")?.textContent, "Antigravity");
      const pill = card.querySelector(".prov-hdr .tag.tag-ok")!;
      assert.equal(pill.textContent, "Google AI Pro \u00b7 user@example.com");
      assert.equal(card.querySelectorAll("button").length, 0);
      assert.deepEqual(card.querySelectorAll("h4.sec-t").map((h) => h.textContent), [
        "Gemini Models",
        "Claude and GPT models",
      ]);
      const grids = card.querySelectorAll(".quota-grid");
      assert.equal(grids.length, 2, "Each Antigravity model group uses a 2-column .quota-grid");
      const rows = card.querySelectorAll(".codex-limit");
      assert.deepEqual(rows.map((row) => row.querySelector(".quota-label")?.textContent), [
        "5h limit", "Weekly limit", "5h limit", "Weekly limit",
      ]);
      assert.deepEqual(rows.map((row) => row.querySelector(".quota-pct")?.textContent), [
        "0%", "0%", "100%", "37%",
      ]);
      assert.deepEqual(rows.map((row) => row.querySelector(".quota-fill")?.style.width), [
        "0%", "0%", "100%", "36.778185%",
      ]);
      assert.deepEqual(card.querySelectorAll('[role="progressbar"]').map((tile) => [
        tile.getAttribute("aria-label"),
        tile.getAttribute("aria-valuenow"),
      ]), [
        ["Gemini Models 5-hour limit remaining", "0"],
        ["Gemini Models Weekly limit remaining", "0"],
        ["Claude and GPT models 5-hour limit remaining", "100"],
        ["Claude and GPT models Weekly limit remaining", "37"],
      ]);
      assert.deepEqual(rows.map((row) => row.classList.contains("is-disabled")), [
        true, false, false, false,
      ]);
      assert.equal(rows[0].querySelector(".quota-reset")?.textContent, timeLabel(today),
        "a disabled bucket still shows its compact reset time");
      const wedShort = wednesday.toLocaleDateString(undefined, { weekday: "short" });
      assert.equal(rows[3].querySelector(".quota-reset")?.textContent, `${wedShort} ${timeLabel(wednesday)}`);
      assert.equal(rows.every((row) => row.querySelector(".quota-subtext") === null), true);
      assert.equal(card.querySelector("progress"), null);
    });

    it("drops the email from the pill when absent and hides the whole card when the field is null", (t) => {
      t.mock.method(Date, "now", () => now);
      const { root, view } = makeHarness();
      const sub = subscription();
      sub.email = null;
      sub.groups[0].buckets[0].resets_at_ms = null;
      view.update(makeState({ snapshot: snapshotFor(sub) }));
      const card = root.querySelector('[data-provider="antigravity"]')!;
      assert.equal(card.querySelector(".tag")?.textContent, "Google AI Pro");
      const firstTile = card.querySelectorAll(".codex-limit")[0];
      assert.equal(firstTile.querySelector(".quota-reset"), null);
      assert.equal(firstTile.textContent.includes("\u2014"), false);

      for (const absent of [null, undefined]) {
        view.update(makeState({ snapshot: snapshotFor(absent) }));
        assert.equal(card.hidden, true);
        assert.equal(card.querySelectorAll(".codex-limit").length, 0);
      }
      view.update(makeState({ snapshot: null }));
      assert.equal(card.hidden, true);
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
      const rows = card.querySelectorAll(".codex-limit");
      assert.deepEqual(rows.map((r) => r.querySelector(".quota-pct")?.textContent), [
        "0%", "0%",
        "0%", "0%",
        "0%", "0%",
        "80%", "<1%",
        "65%",
      ]);
      assert.deepEqual(rows.map((r) => r.querySelector(".quota-fill")?.style.width), [
        "0%", "0%",
        "0%", "0%",
        "0%", "0%",
        "80%", "0.4%",
        "65%",
      ]);
      assert.deepEqual(rows.map((r) => r.getAttribute("aria-valuenow")), [
        "0", "0",
        "0", "0",
        "0", "0",
        "80", "0",
        "65",
      ]);
      assert.deepEqual(rows.map((r) => r.classList.contains("is-disabled")), [
        true, false,
        true, false,
        false, false,
        false, false,
        false,
      ]);

      rows[0].dispatchEvent(new FakeEvent("mouseenter"));
      const pop = env.document.getElementById("quota-popover")!;
      assert.equal(pop.querySelector(".quota-pop-pct")?.textContent, "0% left");
      assert.equal(pop.querySelector(".quota-pop-note")?.textContent, "Blocked by weekly limit");
      rows[0].dispatchEvent(new FakeEvent("mouseleave"));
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

  it("drives symmetric compact Google AI Studio lifecycle: unconfigured key-row, configured header Test/Replace/Clear, Escape cancel, focus guard, and 2-click Clear", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const offline = loadOfflineSnapshot();

    // Unconfigured: "Not set", Get API key visible, Test/Replace/Clear hidden, inline key-row open, Enabled models hidden
    view.update(makeState({ snapshot: offline }));
    assert.equal(root.querySelector("h2.sec-kicker")?.textContent, "Model providers");
    const geminiCard = root.querySelector('[data-provider="gemini"]')!;
    assert.equal(geminiCard.getAttribute("aria-label"), null);
    assert.equal(geminiCard.querySelector("h3.prov-title")?.textContent, "Google AI Studio");
    assert.equal(geminiCard.querySelector("h4.sec-t")?.textContent, "Enabled models");
    const keyRow = geminiCard.querySelector(".key-row")!;
    const keyLabel = keyRow.querySelector('label.visually-hidden[for="gemini-api-key"]');
    assert.ok(keyLabel, "Expected programmatic visually-hidden <label for=gemini-api-key>");
    assert.equal(keyLabel.textContent, "Google AI Studio API key");
    const keyInput = geminiCard.querySelector("#gemini-api-key")!;
    assert.equal(keyInput.getAttribute("aria-label"), null);
    const headerBtns = geminiCard.querySelectorAll(".prov-actions button");
    const getKeyBtn = headerBtns.find((b) => b.textContent === "Get API key \u2197")!;
    const testBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const replaceBtn = headerBtns.find((b) => b.textContent === "Replace")!;
    const clearBtn = headerBtns.find((b) => b.textContent === "Clear")!;
    const keyBtns = keyRow.querySelectorAll("button");
    const saveBtn = keyBtns.find((b) => b.textContent === "Save")!;
    const cancelEditBtn = keyBtns.find((b) => b.textContent === "Cancel")!;
    const modSec = geminiCard.querySelector(".divider")!;

    assert.ok(geminiCard.textContent.includes("Not set"));
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(keyRow.hidden, false);
    assert.equal(saveBtn.disabled, true);
    assert.equal(cancelEditBtn.hidden, true);
    assert.equal(modSec.hidden, true);

    // Get API key external link
    getKeyBtn.click();
    assert.equal(calls.at(-1), "open:https://aistudio.google.com/api-keys");

    // Draft typing fires onDraftChange, enables Save, Enter fires onSaveKey
    keyInput.focus();
    keyInput.value = "synthetic-draft-key";
    keyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "draft:synthetic-draft-key");

    view.update(makeState({ snapshot: offline, apiKeyDraft: "synthetic-draft-key" }));
    assert.equal(saveBtn.disabled, false);
    // IME composition Enter must NOT submit
    const callsBeforeIme = calls.length;
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, callsBeforeIme);

    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "saveKey");

    // While focused, background update must not clobber active typing
    view.update(makeState({ snapshot: loadActiveSnapshot(), apiKeyDraft: "" }));
    assert.equal(keyInput.value, "synthetic-draft-key");

    // Explicit clearKeyInputDom() clears value
    view.clearKeyInputDom();
    assert.equal(keyInput.value, "");

    // Configured steady state: masked hint shown, key-row collapsed, header shows Test/Replace/Clear, Enabled models visible
    view.update(makeState({ snapshot: loadActiveSnapshot(), apiKeyDraft: "" }));
    assert.ok(geminiCard.textContent.includes("AIza...1234"));
    assert.equal(keyRow.hidden, true);
    assert.equal(getKeyBtn.hidden, true);
    assert.equal(testBtn.hidden, false);
    assert.equal(testBtn.disabled, false);
    assert.equal(replaceBtn.hidden, false);
    assert.equal(clearBtn.hidden, false);
    assert.equal(modSec.hidden, false);

    testBtn.click();
    assert.equal(calls.at(-1), "testConn");

    // Non-error keyFeedback ("Connected · Google AI Studio", "Testing connection…") renders inline
    // inside .prov-id right next to the API key tag, keeping the below-row .status-line hidden.
    const geminiProvId = geminiCard.querySelector(".prov-id")!;
    const geminiInlineStatus = geminiProvId.querySelector(".prov-inline-status")!;
    const geminiStatusLine = geminiCard.querySelector(".status-line")!;
    assert.ok(geminiInlineStatus, "expected .prov-inline-status inside .prov-id");
    assert.equal(geminiInlineStatus.hidden, true);

    view.update(
      makeState({
        snapshot: loadActiveSnapshot(),
        keyFeedback: { tone: "ok", text: "Connected \u00b7 Google AI Studio" },
      }),
    );
    assert.equal(geminiInlineStatus.hidden, false);
    assert.equal(geminiInlineStatus.className, "prov-inline-status ok");
    assert.equal(geminiInlineStatus.textContent, "Connected \u00b7 Google AI Studio");
    assert.equal(geminiStatusLine.hidden, true);

    // Hovering a Gemini chip shows tooltip without .tip-sub
    const geminiChips = geminiCard.querySelectorAll(".m-chip");
    assert.equal(geminiChips.length, CURATED_MODEL_CATALOG.length);
    geminiChips[0].dispatchEvent(new FakeEvent("mouseenter"));
    const geminiTip = env.document.getElementById("model-tooltip")!;
    assert.equal(geminiTip.classList.contains("visible"), true);
    assert.equal(geminiTip.querySelector(".tip-sub"), null);
    geminiChips[0].dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();

    // Error keyFeedback renders on the full-width .status-line below instead of the header inline slot
    view.update(
      makeState({
        snapshot: loadActiveSnapshot(),
        keyFeedback: { tone: "err", text: "Invalid API key (400)" },
      }),
    );
    assert.equal(geminiInlineStatus.hidden, true);
    assert.equal(geminiStatusLine.hidden, false);
    assert.equal(geminiStatusLine.className, "status-line err");
    assert.equal(geminiStatusLine.textContent, "Invalid API key (400)");

    // Clearing keyFeedback (e.g. after auto-dismiss) hides both
    view.update(makeState({ snapshot: loadActiveSnapshot(), keyFeedback: null }));
    assert.equal(geminiInlineStatus.hidden, true);
    assert.equal(geminiStatusLine.hidden, true);

    // Replace opens inline key-row with Cancel + swaps header to Get API key; Escape or Cancel closes
    replaceBtn.click();
    assert.equal(calls.at(-1), "openGeminiKeyEdit");
    view.update(
      makeState({ snapshot: loadActiveSnapshot(), geminiKeyEditOpen: true, apiKeyDraft: "" }),
    );
    assert.equal(keyRow.hidden, false);
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(cancelEditBtn.hidden, false);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(calls.at(-1), "cancelGeminiKeyEdit");
    cancelEditBtn.click();
    assert.equal(calls.at(-1), "cancelGeminiKeyEdit");

    // 2-click Clear confirm
    view.update(makeState({ snapshot: loadActiveSnapshot(), geminiKeyEditOpen: false }));
    clearBtn.click();
    assert.equal(calls.at(-1), "toggleClear");
    view.update(makeState({ snapshot: loadActiveSnapshot(), clearConfirmOpen: true }));
    const clearRow = geminiCard.querySelector(".confirm-row")!;
    assert.equal(clearRow.hidden, false);
    const [confirmClearBtn, cancelClearBtn] = clearRow.querySelectorAll("button");
    confirmClearBtn.click();
    cancelClearBtn.click();
    assert.deepEqual(calls.slice(-2), ["clearKey", "cancelClear"]);

    tooltip.destroy();
  });

  it("renders 5 enabled_models checkboxes, [] pause notice hiding modelFeedback, and Restore defaults", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const active = loadActiveSnapshot();

    view.update(
      makeState({
        snapshot: active,
        modelFeedback: { tone: "ok", text: "Saved" },
      }),
    );
    const geminiCard = root.querySelector('[data-provider="gemini"]')!;
    const chips = geminiCard.querySelectorAll(".m-chip");
    assert.equal(chips.length, 5);
    assert.equal(chips[0].getAttribute("role"), "checkbox");
    assert.equal(chips[0].getAttribute("aria-checked"), "true");
    assert.equal(chips[0].getAttribute("aria-describedby"), null);
    assert.equal(chips[3].getAttribute("aria-checked"), "false");
    assert.equal(chips[3].getAttribute("aria-describedby"), null);
    chips[3].click();
    assert.equal(calls.at(-1), "toggleModel:gemini-4-argon");

    const zeroBox = geminiCard.querySelector(".zero-models-note")!;
    assert.equal(zeroBox.hidden, true);

    // 0-models pause state
    const pausedSnap: SettingsSnapshot = {
      ...active,
      config: {
        ...active.config,
        providers: {
          ...active.config.providers,
          gemini: { ...active.config.providers.gemini, enabled_models: [] },
        },
      },
    };
    view.update(
      makeState({
        snapshot: pausedSnap,
        modelFeedback: { tone: "ok", text: "Should be hidden when 0 enabled" },
      }),
    );
    assert.ok(geminiCard.textContent.includes("0 enabled"));
    assert.equal(zeroBox.hidden, false);
    const statusLines = geminiCard.querySelectorAll(".status-line");
    assert.equal(statusLines[1].hidden, true);

    zeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "restoreDefaults");

    tooltip.destroy();
  });

  it("renders collapsed Advanced disclosure, Antigravity plan radio cards, Auto-check updates switch, Unix 2-click Disable/Re-enable/Re-check, and Windows hiding Local proxy", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const active = loadActiveSnapshot();

    view.update(makeState({ snapshot: active }));
    const advDetails = root.querySelector("details.adv-details")!;
    assert.equal(advDetails.open, false);
    assert.equal(
      root.querySelector(".adv-hint")?.textContent,
      "Plan \u00b7 Updates \u00b7 Local proxy",
    );

    // Toggle disclosure open
    advDetails.open = true;
    advDetails.dispatchEvent(new FakeEvent("toggle", { bubbles: false }));
    assert.equal(calls.at(-1), "advOpen:true");

    // Antigravity plan radios: native <fieldset>/<legend>, explicit id/for, zero JS .sel class
    const planFieldset = root.querySelector("fieldset.plan-fieldset")!;
    assert.ok(planFieldset);
    assert.equal(planFieldset.querySelector("legend.field-lbl")?.textContent, "Antigravity plan");
    assert.equal(root.querySelector('[role="radiogroup"]'), null);
    const planLabels = planFieldset.querySelectorAll("label.pr-row");
    assert.equal(planLabels.length, 3);
    for (const lbl of planLabels) {
      assert.equal(lbl.classList.contains("sel"), false, "Must rely on CSS :has(:checked), not .sel");
    }
    const planRadios = root.querySelectorAll('input[name="antigravity-plan"]');
    assert.equal(planRadios.length, 3);
    assert.equal(planRadios[0].id, "antigravity-plan-auto");
    assert.equal(planLabels[0].getAttribute("for"), "antigravity-plan-auto");
    assert.equal(planRadios[0].checked, true);
    const autoBadge = root.querySelector(".pr-row .tag-brand")!;
    assert.equal(autoBadge.hidden, false);
    assert.equal(autoBadge.textContent, "Organization");

    // Select Personal radio
    planRadios[1].checked = true;
    planRadios[1].dispatchEvent(new FakeEvent("change", { bubbles: true }));
    assert.equal(calls.at(-1), "plan:personal");

    // Auto-check for updates single-row toggle switch (between Antigravity plan and Local proxy)
    const updatesWrap = root.querySelector(".updates-ctrl-wrap")!;
    assert.ok(updatesWrap);
    assert.equal(updatesWrap.hidden, false);
    assert.equal(updatesWrap.querySelector("h3.sec-t")?.textContent, "Auto-check for updates");
    assert.equal(updatesWrap.querySelector(".opt-sub")?.textContent, "Checks hourly while running");
    const autoSwitch = updatesWrap.querySelector('button[role="switch"]')!;
    assert.ok(autoSwitch);
    assert.equal(autoSwitch.getAttribute("aria-label"), "Auto-check for updates");
    assert.equal(autoSwitch.getAttribute("aria-checked"), "true");
    assert.equal(autoSwitch.disabled, false);
    autoSwitch.click();
    assert.equal(calls.at(-1), "autoCheckUpdates:false");

    // User opt-out (auto_check_enabled: false, not env-disabled) flips switch off while keeping it interactive
    view.update(
      makeState({
        snapshot: {
          ...active,
          config: { ...active.config, check_for_updates: false },
          update: {
            state: "up_to_date",
            channel: "npx",
            current_version: "0.1.0",
            latest_version: "0.1.0",
            can_one_click_upgrade: true,
            fallback_command: "npx -y agy-companion@latest install",
            checked_at_ms: 1_760_000_000_000,
            error: null,
            checking: false,
            check_error: null,
            last_attempt_at_ms: 1_760_000_000_000,
            manual_cooldown_remaining_secs: null,
            auto_check_enabled: false,
            auto_check_disabled_by_env: false,
          },
        },
      }),
    );
    assert.equal(autoSwitch.getAttribute("aria-checked"), "false");
    assert.equal(autoSwitch.disabled, false);
    assert.equal(updatesWrap.querySelector(".opt-sub")?.textContent, "Checks hourly while running");
    autoSwitch.click();
    assert.equal(calls.at(-1), "autoCheckUpdates:true");

    // Env kill-switch locks switch disabled in off position with env subline
    view.update(
      makeState({
        snapshot: {
          ...active,
          update: {
            state: "disabled",
            channel: "npx",
            current_version: "0.1.0",
            latest_version: null,
            can_one_click_upgrade: true,
            fallback_command: "npx -y agy-companion@latest install",
            checked_at_ms: null,
            error: null,
            checking: false,
            check_error: null,
            last_attempt_at_ms: null,
            manual_cooldown_remaining_secs: null,
            auto_check_enabled: false,
            auto_check_disabled_by_env: true,
          },
        },
      }),
    );
    assert.equal(autoSwitch.getAttribute("aria-checked"), "false");
    assert.equal(autoSwitch.disabled, true);
    assert.equal(
      updatesWrap.querySelector(".opt-sub")?.textContent,
      "Disabled by environment variable",
    );

    // Restore active state for Local proxy checks
    view.update(makeState({ snapshot: active }));

    // Unix Local proxy: semantic <h3>, Active -> 2-click Disable proxy -> Confirm / Cancel
    const advSeps = root.querySelectorAll(".adv-sep");
    const proxyWrap = advSeps[1]!;
    assert.equal(proxyWrap.querySelector("h3.sec-t")?.textContent, "Local proxy");
    assert.equal(proxyWrap.hidden, false);
    assert.ok(proxyWrap.textContent.includes("Active"));
    const disableBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Disable proxy")!;
    assert.equal(disableBtn.hidden, false);
    disableBtn.click();
    assert.equal(calls.at(-1), "openDisableConfirm");

    view.update(makeState({ snapshot: active, advOpen: true, disableProxyConfirmOpen: true }));
    const disableConfirmRow = proxyWrap.querySelector(".confirm-row")!;
    assert.equal(disableConfirmRow.hidden, false);
    const [confirmDisableBtn, cancelDisableBtn] = disableConfirmRow.querySelectorAll("button");
    confirmDisableBtn.click();
    cancelDisableBtn.click();
    assert.deepEqual(calls.slice(-2), ["disableProxy", "cancelDisable"]);

    // Unix enabled && !hybrid_active -> "Reopen Antigravity" badge
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
            : null,
        },
      }),
    );
    assert.ok(proxyWrap.textContent.includes("Reopen Antigravity"));

    // Unix Disabled (Journey 4a: hybrid_active=true) -> Disabled pill + next-launch subcopy + Re-enable proxy
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
            : null,
        },
      }),
    );
    const proxyBadge = proxyWrap.querySelector(".tag")!;
    const proxySub = proxyWrap.querySelector(".opt-sub")!;
    assert.equal(proxyBadge.className, "tag tag-warn");
    assert.equal(proxyBadge.textContent, "Disabled");
    assert.equal(
      proxySub.textContent,
      "Enabled models still work in this session, but won't load after you reopen Antigravity.",
    );
    const enableBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Re-enable proxy")!;
    assert.equal(enableBtn.hidden, false);
    enableBtn.click();
    assert.equal(calls.at(-1), "enableProxy");

    // Unix Disabled (Journey 4b: hybrid_active=false) -> Disabled pill + offline-models subcopy
    view.update(
      makeState({
        snapshot: {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
            : null,
        },
      }),
    );
    assert.equal(proxyBadge.className, "tag tag-warn");
    assert.equal(proxyBadge.textContent, "Disabled");
    assert.ok(proxySub.textContent.includes("Local proxy is disabled. Re-enable it, then "));
    assert.equal(enableBtn.hidden, false);

    // Unix Manual -> Re-check
    view.update(makeState({ snapshot: loadOfflineSnapshot() }));
    const recheckBtn = proxyWrap
      .querySelectorAll("button")
      .find((b) => b.textContent === "Re-check")!;
    assert.equal(recheckBtn.hidden, false);
    recheckBtn.click();
    assert.equal(calls.at(-1), "recheck");

    // Windows hides Local proxy section, keeps Auto-check switch visible, and updates hint to "Plan · Updates"
    view.update(makeState({ snapshot: { ...active, platform: "windows" } }));
    assert.equal(updatesWrap.hidden, false);
    assert.equal(proxyWrap.hidden, true);
    assert.equal(root.querySelector(".adv-hint")?.textContent, "Plan \u00b7 Updates");

    tooltip.destroy();
  });

  it("drives OpenAI Codex card across signed-out, pending (sync open + copy + cancel + manual paste), and signed-in (Test, 2-click Sign out, 4 GPT-6.x chips, 0-models restore)", () => {
    assert.equal(formatCodexStatusBadge("pro", "j***@example.com"), "Pro \u00b7 j***@example.com");
    assert.equal(formatCodexStatusBadge("plus", null), "Plus");
    assert.equal(formatCodexStatusBadge(null, "acct...9999"), "acct...9999");
    assert.equal(formatCodexStatusBadge(null, null), "Signed in");

    const { view, root, calls, tooltip } = makeHarness();
    const base = loadActiveSnapshot();
    const codexCard = root.querySelector('[data-provider="codex"]')!;
    assert.ok(codexCard, "OpenAI Codex card must be stacked inside .provider-stack");
    assert.equal(codexCard.getAttribute("aria-label"), null);
    assert.equal(codexCard.querySelector("h3.prov-title")?.textContent, "OpenAI Codex");
    assert.equal(codexCard.querySelector("h4.sec-t")?.textContent, "Enabled models");

    // 1. Signed-out state: header has Sign in with ChatGPT button, Test & Sign out hidden
    view.update(makeState({ snapshot: base }));
    assert.ok(codexCard.textContent.includes("Not signed in"));
    const codexActions = codexCard.querySelector(".prov-actions")!;
    const pendingWrap = codexCard.querySelector(".codex-pending")!;
    const headerBtns = codexActions.querySelectorAll("button");
    const signInBtn = headerBtns.find((b) => b.textContent === "Sign in with ChatGPT \u2197")!;
    const codexTestBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const codexSignOutBtn = headerBtns.find((b) => b.textContent === "Sign out")!;
    assert.equal(codexActions.hidden, false);
    assert.equal(signInBtn.hidden, false);
    assert.equal(codexTestBtn.hidden, true);
    assert.equal(codexSignOutBtn.hidden, true);
    assert.equal(pendingWrap.hidden, true);
    signInBtn.click();
    assert.equal(calls.at(-1), "codexStart");

    // 2. Pending state with authorize_url (sync Open, Copy link, Cancel, and manual fallback)
    view.update(
      makeState({
        snapshot: { ...base, codex_login_pending: true },
        codexAuthorizeUrl: "https://auth.openai.com/oauth/authorize?state=abc",
        codexManualFallbackOpen: true,
        codexManualInputDraft: "",
      }),
    );
    assert.equal(codexActions.hidden, true);
    assert.equal(pendingWrap.hidden, false);
    assert.ok(codexCard.textContent.includes("Signing in\u2026"));
    assert.ok(pendingWrap.textContent.includes("Complete sign-in in your browser\u2026"));

    const pendingBtns = pendingWrap.querySelectorAll(".act-row button");
    const openPageBtn = pendingBtns.find((b) => b.textContent === "Open sign-in page \u2197")!;
    const copyLinkBtn = pendingBtns.find((b) => b.textContent === "Copy link")!;
    const cancelLoginBtn = pendingBtns.find((b) => b.textContent === "Cancel")!;
    const completeBtn = pendingBtns.find((b) => b.textContent === "Complete sign-in")!;
    assert.equal(openPageBtn.hidden, false);
    assert.equal(copyLinkBtn.hidden, false);
    assert.equal(completeBtn.disabled, true);

    openPageBtn.click();
    copyLinkBtn.click();
    cancelLoginBtn.click();
    assert.deepEqual(calls.slice(-3), ["codexOpenPending", "codexCopyPending", "codexCancel"]);

    const manualLabel = codexCard.querySelector('label.visually-hidden[for="codex-callback-input"]');
    assert.ok(manualLabel, "Expected programmatic visually-hidden <label for=codex-callback-input>");
    const manualInput = codexCard.querySelector("#codex-callback-input")!;
    assert.equal(manualInput.getAttribute("aria-label"), null);
    manualInput.focus();
    manualInput.value = "http://localhost:1455/auth/callback?code=c1&state=s1";
    manualInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "codexDraft:http://localhost:1455/auth/callback?code=c1&state=s1");

    view.update(
      makeState({
        snapshot: { ...base, codex_login_pending: true },
        codexAuthorizeUrl: "https://auth.openai.com/oauth/authorize?state=abc",
        codexManualFallbackOpen: true,
        codexManualInputDraft: "http://localhost:1455/auth/callback?code=c1&state=s1",
      }),
    );
    assert.equal(completeBtn.disabled, false);
    // IME composition Enter must NOT complete login
    const codexCallsBeforeIme = calls.length;
    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, codexCallsBeforeIme);

    manualInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "codexComplete");
    view.clearCodexManualInputDom();
    assert.equal(manualInput.value, "");

    // 3. Signed-in state: status badge + title tooltip, header Test + Sign out, inline 2-click Sign out, 4 GPT-6.x chips, 0-models Restore defaults
    const codexSignedInSnap: SettingsSnapshot = {
      ...base,
      codex_login_pending: false,
      config: {
        ...base.config,
        providers: {
          ...base.config.providers,
          codex: {
            ...base.config.providers.codex,
            authenticated: true,
            plan_type: "pro",
            account_hint: "j***@example.com",
            enabled_models: ["gpt-6.3-astra", "gpt-6.2-sol"],
          },
        },
      },
    };
    view.update(makeState({ snapshot: codexSignedInSnap }));
    assert.equal(codexActions.hidden, false);
    assert.equal(signInBtn.hidden, true);
    assert.equal(codexTestBtn.hidden, false);
    assert.equal(codexSignOutBtn.hidden, false);
    assert.equal(pendingWrap.hidden, true);
    assert.ok(codexCard.textContent.includes("Pro \u00b7 j***@example.com"));
    const codexTag = codexCard.querySelector(".codex-status-tag")!;
    assert.equal(codexTag.title, "Pro \u00b7 j***@example.com");

    assert.equal(codexTestBtn.disabled, false);
    codexTestBtn.click();
    assert.equal(calls.at(-1), "codexTest");

    // Codex non-error feedback when signed in renders inline next to the status tag; errors stay below
    const codexProvId = codexCard.querySelector(".prov-id")!;
    const codexInlineStatus = codexProvId.querySelector(".prov-inline-status")!;
    const codexStatusLine = codexCard.querySelector(".status-line")!;
    assert.ok(codexInlineStatus, "expected .prov-inline-status inside codex .prov-id");
    view.update(
      makeState({
        snapshot: codexSignedInSnap,
        codexFeedback: { tone: "ok", text: "Connected \u00b7 OpenAI Codex" },
      }),
    );
    assert.equal(codexInlineStatus.hidden, false);
    assert.equal(codexInlineStatus.className, "prov-inline-status ok");
    assert.equal(codexInlineStatus.textContent, "Connected \u00b7 OpenAI Codex");
    assert.equal(codexStatusLine.hidden, true);

    view.update(
      makeState({
        snapshot: codexSignedInSnap,
        codexFeedback: { tone: "err", text: "Token expired" },
      }),
    );
    assert.equal(codexInlineStatus.hidden, true);
    assert.equal(codexStatusLine.hidden, false);
    assert.equal(codexStatusLine.textContent, "Token expired");

    codexSignOutBtn.click();
    assert.equal(calls.at(-1), "codexToggleSignOut");
    view.update(makeState({ snapshot: codexSignedInSnap, codexSignOutConfirmOpen: true }));
    const signOutRow = codexCard.querySelector(".confirm-row")!;
    assert.equal(signOutRow.hidden, false);
    const [confirmSignOutBtn, cancelSignOutBtn] = signOutRow.querySelectorAll("button");
    confirmSignOutBtn.click();
    cancelSignOutBtn.click();
    assert.deepEqual(calls.slice(-2), ["codexDisconnect", "codexCancelSignOut"]);

    const codexChips = codexCard.querySelectorAll(".m-chip");
    assert.equal(codexChips.length, 4);
    assert.equal(codexChips[0].getAttribute("aria-checked"), "true");
    assert.equal(codexChips[1].getAttribute("aria-checked"), "true");
    assert.equal(codexChips[2].getAttribute("aria-checked"), "false");
    assert.equal(codexChips[3].getAttribute("aria-checked"), "false");
    codexChips[0].dispatchEvent(new FakeEvent("mouseenter"));
    const codexTip = env.document.getElementById("model-tooltip")!;
    assert.equal(codexTip.classList.contains("visible"), true);
    assert.equal(codexTip.querySelector(".tip-sub"), null);
    codexChips[0].dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    codexChips[2].click();
    assert.equal(calls.at(-1), "codexToggleModel:gpt-6.1-terra");

    // 0-models state reveals Restore defaults
    const codexPausedSnap: SettingsSnapshot = {
      ...codexSignedInSnap,
      config: {
        ...codexSignedInSnap.config,
        providers: {
          ...codexSignedInSnap.config.providers,
          codex: { ...codexSignedInSnap.config.providers.codex, enabled_models: [] },
        },
      },
    };
    view.update(makeState({ snapshot: codexPausedSnap }));
    const codexZeroBox = codexCard.querySelector(".zero-models-note")!;
    assert.equal(codexZeroBox.hidden, false);
    codexZeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "codexRestoreDefaults");

    tooltip.destroy();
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

  it("drives symmetric Cloud-only Ollama card across unconfigured, configured, Replace/Cancel/Escape, 2-click Clear, 12 model chips & Usage limits", () => {
    const { view, root, calls, tooltip } = makeHarness();
    const offline = loadOfflineSnapshot();

    view.update(makeState({ snapshot: offline }));
    const cards = root.querySelectorAll(".provider-stack > .prov-card");
    assert.equal(cards[cards.length - 1]?.getAttribute("data-provider"), "opencode-go");
    assert.equal(cards[cards.length - 2]?.getAttribute("data-provider"), "openrouter");
    assert.equal(cards[cards.length - 3]?.getAttribute("data-provider"), "ollama");
    const ollamaCard = root.querySelector('[data-provider="ollama"]')!;
    assert.equal(ollamaCard.querySelector("h3.prov-title")?.textContent, "Ollama");

    // Cloud-only guardrail: zero connection-mode toggles or base_url inputs
    assert.equal(ollamaCard.querySelector('[role="switch"]'), null);
    assert.equal(ollamaCard.querySelector('input[type="radio"]'), null);
    assert.equal(ollamaCard.textContent.includes("11434"), false);

    const keyRow = ollamaCard.querySelector(".key-row")!;
    const keyLabel = keyRow.querySelector('label.visually-hidden[for="ollama-api-key"]');
    assert.ok(keyLabel);
    assert.equal(keyLabel.textContent, "Ollama API key");
    const keyInput = ollamaCard.querySelector("#ollama-api-key")!;
    const headerBtns = ollamaCard.querySelectorAll(".prov-actions button");
    const getKeyBtn = headerBtns.find((b) => b.textContent === "Get API key \u2197")!;
    const testBtn = headerBtns.find((b) => b.textContent === "Test")!;
    const replaceBtn = headerBtns.find((b) => b.textContent === "Replace")!;
    const clearBtn = headerBtns.find((b) => b.textContent === "Clear")!;
    const keyBtns = keyRow.querySelectorAll("button");
    const saveBtn = keyBtns.find((b) => b.textContent === "Save")!;
    const cancelEditBtn = keyBtns.find((b) => b.textContent === "Cancel")!;
    const modSec = ollamaCard.querySelector(".divider")!;
    const limitsSec = ollamaCard.querySelector("section[aria-labelledby=ollama-limits-title]")!;

    assert.ok(ollamaCard.textContent.includes("Not set"));
    assert.equal(getKeyBtn.hidden, false);
    assert.equal(testBtn.hidden, true);
    assert.equal(replaceBtn.hidden, true);
    assert.equal(clearBtn.hidden, true);
    assert.equal(keyRow.hidden, false);
    assert.equal(saveBtn.disabled, true);
    assert.equal(modSec.hidden, true);
    assert.equal(limitsSec.hidden, true);

    getKeyBtn.click();
    assert.equal(calls.at(-1), "open:https://ollama.com/settings/keys");

    // Draft typing + IME Enter guard + Enter save + focus guard
    keyInput.focus();
    keyInput.value = "ol_synthetic_draft";
    keyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(calls.at(-1), "ollamaDraft:ol_synthetic_draft");

    view.update(makeState({ snapshot: offline, ollamaApiKeyDraft: "ol_synthetic_draft" }));
    assert.equal(saveBtn.disabled, false);
    const beforeIme = calls.length;
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", isComposing: true }));
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter", keyCode: 229 }));
    assert.equal(calls.length, beforeIme);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Enter" }));
    assert.equal(calls.at(-1), "saveOllamaKey");

    const configuredSnap: SettingsSnapshot = {
      ...loadActiveSnapshot(),
      config: {
        ...loadActiveSnapshot().config,
        providers: {
          ...loadActiveSnapshot().config.providers,
          ollama: {
            ...loadActiveSnapshot().config.providers.ollama,
            api_key_configured: true,
            api_key_hint: "ol_t...5678",
          },
        },
      },
      ollama_balance: {
        snapshot: {
          included: { balance_usd: 14.25, allowance_usd: 20.0, period_until: null },
          purchased_balance_usd: 5.5,
          plan_tier: "pro",
        },
        fetched_at_ms: 1000,
        next_allowed_poll_at_ms: 2000,
        last_error: null,
        last_attempt_at_ms: 1000,
        refreshing: false,
      },
    };
    view.update(makeState({ snapshot: configuredSnap, ollamaApiKeyDraft: "" }));
    assert.equal(keyInput.value, "ol_synthetic_draft", "focus guard preserves active typing");
    view.clearOllamaKeyInputDom();
    assert.equal(keyInput.value, "");

    assert.ok(ollamaCard.textContent.includes("ol_t...5678"));
    assert.equal(keyRow.hidden, true);
    assert.equal(getKeyBtn.hidden, true);
    assert.equal(testBtn.hidden, false);
    assert.equal(replaceBtn.hidden, false);
    assert.equal(clearBtn.hidden, false);
    assert.equal(modSec.hidden, false);
    assert.equal(limitsSec.hidden, false);
    assert.equal(limitsSec.querySelectorAll(".codex-limit").length, 2);

    // Disconnected sidecar hides Usage limits
    view.update(makeState({ snapshot: configuredSnap, sidecarStatus: "disconnected" }));
    assert.equal(limitsSec.hidden, true);
    view.update(makeState({ snapshot: configuredSnap, sidecarStatus: "connected" }));
    assert.equal(limitsSec.hidden, false);

    // Inline ok feedback vs status-line error feedback
    const inlineStatus = ollamaCard.querySelector(".prov-inline-status")!;
    const statusLine = ollamaCard.querySelector(".status-line")!;
    view.update(
      makeState({
        snapshot: configuredSnap,
        ollamaKeyFeedback: { tone: "ok", text: "Connected \u00b7 Ollama Cloud" },
      }),
    );
    assert.equal(inlineStatus.hidden, false);
    assert.equal(statusLine.hidden, true);

    view.update(
      makeState({
        snapshot: configuredSnap,
        ollamaKeyFeedback: { tone: "err", text: "Ollama API key was rejected" },
      }),
    );
    assert.equal(inlineStatus.hidden, true);
    assert.equal(statusLine.hidden, false);

    // Replace -> Escape / Cancel
    replaceBtn.click();
    assert.equal(calls.at(-1), "openOllamaKeyEdit");
    view.update(makeState({ snapshot: configuredSnap, ollamaKeyEditOpen: true }));
    assert.equal(keyRow.hidden, false);
    assert.equal(cancelEditBtn.hidden, false);
    keyInput.dispatchEvent(new FakeEvent("keydown", { bubbles: true, key: "Escape" }));
    assert.equal(calls.at(-1), "cancelOllamaKeyEdit");
    cancelEditBtn.click();
    assert.equal(calls.at(-1), "cancelOllamaKeyEdit");

    // 2-click Clear confirm
    view.update(makeState({ snapshot: configuredSnap, ollamaKeyEditOpen: false }));
    clearBtn.click();
    assert.equal(calls.at(-1), "toggleOllamaClear");
    view.update(makeState({ snapshot: configuredSnap, ollamaClearConfirmOpen: true }));
    const confirmRow = ollamaCard.querySelector(".confirm-row")!;
    assert.equal(confirmRow.hidden, false);
    const [confirmClearBtn, cancelClearBtn] = confirmRow.querySelectorAll("button");
    confirmClearBtn.click();
    cancelClearBtn.click();
    assert.deepEqual(calls.slice(-2), ["clearOllamaKey", "cancelOllamaClear"]);

    // 12 model chips (4 default checked: deepseek-v4.1-flash:1017, gemma4:31b, glm-5.3, kimi-k3.1-pro) & 0-models Restore defaults
    const chips = ollamaCard.querySelectorAll(".m-chip");
    assert.equal(chips.length, 12);
    assert.equal(chips.filter((c) => c.getAttribute("aria-checked") === "true").length, 4);
    assert.equal(chips[1].getAttribute("aria-checked"), "true");
    assert.equal(chips[2].getAttribute("aria-checked"), "true");
    assert.equal(chips[3].getAttribute("aria-checked"), "true");
    assert.equal(chips[7].getAttribute("aria-checked"), "true");
    chips[0].click();
    assert.equal(calls.at(-1), "toggleOllamaModel:deepseek-v4-pro:0813");

    // Hovering/focusing Ollama chips renders "by <Publisher>" directly below .tip-title
    const tipEl = env.document.getElementById("model-tooltip")!;
    chips[6].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-sub", "tip-desc", "tip-meta num", "tip-price"],
    );
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Tencent");
    chips[6].dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    chips[0].dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by DeepSeek");
    chips[0].dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    const pausedOllama: SettingsSnapshot = {
      ...configuredSnap,
      config: {
        ...configuredSnap.config,
        providers: {
          ...configuredSnap.config.providers,
          ollama: { ...configuredSnap.config.providers.ollama, enabled_models: [] },
        },
      },
    };
    view.update(makeState({ snapshot: pausedOllama }));
    const zeroBox = ollamaCard.querySelector(".zero-models-note")!;
    assert.equal(zeroBox.hidden, false);
    zeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "restoreOllamaDefaults");

    tooltip.destroy();
  });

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
        ["deepseek-v4.1-flash:1017", "DeepSeek"],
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

    // Every provider with a published rate shows the card, not just Ollama.
    const gemini = CURATED_MODEL_CATALOG[0];
    assert.ok(getModelListPrice(gemini.id));
    tooltip.show(chip as unknown as HTMLElement, gemini);
    assert.deepEqual(cells(), [
      ["in", "$4.00"],
      ["cached", "$0.20"],
      ["out", "$20.00"],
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

interface ParsedSvgNode {
  tag: string;
  attrs: Record<string, string>;
  children: ParsedSvgNode[];
}

function parseSvgXml(xml: string): ParsedSvgNode {
  const stack: ParsedSvgNode[] = [];
  let root: ParsedSvgNode | null = null;
  const tokenRe = /<\s*(\/?)([A-Za-z][A-Za-z0-9:-]*)([^>]*?)(\/?)\s*>/g;
  const attrRe = /([A-Za-z_:][A-Za-z0-9_.:-]*)\s*=\s*"([^"]*)"/g;

  for (const match of xml.matchAll(tokenRe)) {
    const [, closing, tag, rawAttrs, selfClosing] = match;
    if (closing) {
      stack.pop();
      continue;
    }
    const attrs: Record<string, string> = {};
    for (const am of rawAttrs.matchAll(attrRe)) {
      attrs[am[1]] = am[2];
    }
    const node: ParsedSvgNode = { tag, attrs, children: [] };
    if (stack.length > 0) {
      stack[stack.length - 1].children.push(node);
    } else {
      root = node;
    }
    if (!selfClosing) {
      stack.push(node);
    }
  }
  assert.ok(root !== null, "expected root <svg> element in plugin/assets/logo.svg");
  return root;
}

function fakeSvgToTree(node: FakeElement): ParsedSvgNode {
  const attrs: Record<string, string> = {};
  for (const name of node.getAttributeNames()) {
    const val = node.getAttribute(name);
    if (val !== null) attrs[name] = val;
  }
  const children = node.children.map((child) => fakeSvgToTree(child));
  return { tag: node.tagName, attrs, children };
}

describe("createBrandMarkSvg parity with plugin/assets/logo.svg", () => {
  it("renders the exact twin-arch aurora SVG structure and attributes as plugin/assets/logo.svg", () => {
    const logoUrl = new URL("../../plugin/assets/logo.svg", import.meta.url);
    const expected = parseSvgXml(fs.readFileSync(logoUrl, "utf8"));
    // Root <svg> in the UI is sized by CSS (.brand-mark svg) and decorative.
    delete expected.attrs.xmlns;
    delete expected.attrs.width;
    delete expected.attrs.height;
    expected.attrs["aria-hidden"] = "true";
    expected.attrs.focusable = "false";

    const actualEl = createBrandMarkSvg() as unknown as FakeElement;
    assert.equal(actualEl.namespaceURI, "http://www.w3.org/2000/svg");
    const actual = fakeSvgToTree(actualEl);

    assert.deepEqual(actual, expected);
  });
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

describe("FakeDom hardening (capture scroll, :popover-open selectors, attribute sync, focus guard)", () => {
  it("dispatches capture listeners top-down on non-bubbling scroll events, dismissing #quota-popover", (t) => {
    const scroller = env.document.createElement("main");
    scroller.className = "pane-scroll";
    env.document.body.append(scroller);

    const view = createCodexLimitsView();
    t.after(() => view.destroy());
    const root = view.root as unknown as FakeElement;
    scroller.append(root);

    const nowMs = Date.UTC(2026, 4, 15, 12, 0, 0);
    view.update(true, {
      five_hour: { used_percent: 20, observed_at_ms: nowMs },
      weekly: { used_percent: 10, observed_at_ms: nowMs },
    });

    const tile = root.querySelector(".codex-limit")!;
    tile.dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    assert.equal(pop.classList.contains("visible"), true);

    // Non-bubbling scroll on descendant .pane-scroll still hits document capture-phase scroll listener
    scroller.dispatchEvent(new FakeEvent("scroll"));
    assert.equal(
      pop.classList.contains("visible"),
      false,
      "capture-phase document scroll listener must dismiss #quota-popover",
    );

    // Phase ordering & removeEventListener capture matching
    const order: string[] = [];
    const onCapture = () => order.push("doc-capture");
    const onBubble = () => order.push("doc-bubble");
    const onTargetBubble = () => order.push("target-bubble");
    env.document.addEventListener("custom-evt", onCapture, { capture: true });
    env.document.addEventListener("custom-evt", onBubble);
    scroller.addEventListener("custom-evt", onTargetBubble);

    scroller.dispatchEvent(new FakeEvent("custom-evt", { bubbles: true }));
    assert.deepEqual(order, ["doc-capture", "target-bubble", "doc-bubble"]);

    // Removing bubble listener leaves capture listener intact, and vice versa
    env.document.removeEventListener("custom-evt", onCapture, false);
    order.length = 0;
    scroller.dispatchEvent(new FakeEvent("custom-evt", { bubbles: false }));
    assert.deepEqual(order, ["doc-capture", "target-bubble"]);

    env.document.removeEventListener("custom-evt", onCapture, true);
    env.document.removeEventListener("custom-evt", onBubble);
    scroller.removeEventListener("custom-evt", onTargetBubble);
  });

  it("matches :popover-open inside complex selectors, syncs hidden/disabled/open attributes, and guards disabled/hidden focus()", () => {
    env.enableNativePopover();
    const pop = env.document.createElement("div") as FakeElement & {
      showPopover?: () => void;
      hidePopover?: () => void;
    };
    pop.setAttribute("popover", "auto");
    pop.className = "hdr-popover";
    env.document.body.append(pop);

    assert.equal(pop.matches("[popover]:popover-open"), false);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), []);

    pop.showPopover?.();
    assert.equal(pop.matches("[popover]:popover-open"), true);
    assert.equal(pop.matches("div.hdr-popover:popover-open"), true);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), [pop]);

    pop.hidePopover?.();
    assert.equal(pop.matches("[popover]:popover-open"), false);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), []);

    const btn = env.document.createElement("button");
    const details = env.document.createElement("details");
    const box = env.document.createElement("div");
    env.document.body.append(btn, details, box);

    btn.disabled = true;
    details.open = true;
    box.hidden = true;
    assert.deepEqual(env.document.querySelectorAll("[disabled]"), [btn]);
    assert.deepEqual(env.document.querySelectorAll("details[open]"), [details]);
    assert.deepEqual(env.document.querySelectorAll("[hidden]"), [box]);

    btn.removeAttribute("disabled");
    details.removeAttribute("open");
    box.removeAttribute("hidden");
    assert.equal(btn.disabled, false);
    assert.equal(details.open, false);
    assert.equal(box.hidden, false);

    // focus() no-ops when disabled or hidden, and dispatches focus + bubbling focusin when focusable
    const seen: string[] = [];
    env.document.body.addEventListener("focusin", (e) => seen.push(`body:${e.type}`));
    btn.addEventListener("focus", (e) => seen.push(`btn:${e.type}:${e.bubbles}`));

    btn.disabled = true;
    btn.focus();
    assert.equal(env.document.activeElement, null);
    assert.deepEqual(seen, []);

    btn.disabled = false;
    btn.hidden = true;
    btn.focus();
    assert.equal(env.document.activeElement, null);
    assert.deepEqual(seen, []);

    btn.hidden = false;
    btn.focus();
    assert.equal(env.document.activeElement, btn);
    assert.deepEqual(seen, ["btn:focus:false", "body:focusin"]);
  });
});
