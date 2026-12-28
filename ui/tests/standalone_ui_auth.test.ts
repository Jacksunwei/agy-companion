import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { buildBannerNode, computeBannerSignature } from "../src/banners.ts";
import { DEFAULT_MODEL_PRESETS } from "../src/catalogs.ts";
import { createTooltipController } from "../src/dom.ts";
import { buildMonitorView, computeMonitorSignature } from "../src/monitor.ts";
import { buildProxySessionFallbackCard } from "../src/monitor_fallback.ts";
import { chooseInitialTab, needsSettingsAttention } from "../src/state.ts";
import { bootstrapBrowserAuth, isBrowserAuthMode } from "../src/transport.ts";
import type { SettingsSnapshot, StatsSnapshot, UpdateStatusSnapshot } from "../src/types.ts";
import { createUpdateHeaderController } from "../src/update_header.ts";
import { createUpgradePoller } from "../src/upgrade_poller.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";
import { loadActiveSnapshot, loadOfflineSnapshot, makeState } from "./helpers/fixtures.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

function installBrowserAuthMeta(doc = env.document): void {
  const meta = doc.createElement("meta");
  meta.setAttribute("name", "agyc-auth-mode");
  meta.setAttribute("content", "browser");
  doc.documentElement.append(meta);
}

function makeUpgradeStatus(overrides: Partial<UpdateStatusSnapshot> = {}): UpdateStatusSnapshot {
  return {
    state: "upgraded",
    channel: "npx",
    current_version: "1.1.0",
    latest_version: "1.2.0",
    can_one_click_upgrade: true,
    fallback_command: "npx -y agy-companion@latest install",
    checked_at_ms: 1_760_000_000_000,
    error: null,
    checking: false,
    check_error: null,
    last_attempt_at_ms: null,
    manual_cooldown_remaining_secs: null,
    auto_check_enabled: true,
    auto_check_disabled_by_env: false,
    ...overrides,
  };
}

describe("Browser auth detection & bootstrapBrowserAuth", () => {
  it("isBrowserAuthMode detects meta[name=agyc-auth-mode][content=browser]", () => {
    assert.equal(isBrowserAuthMode(env.document as unknown as Document), false);

    const otherMeta = env.document.createElement("meta");
    otherMeta.setAttribute("name", "agyc-auth-mode");
    otherMeta.setAttribute("content", "sidecar");
    env.document.documentElement.append(otherMeta);
    assert.equal(isBrowserAuthMode(env.document as unknown as Document), false);

    installBrowserAuthMeta();
    assert.equal(isBrowserAuthMode(env.document as unknown as Document), true);
  });

  it("strips ?code= via replaceState, exchanges code via POST /_api/exchange, and falls back to /_api/refresh_token on 401", async () => {
    const replaced: string[] = [];
    const calls: Array<{ url: string; credentials?: RequestCredentials; body: string }> = [];

    const okExchange = await bootstrapBrowserAuth({
      search: "?code=one-time-123&theme=dark",
      pathname: "/",
      hash: "#monitor",
      replaceState: (url: string) => replaced.push(url),
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        const url = typeof input === "string" ? input : input.toString();
        calls.push({ url, credentials: init?.credentials, body: String(init?.body ?? "") });
        return Response.json({ token: "mem-tok-1" }, { status: 200 });
      }) as typeof fetch,
    });
    assert.deepEqual(okExchange, { ok: true, token: "mem-tok-1" });
    assert.deepEqual(replaced, ["/#monitor"]);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "/_api/exchange");
    assert.equal(calls[0].credentials, "same-origin");
    assert.deepEqual(JSON.parse(calls[0].body), { code: "one-time-123" });

    // Burned code (401 on /_api/exchange) -> falls through once to /_api/refresh_token
    replaced.length = 0;
    calls.length = 0;
    const tab2Fallback = await bootstrapBrowserAuth({
      search: "?code=burned-456",
      pathname: "",
      hash: "",
      replaceState: (url: string) => replaced.push(url),
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        const url = typeof input === "string" ? input : input.toString();
        calls.push({ url, credentials: init?.credentials, body: String(init?.body ?? "") });
        if (url === "/_api/exchange") {
          return Response.json({ ok: false, error: "code_burned" }, { status: 401 });
        }
        return Response.json({ token: "refreshed-tok-2" }, { status: 200 });
      }) as typeof fetch,
    });
    assert.deepEqual(tab2Fallback, { ok: true, token: "refreshed-tok-2" });
    assert.deepEqual(replaced, ["/"]);
    assert.deepEqual(
      calls.map((c) => c.url),
      ["/_api/exchange", "/_api/refresh_token"],
    );
    assert.equal(calls[1].body, "{}");

    // Reload with no ?code= -> skips /_api/exchange and calls /_api/refresh_token
    calls.length = 0;
    const reloadOk = await bootstrapBrowserAuth({
      search: "",
      pathname: "/",
      hash: "",
      replaceState: (url: string) => replaced.push(url),
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        const url = typeof input === "string" ? input : input.toString();
        calls.push({ url, credentials: init?.credentials, body: String(init?.body ?? "") });
        return Response.json({ token: "cookie-tok-3" }, { status: 200 });
      }) as typeof fetch,
    });
    assert.deepEqual(reloadOk, { ok: true, token: "cookie-tok-3" });
    assert.deepEqual(calls.map((c) => c.url), ["/_api/refresh_token"]);

    // Both exchange (401) and refresh_token (401) fail -> expired: true
    const failed = await bootstrapBrowserAuth({
      search: "?code=expired-789",
      pathname: "/",
      hash: "",
      replaceState: () => {},
      fetchImpl: (async () =>
        Response.json({ ok: false, error: "session_expired" }, { status: 401 })) as typeof fetch,
    });
    assert.equal(failed.ok, false);
    if (!failed.ok) {
      assert.equal(failed.expired, true);
    }
  });
});

describe("mountApp standalone browser auth lifecycle", () => {
  it("exchanges ?code= into memory token, keeps standalone=false, strips URL, and fetches settings", async (t) => {
    installBrowserAuthMeta();
    const replacedUrls: string[] = [];
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("http://127.0.0.1:4321/?code=boot-abc&theme=light"),
      history: {
        replaceState: (_data: unknown, _title: string, url: string) => {
          replacedUrls.push(url);
        },
      },
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const root = env.document.createElement("div");
    root.id = "app";
    env.document.body.append(root);

    const active = loadActiveSnapshot();
    const requests: Array<{ url: string; token: string | null }> = [];
    t.mock.method(globalThis, "fetch", async (url: string, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      requests.push({ url, token: headers["X-Sidecar-Token"] ?? null });
      if (url === "/_api/exchange") {
        return Response.json({ token: "browser-mem-token" });
      }
      if (url === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      return Response.json({
        ...active,
        host_surface: "standalone_browser",
        launcher_integration: active.launcher_integration
          ? { ...active.launcher_integration, enabled: true, hybrid_active: false }
          : null,
      });
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      // Must NOT show Preview mode while bootstrapping
      assert.equal(root.textContent.includes("Preview mode"), false);
      await setImmediate();
      await setImmediate();

      assert.deepEqual(replacedUrls, ["/"]);
      assert.equal(requests[0].url, "/_api/exchange");
      assert.equal(requests[1].url, "/_api/get_settings");
      assert.equal(requests[1].token, "browser-mem-token");
      assert.equal(root.textContent.includes("Preview mode"), false);
      assert.ok(root.textContent.includes("Local proxy is ready"));
      // Settings tab amber dot suppressed when standalone_browser + byomConfigured + li.enabled
      assert.equal((root.querySelector("#tab-settings .tab-dot") as FakeElement | null)?.hidden, true);
    } finally {
      mounted.destroy();
    }
  });

  it("transitions to session_expired without Preview mode or Reload panel loop when auth bootstrap fails", async (t) => {
    installBrowserAuthMeta();
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("http://127.0.0.1:4321/?code=bad-code"),
      history: { replaceState: () => {} },
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const root = env.document.createElement("div");
    root.id = "app";
    env.document.body.append(root);

    let settingsFetchCount = 0;
    t.mock.method(globalThis, "fetch", async (url: string) => {
      if (url === "/_api/get_settings") settingsFetchCount += 1;
      return Response.json({ ok: false, error: "expired" }, { status: 401 });
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      await setImmediate();
      await setImmediate();

      assert.equal(settingsFetchCount, 0);
      assert.equal(root.textContent.includes("Preview mode"), false);
      assert.ok(root.textContent.includes("Session expired"));
      assert.ok(
        root.textContent.includes("Re-run 'agy-companion ui' or open a fresh link to reconnect."),
      );
      const reloadBtns = root
        .querySelectorAll("button")
        .filter((b) => b.textContent.includes("Reload panel"));
      assert.equal(reloadBtns.length, 0);
      // Tabs remain navigable cleanly
      root.querySelector("#tab-settings")!.click();
      assert.equal(root.querySelector("#panel-settings")?.hidden, false);
    } finally {
      mounted.destroy();
    }
  });
});

describe("needsSettingsAttention, UpgradePoller, update_header & banners in standalone_browser", () => {
  it("needsSettingsAttention suppresses amber dot in standalone_browser when byomConfigured && li.enabled", () => {
    const active = loadActiveSnapshot();
    const standaloneReady: SettingsSnapshot = {
      ...active,
      host_surface: "standalone_browser",
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    assert.equal(needsSettingsAttention(standaloneReady), false);
    // Desktop sidecar with identical flags still flags attention
    assert.equal(
      needsSettingsAttention({ ...standaloneReady, host_surface: "desktop_sidecar" }),
      true,
    );
    // Standalone browser with disabled Unix proxy still flags attention
    assert.equal(
      needsSettingsAttention({
        ...standaloneReady,
        launcher_integration: standaloneReady.launcher_integration
          ? { ...standaloneReady.launcher_integration, state: "disabled", enabled: false }
          : null,
      }),
      true,
    );
    // Standalone browser with zero BYOM providers configured still flags attention
    const day0 = loadOfflineSnapshot();
    assert.equal(
      needsSettingsAttention({
        ...day0,
        host_surface: "standalone_browser",
        launcher_integration: standaloneReady.launcher_integration,
      }),
      true,
    );
  });

  it("UpgradePoller suppresses auto-reload on standalone_browser and update_header omits Reload panel CTA", async () => {
    let reloads = 0;
    const statusUpdates: UpdateStatusSnapshot[] = [];
    const poller = createUpgradePoller({
      pollUpdateStatus: async () => ({
        ok: true,
        data: makeUpgradeStatus({ state: "upgraded", current_version: "1.1.0", latest_version: "1.2.0" }),
      }),
      getPlatform: () => "macos",
      getHostSurface: () => "standalone_browser",
      onUpdateStatus: (status) => statusUpdates.push(status),
      onHoldingChange: () => {},
      onDisconnectTimeout: () => {},
      reloadPage: () => {
        reloads += 1;
      },
    });

    const snap: SettingsSnapshot = {
      ...loadActiveSnapshot(),
      platform: "macos",
      host_surface: "standalone_browser",
      binary_version: "1.1.0",
      update: makeUpgradeStatus({ state: "upgrading", current_version: "1.1.0", latest_version: "1.2.0" }),
    };
    poller.syncSettingsSnapshot(snap);
    poller.onWake();
    await setImmediate();
    assert.equal(reloads, 0);
    assert.equal(poller.didAutoReload(), false);
    assert.equal(statusUpdates.length, 1);
    assert.equal(statusUpdates[0].state, "upgraded");
    poller.destroy();

    const root = document.createElement("div") as unknown as HTMLElement;
    const brand = document.createElement("div") as unknown as HTMLElement;
    root.append(brand);
    document.body.append(root);
    let headerReloads = 0;
    const ctrl = createUpdateHeaderController(brand, root, {
      onCheckUpdate: () => {},
      onStartUpgrade: () => {},
      onReloadPanel: () => {
        headerReloads += 1;
      },
      onToast: () => {},
    });
    ctrl.update({
      connected: true,
      standalone: false,
      snapshot: {
        ...loadActiveSnapshot(),
        platform: "macos",
        host_surface: "standalone_browser",
        binary_version: "1.1.0",
        update: makeUpgradeStatus({ state: "upgraded", current_version: "1.1.0", latest_version: "1.2.0" }),
      },
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(ctrl.upgradeBtn.textContent, "\u2713 Updated");
    assert.equal(ctrl.versionPopover.textContent?.includes("Updated to v1.2.0"), true);
    assert.equal(
      ctrl.versionPopover.textContent?.includes("Restart 'agy-companion ui' to load the new UI."),
      true,
    );
    assert.equal(ctrl.upgradeBtn.textContent?.includes("Reload panel"), false);
    ctrl.upgradeBtn.dispatchEvent(new FakeEvent("click") as unknown as Event);
    assert.equal(headerReloads, 0);
    assert.equal(
      ctrl.upgradePopover.textContent?.includes("Restart 'agy-companion ui' to load the new UI."),
      true,
    );
    ctrl.destroy();
  });

  it("banners.ts renders standalone_browser session_expired, disconnected, and calm Priority 4 .banner.info", () => {
    const base = loadActiveSnapshot();
    let reloadCalls = 0;
    const actions = {
      onRecheck: () => {},
      onEnableProxy: () => {},
      onDismissCatalogReminder: () => {},
      onToast: () => {},
      onReloadPanel: () => {
        reloadCalls += 1;
      },
      onReopenWithCompanion: () => {},
      onCancelReopen: () => {},
    };

    const expiredSnap = { ...base, host_surface: "standalone_browser" as const };
    const expiredNode = buildBannerNode(
      makeState({ snapshot: expiredSnap, sidecarStatus: "session_expired" }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(expiredNode.querySelector("b")?.textContent, "Session expired");
    assert.equal(
      expiredNode.querySelector(".sub")?.textContent,
      "Re-run 'agy-companion ui' or open a fresh link to reconnect.",
    );
    assert.equal(expiredNode.querySelector("button"), null);
    assert.equal(reloadCalls, 0);

    // Also applies when snapshot is null (bootstrap failed) via browserAuthMode flag
    const expiredNullSnap = buildBannerNode(
      makeState({ snapshot: null, sidecarStatus: "session_expired" }),
      actions,
      1000,
      true,
    ) as unknown as FakeElement;
    assert.equal(
      expiredNullSnap.querySelector(".sub")?.textContent,
      "Re-run 'agy-companion ui' or open a fresh link to reconnect.",
    );
    assert.equal(expiredNullSnap.querySelector("button"), null);
    assert.notEqual(
      computeBannerSignature(makeState({ snapshot: null, sidecarStatus: "session_expired" }), 1000, false),
      computeBannerSignature(makeState({ snapshot: null, sidecarStatus: "session_expired" }), 1000, true),
    );

    const discNode = buildBannerNode(
      makeState({ snapshot: expiredSnap, sidecarStatus: "disconnected" }),
      actions,
    ) as unknown as FakeElement;
    assert.equal(discNode.querySelector("b")?.textContent, "UI server stopped");
    assert.equal(
      discNode.querySelector(".sub")?.textContent,
      "UI server stopped \u2014 re-run 'agy-companion ui' to reconnect.",
    );

    const p4ReadySnap: SettingsSnapshot = {
      ...base,
      host_surface: "standalone_browser",
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    const p4Node = buildBannerNode(makeState({ snapshot: p4ReadySnap }), actions) as unknown as FakeElement;
    assert.equal(p4Node.className, "banner info");
    assert.equal(p4Node.querySelector("b")?.textContent, "Local proxy is ready");
    assert.equal(
      p4Node.querySelector(".sub")?.textContent,
      "Start agyc or agyc --hub to load your enabled models.",
    );
    assert.ok(
      computeBannerSignature(makeState({ snapshot: p4ReadySnap }), 1000).includes("standalone_browser"),
    );
  });

  it("defaults standalone_browser to settings tab even when providers and hybrid mode are active", () => {
    const base = loadActiveSnapshot();
    const standaloneActive: SettingsSnapshot = {
      ...base,
      host_surface: "standalone_browser",
      ls_telemetry_active: true,
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: true }
        : null,
    };
    assert.equal(chooseInitialTab(standaloneActive, true), "settings");
    assert.equal(
      chooseInitialTab({ ...standaloneActive, host_surface: "desktop_sidecar" }, true),
      "monitor",
    );
    assert.equal(
      chooseInitialTab({ ...standaloneActive, host_surface: "hub_sidecar" }, true),
      "monitor",
    );
  });

  it("defaults standalone browser auth mode to dark theme and settings tab even under OS light preference", async (t) => {
    installBrowserAuthMeta();
    const hostEvents = env.document.createElement("div");
    const win = env.window as unknown as Record<string, unknown>;
    const origMatchMedia = win.matchMedia;
    const origLocation = win.location;
    const origHistory = win.history;
    const origAdd = win.addEventListener;
    const origRemove = win.removeEventListener;
    Object.assign(env.window, {
      location: new URL("http://127.0.0.1:4141/"),
      history: { replaceState: () => {} },
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
      removeEventListener: hostEvents.removeEventListener.bind(hostEvents),
      matchMedia: () => ({
        matches: true,
        addEventListener: () => {},
        removeEventListener: () => {},
      }),
    });
    t.mock.method(globalThis, "fetch", async () =>
      Response.json({ ok: false, error: "expired" }, { status: 401 }),
    );
    const root = env.document.createElement("div");
    env.document.body.append(root);
    const mounted = mountApp({ root: root as unknown as HTMLElement });
    assert.ok(mounted);
    try {
      assert.equal(env.document.documentElement.dataset.theme, "dark");
      assert.equal(root.getAttribute("data-theme"), "dark");
      assert.equal(root.querySelector("#tab-settings")?.getAttribute("aria-selected"), "true");
      assert.equal(root.querySelector("#tab-monitor")?.getAttribute("aria-selected"), "false");
      await setImmediate();
    } finally {
      mounted.destroy();
      win.matchMedia = origMatchMedia;
      win.location = origLocation;
      win.history = origHistory;
      win.addEventListener = origAdd;
      win.removeEventListener = origRemove;
    }
  });
});

describe("Unscoped Monitor parity & buildProxySessionFallbackCard", () => {
  it("renders Latest session title when unscoped on non-desktop surface with session_usage", () => {
    const base = loadActiveSnapshot();
    const state = makeState({
      snapshot: { ...base, host_surface: "standalone_browser" },
    });
    const host = env.document.createElement("div");
    host.append(buildMonitorView(state, undefined, false) as unknown as FakeElement);
    const headings = host.querySelectorAll("h2.sec-t").map((el) => el.textContent);
    assert.ok(headings.includes("Latest session"));

    const desktopHost = env.document.createElement("div");
    desktopHost.append(
      buildMonitorView(makeState({ snapshot: { ...base, host_surface: "desktop_sidecar" } }), undefined, false) as unknown as FakeElement,
    );
    assert.equal(desktopHost.textContent.includes("Latest session"), false);
  });

  it("renders Live proxy session fallback card instead of No calls yet when unscoped session_usage is empty and stats.usage.requests > 0", () => {
    const base = loadActiveSnapshot();
    const stats: StatsSnapshot = {
      usage: {
        requests: 3,
        prompt_tokens: 120_000,
        cached_tokens: 90_000,
        output_tokens: 1_500,
        reasoning_tokens: 250,
        cache_hit_ratio: 0.75,
      },
      proxy_rss_bytes: 20_000_000,
      max_context_tokens: null,
      recent_calls: [
        {
          timestamp_ms: 1747300200000,
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-neon",
          input_tokens: 40_000,
          cached_tokens: 30_000,
          output_tokens: 500,
          reasoning_tokens: 100,
          latency_ms: 420,
          cold_start: false,
          cache_break: false,
        },
      ],
      by_model: [
        {
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-neon",
          requests: 3,
          input_tokens: 120_000,
          cached_tokens: 90_000,
          output_tokens: 1_500,
          reasoning_tokens: 250,
          total_latency_ms: 1200,
        },
      ],
    };

    const host = env.document.createElement("div");
    const tooltip = createTooltipController(host as unknown as HTMLElement);
    const state = makeState({
      snapshot: {
        ...base,
        host_surface: "standalone_browser",
        stats,
      },
    });
    // Set session_usage explicitly to null after makeState (which mirrors stats by default for legacy fixtures).
    state.snapshot = { ...state.snapshot!, session_usage: null };
    host.append(buildMonitorView(state, tooltip, false) as unknown as FakeElement);
    assert.equal(host.textContent.includes("No calls yet"), false);
    assert.ok(host.textContent.includes("Live proxy session"));
    assert.ok(host.textContent.includes("Overall usage"));
    assert.deepEqual(
      host.querySelectorAll(".tile .tile-k").map((k) => k.textContent),
      ["Session cache", "Input", "Output"],
    );
    assert.ok((host.querySelector(".cost-foot-val")?.textContent ?? "").startsWith("\u2248 $"));
    assert.ok(host.textContent.includes("AI Studio"));

    // Also when session_usage exists with totals.requests === 0
    const emptySessionHost = env.document.createElement("div");
    const emptySessionState = makeState({
      snapshot: {
        ...base,
        host_surface: "standalone_browser",
        stats,
        session_usage: {
          totals: { requests: 0, input: 0, cached: 0, output: 0, reasoning: 0, cache_hit_ratio: 0 },
          by_model: [],
          generated_at_utc: "2026-05-15T10:00:00Z",
        },
      },
    });
    emptySessionHost.append(buildMonitorView(emptySessionState, tooltip, false) as unknown as FakeElement);
    assert.equal(emptySessionHost.textContent.includes("No calls yet"), false);
    assert.ok(emptySessionHost.textContent.includes("Live proxy session"));

    // Standalone buildProxySessionFallbackCard works directly
    const directHost = env.document.createElement("div");
    directHost.append(
      buildProxySessionFallbackCard(stats, DEFAULT_MODEL_PRESETS, tooltip) as unknown as FakeElement,
    );
    assert.ok(directHost.textContent.includes("Live proxy session"));
    assert.ok(directHost.textContent.includes("Overall usage"));
    assert.equal(directHost.querySelectorAll(".tile").length, 3);
    assert.notEqual(
      computeMonitorSignature(state, false),
      computeMonitorSignature(state, true),
    );
    tooltip.destroy();
  });

  it("renders .bk-bar-sub segments on Live proxy session fallback card for pure-subagent and mixed StatsSnapshot.by_model rows", () => {
    const base = loadActiveSnapshot();
    const statsWithSubs: StatsSnapshot = {
      usage: {
        requests: 7,
        prompt_tokens: 300_000,
        cached_tokens: 210_000,
        output_tokens: 3_500,
        reasoning_tokens: 200,
        cache_hit_ratio: 0.7,
      },
      proxy_rss_bytes: 22_000_000,
      max_context_tokens: null,
      recent_calls: [],
      by_model: [
        {
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-hydrogen",
          requests: 5,
          input_tokens: 200_000,
          cached_tokens: 150_000,
          output_tokens: 2_500,
          reasoning_tokens: 150,
          total_latency_ms: 1500,
          subagent: {
            requests: 2,
            input_tokens: 80_000,
            cached_tokens: 60_000,
            output_tokens: 1_000,
            reasoning_tokens: 50,
          },
        },
        {
          provider: "gemini",
          source: "proxy",
          model: "gemini-4-neon",
          requests: 2,
          input_tokens: 100_000,
          cached_tokens: 60_000,
          output_tokens: 1_000,
          reasoning_tokens: 50,
          total_latency_ms: 800,
          subagent: {
            requests: 2,
            input_tokens: 100_000,
            cached_tokens: 60_000,
            output_tokens: 1_000,
            reasoning_tokens: 50,
          },
        },
      ],
    };

    const host = env.document.createElement("div");
    const state = makeState({
      snapshot: {
        ...base,
        host_surface: "standalone_browser",
        stats: statsWithSubs,
      },
    });
    state.snapshot = { ...state.snapshot!, session_usage: null };
    host.append(buildMonitorView(state, undefined, false) as unknown as FakeElement);

    assert.ok(host.textContent.includes("Live proxy session"));
    assert.ok(host.textContent.includes("Overall usage"));
    assert.ok(host.querySelector(".bk-legend"));

    const items = host.querySelectorAll(".breakdown-list > div");
    assert.equal(items.length, 2);
    const mixedItem = items.find((item) => item.textContent.includes("5 calls (3 main \u00b7 2 sub-agents)"));
    const pureSubItem = items.find((item) => item.textContent.includes("2 sub-agent calls"));
    assert.ok(mixedItem);
    assert.ok(pureSubItem);

    // Mixed main + sub-agent row renders main fill + gap + sub fill
    assert.equal(mixedItem.querySelectorAll(".bk-bar-fill").length, 1);
    assert.equal(mixedItem.querySelectorAll(".bk-bar-gap").length, 1);
    const mixedSub = mixedItem.querySelector(".bk-bar-sub");
    assert.ok(mixedSub);
    assert.ok(mixedSub.title.startsWith("Sub-agents:"));
    assert.ok(mixedSub.title.includes("2 calls"));

    // Pure sub-agent row renders ONLY .bk-bar-sub (no .bk-bar-fill)
    assert.equal(pureSubItem.querySelectorAll(".bk-bar-fill").length, 0);
    assert.equal(pureSubItem.querySelectorAll(".bk-bar-gap").length, 0);
    const pureSub = pureSubItem.querySelector(".bk-bar-sub");
    assert.ok(pureSub);
    assert.ok(pureSub.title.startsWith("Sub-agents:"));
    assert.ok(pureSub.title.includes("2 calls"));
  });
});
