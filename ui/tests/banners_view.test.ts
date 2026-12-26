import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { buildBannerNode, computeBannerSignature } from "../src/banners.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { loadActiveSnapshot, loadOfflineSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeElement, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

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

    // Linux lsCacheWarmed=true prompts Ctrl+R / View → Reload with Dismiss button
    const linuxWarmedNode = buildBannerNode(
      makeState({
        snapshot: { ...base, platform: "linux", last_catalog_refresh_at_ms: null },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(linuxWarmedNode);
    assert.equal(linuxWarmedNode.className, "banner info banner-dismissible");
    assert.equal(linuxWarmedNode.getAttribute("role"), "status");
    assert.ok(linuxWarmedNode.textContent.includes("Model list updated"));
    assert.ok(
      linuxWarmedNode.textContent.includes(
        "Reload Antigravity (Ctrl+R or View \u2192 Reload) to update the model list.",
      ),
    );
    assert.equal(linuxWarmedNode.textContent.includes("\u2318R"), false);
    const linuxDismissBtn = linuxWarmedNode.querySelector("button.banner-dismiss")!;
    assert.ok(linuxDismissBtn);
    assert.equal(linuxDismissBtn.getAttribute("aria-label"), "Dismiss");
    linuxDismissBtn.click();
    assert.equal(calls.dismissCatalog, 3);

    // Windows falls back to Quit & reopen copy even if lsCacheWarmed is defensively true
    const winNode = buildBannerNode(
      makeState({
        snapshot: { ...base, platform: "windows", last_catalog_refresh_at_ms: null },
        catalogRefreshReminder: warmedReminder,
      }),
      actions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(winNode);
    assert.ok(
      winNode.textContent.includes(
        "Quit & reopen Antigravity, or wait up to ~5m for the model list to update.",
      ),
    );
    assert.equal(winNode.textContent.includes("\u2318R"), false);
    assert.equal(winNode.textContent.includes("Ctrl+R"), false);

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

    // lsCacheWarmed=true on macOS and Linux stays stable across time ticks and flips when toggling lsCacheWarmed
    for (const platform of ["macos", "linux"] as const) {
      const warmedState = makeState({
        snapshot: { ...active, platform },
        catalogRefreshReminder: { ...reminder, lsCacheWarmed: true },
      });
      const platformRemState = makeState({
        snapshot: { ...active, platform },
        catalogRefreshReminder: reminder,
      });
      assert.equal(
        computeBannerSignature(warmedState, t0),
        computeBannerSignature(warmedState, tLaterBucket),
      );
      assert.notEqual(
        computeBannerSignature(warmedState, t0),
        computeBannerSignature(platformRemState, t0),
      );
    }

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

