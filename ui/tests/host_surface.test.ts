import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { setImmediate } from "node:timers/promises";
import { createAdvancedSettingsSection } from "../src/advanced_settings.ts";
import { mountApp } from "../src/app.ts";
import { buildBannerNode, computeBannerSignature } from "../src/banners.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import {
  createTooltipController,
  formatCatalogRefreshCopy,
  quitReopenCapitalized,
  quitReopenSentence,
} from "../src/dom.ts";
import { createFooterController } from "../src/footer.ts";
import { buildMonitorView, computeMonitorSignature } from "../src/monitor.ts";
import { createModelChipStrip } from "../src/provider_card.ts";
import { createCatalogRefreshReminder, supportsLsFastReload } from "../src/state.ts";
import { detectSidecarContext, inferThemeFromCssVars } from "../src/transport.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { FakeElement, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";
import { loadActiveSnapshot, loadFixture, makeState } from "./helpers/fixtures.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("HostSurface decoder & LS fast reload", () => {
  it("defaults omitted or unknown host_surface to desktop_sidecar and preserves hub_sidecar/standalone_browser", () => {
    const raw = loadFixture<Record<string, unknown>>("settings_snapshot_active.json");
    const omitted = parseSettingsSnapshot(raw);
    assert.ok(omitted);
    assert.equal(omitted.host_surface, "desktop_sidecar");

    const unknown = parseSettingsSnapshot({ ...raw, host_surface: "unknown_surface" });
    assert.ok(unknown);
    assert.equal(unknown.host_surface, "desktop_sidecar");

    const hub = parseSettingsSnapshot({ ...raw, host_surface: "hub_sidecar" });
    assert.ok(hub);
    assert.equal(hub.host_surface, "hub_sidecar");

    const browser = parseSettingsSnapshot({ ...raw, host_surface: "standalone_browser" });
    assert.ok(browser);
    assert.equal(browser.host_surface, "standalone_browser");
  });

  it("supportsLsFastReload enables macos/linux across surfaces and windows only on hub_sidecar", () => {
    assert.equal(supportsLsFastReload("macos"), true);
    assert.equal(supportsLsFastReload("linux"), true);
    assert.equal(supportsLsFastReload("windows"), false);

    assert.equal(supportsLsFastReload("windows", "desktop_sidecar"), false);
    assert.equal(supportsLsFastReload("windows", "hub_sidecar"), true);
    assert.equal(supportsLsFastReload("windows", "standalone_browser"), false);
    assert.equal(supportsLsFastReload("macos", "hub_sidecar"), true);
    assert.equal(supportsLsFastReload("linux", "standalone_browser"), true);

    const base = loadActiveSnapshot();
    const winHubReminder = createCatalogRefreshReminder(
      null,
      {
        ...base,
        platform: "windows",
        host_surface: "hub_sidecar",
        ls_catalog_refreshed: true,
      },
      1_747_300_000_000,
    );
    assert.ok(winHubReminder);
    assert.equal(winHubReminder.lsCacheWarmed, true);

    const winDesktopReminder = createCatalogRefreshReminder(
      null,
      {
        ...base,
        platform: "windows",
        host_surface: "desktop_sidecar",
        ls_catalog_refreshed: true,
      },
      1_747_300_000_000,
    );
    assert.ok(winDesktopReminder);
    assert.equal(winDesktopReminder.lsCacheWarmed, false);
  });
});

describe("HostSurface copy helpers in dom.ts", () => {
  it("preserves desktop_sidecar copy and adapts hub_sidecar & standalone_browser", () => {
    assert.equal(quitReopenSentence("macos"), "quit (\u2318Q) and reopen Antigravity");
    assert.equal(quitReopenCapitalized("macos"), "Quit (\u2318Q) and reopen Antigravity");
    assert.equal(
      formatCatalogRefreshCopy("macos", "~3m", true),
      "Reload Antigravity (\u2318R or View \u2192 Reload) to update the model list.",
    );

    assert.equal(quitReopenSentence("windows", "hub_sidecar"), "restart agy --hub");
    assert.equal(quitReopenCapitalized("windows", "hub_sidecar"), "Restart agy --hub");
    assert.equal(
      formatCatalogRefreshCopy("windows", "~3m", true, "hub_sidecar"),
      "Reload this tab (\u2318R / Ctrl+R) to update the model list.",
    );
    assert.equal(
      formatCatalogRefreshCopy("linux", "~3m", false, "hub_sidecar"),
      "Restart agy --hub, or wait ~3m for the model list to update.",
    );

    assert.equal(
      quitReopenSentence("macos", "standalone_browser"),
      "start a new agy session (or reopen Antigravity)",
    );
    assert.equal(
      quitReopenCapitalized("linux", "standalone_browser"),
      "Start a new agy session (or reopen Antigravity)",
    );
    assert.equal(
      formatCatalogRefreshCopy("macos", "~3m", true, "standalone_browser"),
      "Start a new agy session, or wait ~3m for the model list to update.",
    );
  });
});

describe("HostSurface banners", () => {
  const noopActions = {
    onRecheck: () => {},
    onEnableProxy: () => {},
    onDismissCatalogReminder: () => {},
    onToast: () => {},
    onReloadPanel: () => {},
    onReopenWithCompanion: () => {},
    onCancelReopen: () => {},
  };

  it("adapts Priority 3, Priority 4 (Windows & Unix), Priority 5, and signatures without host/OS badges", () => {
    const base = loadActiveSnapshot();

    // Windows + hub_sidecar + !hybrid_active: NEVER shows Windows Reopen with Companion CTA
    const winHubIdle: SettingsSnapshot = {
      ...base,
      platform: "windows",
      host_surface: "hub_sidecar",
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "unsupported", enabled: false, hybrid_active: false }
        : null,
    };
    const p4WinHub = buildBannerNode(makeState({ snapshot: winHubIdle }), noopActions) as unknown as FakeElement;
    assert.ok(p4WinHub);
    assert.equal(p4WinHub.textContent.includes("Reopen with Companion"), false);
    assert.equal(p4WinHub.querySelector("b")?.textContent, "Restart agy --hub");
    assert.equal(
      p4WinHub.querySelector(".sub")?.textContent,
      "The local proxy is enabled. Restart agy --hub to load your enabled models.",
    );

    // Windows + standalone_browser + !hybrid_active: NEVER shows Windows Reopen with Companion CTA
    const winBrowserIdle: SettingsSnapshot = {
      ...winHubIdle,
      host_surface: "standalone_browser",
    };
    const p4WinBrowser = buildBannerNode(makeState({ snapshot: winBrowserIdle }), noopActions) as unknown as FakeElement;
    assert.equal(p4WinBrowser?.textContent.includes("Reopen with Companion") ?? false, false);

    // Unix + proxy_disabled copy per surface
    const unixHubDisabled: SettingsSnapshot = {
      ...base,
      platform: "linux",
      host_surface: "hub_sidecar",
      launcher_integration: base.launcher_integration
        ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
        : null,
    };
    const p3Hub = buildBannerNode(makeState({ snapshot: unixHubDisabled }), noopActions) as unknown as FakeElement;
    assert.ok(
      p3Hub.textContent.includes(
        "Your enabled models won't appear in agy --hub. Re-enable the proxy, then restart agy --hub.",
      ),
    );

    const p3Browser = buildBannerNode(
      makeState({ snapshot: { ...unixHubDisabled, host_surface: "standalone_browser" } }),
      noopActions,
    ) as unknown as FakeElement;
    assert.ok(
      p3Browser.textContent.includes(
        "Your enabled models won't load automatically. Re-enable the proxy, then start a new agy session.",
      ),
    );

    // Priority 5 on Windows hub_sidecar with lsCacheWarmed=true shows fast reload copy
    const p5WinHub = buildBannerNode(
      makeState({
        snapshot: { ...base, platform: "windows", host_surface: "hub_sidecar" },
        catalogRefreshReminder: {
          baselineCatalogRefreshAtMs: base.last_catalog_refresh_at_ms,
          changedAtMs: 1_747_300_100_000,
          lsCacheWarmed: true,
        },
      }),
      noopActions,
      1_747_300_100_000,
    ) as unknown as FakeElement;
    assert.ok(
      p5WinHub.textContent.includes("Reload this tab (\u2318R / Ctrl+R) to update the model list."),
    );

    // Zero host/OS badges rendered in any banner
    for (const node of [p4WinHub, p3Hub, p3Browser, p5WinHub]) {
      const tags = node.querySelectorAll(".tag").map((t) => t.textContent);
      assert.deepEqual(tags, []);
    }

    // Signatures diverge across surfaces
    const sigDesktopWin = computeBannerSignature(
      makeState({ snapshot: { ...winHubIdle, host_surface: "desktop_sidecar" } }),
      1000,
    );
    const sigHubWin = computeBannerSignature(makeState({ snapshot: winHubIdle }), 1000);
    const sigBrowserWin = computeBannerSignature(makeState({ snapshot: winBrowserIdle }), 1000);
    assert.notEqual(sigDesktopWin, sigHubWin);
    assert.notEqual(sigHubWin, sigBrowserWin);
  });
});

describe("HostSurface monitor, advanced settings & provider card copy", () => {
  it("adapts monitor waiting/empty copy for hub_sidecar and standalone_browser", () => {
    const base = loadActiveSnapshot();

    const hubDisconnected = makeState({
      snapshot: {
        ...base,
        platform: "windows",
        host_surface: "hub_sidecar",
        ls_telemetry_active: false,
        stats: null,
        session_usage: null,
        launcher_integration: base.launcher_integration
          ? { ...base.launcher_integration, hybrid_active: false }
          : null,
      },
    });
    const hubHost = env.document.createElement("div");
    hubHost.append(buildMonitorView(hubDisconnected, undefined, false) as unknown as FakeElement);
    assert.ok(hubHost.textContent.includes("Waiting for agy --hub to connect"));
    assert.ok(hubHost.textContent.includes("Restart agy --hub so requests route through the local proxy."));

    const hubEmpty = makeState({
      snapshot: {
        ...base,
        host_surface: "hub_sidecar",
        ls_telemetry_active: false,
        stats: null,
        session_usage: {
          totals: { requests: 0, input: 0, cached: 0, output: 0, reasoning: 0, cache_hit_ratio: 0 },
          by_model: [],
          generated_at_utc: "2026-05-15T10:00:00Z",
        },
      },
    });
    const hubEmptyHost = env.document.createElement("div");
    hubEmptyHost.append(buildMonitorView(hubEmpty, undefined, false) as unknown as FakeElement);
    assert.ok(hubEmptyHost.textContent.includes("Send a message to see live context usage"));

    const browserDisconnected = makeState({
      snapshot: {
        ...base,
        host_surface: "standalone_browser",
        ls_telemetry_active: false,
        stats: null,
        session_usage: null,
        launcher_integration: base.launcher_integration
          ? { ...base.launcher_integration, hybrid_active: false }
          : null,
      },
    });
    const browserHost = env.document.createElement("div");
    browserHost.append(
      buildMonitorView(browserDisconnected, undefined, false) as unknown as FakeElement,
    );
    assert.ok(browserHost.textContent.includes("Waiting for a request"));
    assert.ok(
      browserHost.textContent.includes(
        "Start a new agy session (or reopen Antigravity) so requests route through the local proxy.",
      ),
    );

    const browserEmpty = makeState({
      snapshot: {
        ...base,
        host_surface: "standalone_browser",
        ls_telemetry_active: false,
        stats: null,
        session_usage: {
          totals: { requests: 0, input: 0, cached: 0, output: 0, reasoning: 0, cache_hit_ratio: 0 },
          by_model: [],
          generated_at_utc: "2026-05-15T10:00:00Z",
        },
      },
    });
    const browserEmptyHost = env.document.createElement("div");
    browserEmptyHost.append(buildMonitorView(browserEmpty, undefined, false) as unknown as FakeElement);
    assert.ok(
      browserEmptyHost.textContent.includes(
        "Send a message in agy or Antigravity to see live context usage",
      ),
    );

    assert.notEqual(
      computeMonitorSignature(hubDisconnected, false),
      computeMonitorSignature(browserDisconnected, false),
    );
  });

  it("adapts advanced_settings proxyWrap copy and provider_card zero-models note", () => {
    const base = loadActiveSnapshot();
    const adv = createAdvancedSettingsSection({
      onSelectAccountPlan: () => {},
      onToggleAutoCheckUpdates: () => {},
      onToggleAdvOpen: () => {},
      onRecheckIntegration: () => {},
      onOpenDisableProxyConfirm: () => {},
      onCancelDisableProxy: () => {},
      onDisableProxy: () => {},
      onEnableProxy: () => {},
    });
    const root = adv.root as unknown as FakeElement;

    const hubEnabledNotHybrid = makeState({
      snapshot: {
        ...base,
        platform: "linux",
        host_surface: "hub_sidecar",
        launcher_integration: base.launcher_integration
          ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
          : null,
      },
    });
    adv.update(hubEnabledNotHybrid, false);
    assert.ok(root.textContent.includes("Restart agy --hub"));
    assert.ok(
      root.textContent.includes(
        "Not recommended to disable \u2014 agy --hub needs the local proxy to load your enabled models.",
      ),
    );

    const hubDisabledNotHybrid = makeState({
      snapshot: {
        ...base,
        platform: "linux",
        host_surface: "hub_sidecar",
        launcher_integration: base.launcher_integration
          ? { ...base.launcher_integration, state: "disabled", enabled: false, hybrid_active: false }
          : null,
      },
    });
    adv.update(hubDisabledNotHybrid, false);
    assert.ok(
      root.textContent.includes(
        "Local proxy is disabled. Re-enable it, then restart agy --hub to use your models.",
      ),
    );

    const browserEnabled = makeState({
      snapshot: {
        ...base,
        platform: "macos",
        host_surface: "standalone_browser",
        launcher_integration: base.launcher_integration
          ? { ...base.launcher_integration, state: "enabled", enabled: true, hybrid_active: true }
          : null,
      },
    });
    adv.update(browserEnabled, false);
    assert.ok(
      root.textContent.includes(
        "Not recommended to disable \u2014 agy and Antigravity need the local proxy to load your enabled models.",
      ),
    );

    const tipContainer = env.document.createElement("div") as unknown as HTMLElement;
    const tooltip = createTooltipController(tipContainer);
    const strip = createModelChipStrip({
      ariaLabel: "Test models",
      tooltip,
      feedbackPlacement: "count",
      onToggleModel: () => {},
      onRestoreDefaultModels: () => {},
    });
    const stripRoot = strip.root as unknown as FakeElement;
    assert.ok(
      stripRoot.textContent.includes(
        "No models enabled \u2014 none will appear in the model selector.",
      ),
    );
    strip.destroy();
    tooltip.destroy();
  });
});

describe("HostSurface transport CSS theme vars & ?theme= hint", () => {
  it("falls back to --bg-primary, --surface-primary, and --color-bg in inferThemeFromCssVars", () => {
    assert.equal(inferThemeFromCssVars({ "--bg-primary": "#111111" }), "dark");
    assert.equal(inferThemeFromCssVars({ "--surface-primary": "#f5f5f5" }), "light");
    assert.equal(inferThemeFromCssVars({ "--color-bg": "#18181b" }), "dark");
    assert.equal(
      inferThemeFromCssVars({
        "--background": "#ffffff",
        "--bg-primary": "#000000",
      }),
      "light",
    );
  });

  it("parses valid ?theme=dark|light into SidecarContext.initialTheme and ignores invalid values", () => {
    assert.deepEqual(detectSidecarContext("?token=tok&theme=dark", "http:"), {
      token: "tok",
      conversationId: null,
      initialTheme: "dark",
    });
    assert.deepEqual(detectSidecarContext("?theme=light", "http:"), {
      token: "",
      conversationId: null,
      initialTheme: "light",
    });
    assert.deepEqual(detectSidecarContext("?token=tok&theme=sepia", "http:"), {
      token: "tok",
      conversationId: null,
    });
  });
});

describe("HostSurface mountApp & footer wiring", () => {
  it("mountApp applies ?theme=light and ?theme=dark over matchMedia defaults", async (t) => {
    const base = loadFixture<Record<string, unknown>>("settings_snapshot_active.json");
    for (const [theme, oppositeMatchesLight] of [
      ["light", false],
      ["dark", true],
    ] as const) {
      const hostEvents = env.document.createElement("div");
      Object.assign(env.window, {
        location: new URL(`http://127.0.0.1:4321/?token=tok&theme=${theme}`),
        addEventListener: hostEvents.addEventListener.bind(hostEvents),
        matchMedia: () => ({
          matches: oppositeMatchesLight,
          addEventListener: () => {},
          removeEventListener: () => {},
        }),
      });
      const root = env.document.createElement("div");
      root.id = "app";
      env.document.body.append(root);
      t.mock.method(globalThis, "fetch", async (url: string) => {
        if (url === "/_api/get_opencode_go") {
          return Response.json({
            api_key_configured: false,
            api_key_hint: null,
            enabled_models: [],
            supported_models: [],
          });
        }
        return Response.json({ ...base, host_surface: "hub_sidecar" });
      });

      const mounted = mountApp();
      assert.ok(mounted);
      try {
        assert.equal(env.document.documentElement.dataset.theme, theme);
        assert.equal(root.getAttribute("data-theme"), theme);
        await setImmediate();
      } finally {
        mounted.destroy();
        root.remove();
      }
    }
  });

  it("handleSetLauncherIntegration uses hub_sidecar copy in feedback", async (t) => {
    const base = loadFixture<Record<string, unknown>>("settings_snapshot_active.json");
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("http://127.0.0.1:4321/?token=tok"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const root = env.document.createElement("div");
    root.id = "app";
    env.document.body.append(root);

    t.mock.method(globalThis, "fetch", async (url: string, init?: RequestInit) => {
      if (url === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      if (url === "/_api/set_launcher_integration") {
        const body = JSON.parse(String(init?.body ?? "{}")) as { enabled?: boolean };
        return Response.json({
          ...base,
          platform: "linux",
          host_surface: "hub_sidecar",
          launcher_integration: {
            ...(base.launcher_integration as Record<string, unknown>),
            state: body.enabled ? "enabled" : "disabled",
            enabled: Boolean(body.enabled),
            hybrid_active: false,
          },
        });
      }
      return Response.json({
        ...base,
        platform: "linux",
        host_surface: "hub_sidecar",
      });
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      await setImmediate();
      root.querySelector("#tab-settings")!.click();
      const adv = root.querySelector("details.adv-details")!;
      adv.querySelectorAll("button").find((b) => b.textContent === "Disable proxy")!.click();
      adv.querySelectorAll("button").find((b) => b.textContent === "Confirm disable")!.click();
      await setImmediate();
      assert.ok(
        adv.textContent.includes("Proxy disabled \u00b7 Re-enable and restart agy --hub to restore models"),
      );

      adv.querySelectorAll("button").find((b) => b.textContent === "Re-enable proxy")!.click();
      await setImmediate();
      assert.ok(adv.textContent.includes("Proxy re-enabled \u2014 restart agy --hub"));
    } finally {
      mounted.destroy();
    }
  });

  it("footer versionSkew issue row uses hub_sidecar quitReopenSentence copy", () => {
    const container = env.document.createElement("div") as unknown as HTMLElement;
    const footer = createFooterController(container, {
      onOpenExternalUrl: () => {},
    });
    const base = loadActiveSnapshot();
    footer.update(
      makeState({
        snapshot: {
          ...base,
          platform: "macos",
          host_surface: "hub_sidecar",
          binary_version: "1.2.0",
          version_skew: true,
          proxy: { ...base.proxy, version: "1.1.0" },
        },
      }),
    );
    const footerRoot = container as unknown as FakeElement;
    assert.ok(
      footerRoot.textContent.includes("Running v1.1.0 \u2014 restart agy --hub to use v1.2.0."),
    );
    footer.destroy();
  });
});
