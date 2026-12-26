import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  ANTIGRAVITY_LOADING_POLL_MS,
  CATALOG_POLL_INTERVAL_MS,
  CODEX_PENDING_POLL_MS,
  FEEDBACK_AUTO_DISMISS_MS,
  HEALTHY_POLL_MS,
  SIDECAR_DISCONNECT_THRESHOLD,
  TIMER_DRIFT_WAKE_THRESHOLD_MS,
  UNHEALTHY_BACKOFF_MS,
  USAGE_CACHE_TTL_MS,
  USAGE_REFRESH_DIM_DELAY_MS,
  chooseInitialTab,
  createAutoDismissTimer,
  createCatalogRefreshReminder,
  detectTimerDriftWake,
  formatCatalogRefreshWaitHint,
  getValidCachedUsage,
  hasConfiguredByomProvider,
  invalidateUsageCacheEntries,
  markUsageCacheStale,
  needsSettingsAttention,
  nextPollDelayMs,
  nextSidecarFailureState,
  nextTabForKey,
  reconcileCatalogRefreshReminder,
  shouldApplyRefresh,
  shouldInvalidateUsageOnSnapshot,
  toggleEnabledModel,
  usageTotalsEqual,
  localDateKey,
} from "../src/state.ts";
import {
  createThemeController,
  formatCatalogRefreshCopy,
  type ThemeMediaQueryListLike,
} from "../src/dom.ts";
import { installFakeDom } from "./fake_dom.ts";
import { CURATED_MODEL_CATALOG, CURATED_OLLAMA_MODEL_CATALOG, DEFAULT_ENABLED_MODELS } from "../src/catalogs.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import {
  type SettingsSnapshot,
  type UsageBucket,
  type UsageCache,
  type UsageRange,
  type UsageSummary,
} from "../src/types.ts";

function loadSnapshot(name: string): SettingsSnapshot {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  const parsed = parseSettingsSnapshot(JSON.parse(fs.readFileSync(url, "utf8")));
  assert.ok(parsed !== null);
  return parsed;
}

function parseHexRgb(hex: string): [number, number, number] {
  const clean = hex.trim().replace(/^#/, "");
  assert.equal(clean.length, 6, `Expected 6-digit hex color, got ${hex}`);
  return [
    Number.parseInt(clean.slice(0, 2), 16),
    Number.parseInt(clean.slice(2, 4), 16),
    Number.parseInt(clean.slice(4, 6), 16),
  ];
}

function relativeLuminance(hex: string): number {
  const [r, g, b] = parseHexRgb(hex).map((c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(hexA: string, hexB: string): number {
  const l1 = relativeLuminance(hexA);
  const l2 = relativeLuminance(hexB);
  const [hi, lo] = l1 >= l2 ? [l1, l2] : [l2, l1];
  return (hi + 0.05) / (lo + 0.05);
}

function extractLightDarkTokens(block: string): {
  light: Map<string, string>;
  dark: Map<string, string>;
} {
  const light = new Map<string, string>();
  const dark = new Map<string, string>();
  const re =
    /(--[a-z0-9-]+)\s*:\s*[^;]*?light-dark\(\s*(#[0-9a-fA-F]{6})\s*,\s*(#[0-9a-fA-F]{6})\s*\)/g;
  for (const m of block.matchAll(re)) {
    light.set(m[1], m[2].toLowerCase());
    dark.set(m[1], m[3].toLowerCase());
  }
  return { light, dark };
}

function listFilesRecursive(dir: string): string[] {
  const files: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...listFilesRecursive(full));
    } else if (entry.isFile()) {
      files.push(full);
    }
  }
  return files;
}

describe("ui/src/state.ts pure state helpers", () => {
  it("createAutoDismissTimer schedules dismissal, cancels stale timers on reschedule, and respects cancel()", () => {
    assert.ok(FEEDBACK_AUTO_DISMISS_MS > 0 && FEEDBACK_AUTO_DISMISS_MS <= 10_000);
    let nextId = 1;
    const pending = new Map<number, { cb: () => void; ms: number }>();
    const cleared: number[] = [];
    const timer = createAutoDismissTimer(
      (cb, ms) => {
        const id = nextId++;
        pending.set(id, { cb, ms });
        return id;
      },
      (id) => {
        cleared.push(id);
        pending.delete(id);
      },
    );

    const events: string[] = [];
    timer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => events.push("first"));
    assert.equal(pending.size, 1);
    assert.equal(pending.get(1)?.ms, FEEDBACK_AUTO_DISMISS_MS);

    // Rescheduling cancels the first timer
    timer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => events.push("second"));
    assert.deepEqual(cleared, [1]);
    assert.equal(pending.size, 1);
    pending.get(2)!.cb();
    assert.deepEqual(events, ["second"]);

    // Explicit cancel prevents firing
    timer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => events.push("third"));
    const thirdCb = pending.get(3)!.cb;
    timer.cancel();
    assert.deepEqual(cleared, [1, 3]);
    thirdCb(); // even if invoked late, epoch guard ignores it
    assert.deepEqual(events, ["second"]);
  });

  it("chooseInitialTab lands on monitor when hybrid_active or api_key_configured, else settings", () => {
    const day0 = loadSnapshot("settings_snapshot_day0_offline.json");
    assert.equal(chooseInitialTab(day0), "settings");

    // Day-0 hybrid_active without API key -> monitor
    const hybridNoKey: SettingsSnapshot = {
      ...day0,
      launcher_integration: day0.launcher_integration
        ? { ...day0.launcher_integration, state: "active", enabled: true, hybrid_active: true }
        : null,
    };
    assert.equal(chooseInitialTab(hybridNoKey), "monitor");

    // Configured key without hybrid_active -> monitor
    const keyNotHybrid: SettingsSnapshot = {
      ...day0,
      config: {
        ...day0.config,
        providers: {
          ...day0.config.providers,
          gemini: { ...day0.config.providers.gemini, api_key_configured: true },
        },
      },
    };
    assert.equal(chooseInitialTab(keyNotHybrid), "monitor");

    // Codex-only authenticated without Gemini key or hybrid_active -> monitor
    const codexOnly: SettingsSnapshot = {
      ...day0,
      config: {
        ...day0.config,
        providers: {
          ...day0.config.providers,
          codex: { ...day0.config.providers.codex, authenticated: true },
        },
      },
    };
    assert.equal(chooseInitialTab(codexOnly), "monitor");

    // Ollama-only configured without Gemini key, Codex, or hybrid_active -> monitor
    const ollamaOnly: SettingsSnapshot = {
      ...day0,
      config: {
        ...day0.config,
        providers: {
          ...day0.config.providers,
          ollama: { ...day0.config.providers.ollama, api_key_configured: true },
        },
      },
    };
    assert.equal(chooseInitialTab(ollamaOnly), "monitor");

    // OpenRouter-only configured without Gemini/Codex/Ollama or hybrid_active -> monitor
    const openrouterOnly: SettingsSnapshot = {
      ...day0,
      config: {
        ...day0.config,
        providers: {
          ...day0.config.providers,
          openrouter: { ...day0.config.providers.openrouter, api_key_configured: true },
        },
      },
    };
    assert.equal(chooseInitialTab(openrouterOnly), "monitor");

    // OpenCode Go-only configured without other providers or hybrid_active -> monitor
    assert.equal(hasConfiguredByomProvider(day0), false);
    assert.equal(hasConfiguredByomProvider(day0, true), true);
    assert.equal(chooseInitialTab(day0, true), "monitor");

    // Both active -> monitor
    const active = loadSnapshot("settings_snapshot_active.json");
    assert.equal(chooseInitialTab(active), "monitor");

    // launcher_integration null without key -> settings
    const noIntegration: SettingsSnapshot = { ...day0, launcher_integration: null };
    assert.equal(chooseInitialTab(noIntegration), "settings");

    // ls_telemetry_active without hybrid_active or BYOM key -> monitor
    const lsOnly: SettingsSnapshot = {
      ...day0,
      ls_telemetry_active: true,
      launcher_integration: null,
    };
    assert.equal(chooseInitialTab(lsOnly), "monitor");
  });

  it("shouldApplyRefresh guards against stale snapshotEpoch and in-flight writes", () => {
    assert.equal(shouldApplyRefresh(1, 1, false), true);
    assert.equal(shouldApplyRefresh(1, 2, false), false);
    assert.equal(shouldApplyRefresh(2, 2, true), false);
    assert.equal(shouldApplyRefresh(1, 2, true), false);
  });

  it("nextPollDelayMs uses CODEX_PENDING_POLL_MS (2s), ANTIGRAVITY_LOADING_POLL_MS (1s), HEALTHY_POLL_MS (10s), and clamps backoff when unhealthy", () => {
    assert.equal(HEALTHY_POLL_MS, 10_000);
    assert.equal(CODEX_PENDING_POLL_MS, 2_000);
    assert.equal(ANTIGRAVITY_LOADING_POLL_MS, 1_000);
    assert.deepEqual(UNHEALTHY_BACKOFF_MS, [3_000, 5_000, 10_000]);

    assert.equal(nextPollDelayMs(true, 0), 10_000);
    assert.equal(nextPollDelayMs(true, 0, false, true), 1_000);
    assert.equal(nextPollDelayMs(true, 0, true, true), 2_000);
    assert.equal(nextPollDelayMs(true, 0, true), 2_000);
    assert.equal(nextPollDelayMs(false, 2, true), 2_000);
    assert.equal(nextPollDelayMs(false, 1, false, true), 3_000);
    assert.equal(nextPollDelayMs(false, 0), 3_000);
    assert.equal(nextPollDelayMs(false, 1), 3_000);
    assert.equal(nextPollDelayMs(false, 2), 5_000);
    assert.equal(nextPollDelayMs(false, 3), 10_000);
    assert.equal(nextPollDelayMs(false, 99), 10_000);
    // Unhealthy RPC streak before snapshot flips unreachable
    assert.equal(nextPollDelayMs(true, 1), 3_000);
    assert.equal(nextPollDelayMs(true, 1, false, true), 3_000);
  });

  it("toggleEnabledModel preserves catalog ordering, supports [] pause, preserves extras, and does not mutate input", () => {
    const input = ["gemini-helium", "gemini-4-carbon"];
    const snapshotBefore = [...input];

    // Adding a model sorts curated items in catalog order
    const added = toggleEnabledModel(input, "gemini-4-neon");
    assert.deepEqual(added, ["gemini-4-carbon", "gemini-4-neon", "gemini-helium"]);
    assert.deepEqual(input, snapshotBefore);

    // Toggling off the last remaining model produces [] (0-model pause)
    const paused = toggleEnabledModel(["gemini-4-carbon"], "gemini-4-carbon");
    assert.deepEqual(paused, []);

    // Toggling on from [] restores that model
    const restored = toggleEnabledModel([], "gemini-3.8-flash");
    assert.deepEqual(restored, ["gemini-3.8-flash"]);

    // Extra/custom persisted IDs stay after curated catalog entries
    const withExtra = toggleEnabledModel(["custom-model", "gemini-helium"], "gemini-4-carbon");
    assert.deepEqual(withExtra, ["gemini-4-carbon", "gemini-helium", "custom-model"]);
    assert.deepEqual(toggleEnabledModel(withExtra, "custom-model"), [
      "gemini-4-carbon",
      "gemini-helium",
    ]);

    // Both Helium and Hydrogen stay curated in catalog order
    assert.deepEqual(
      toggleEnabledModel(["gemini-4-hydrogen", "gemini-4-carbon"], "gemini-4-neon"),
      ["gemini-4-carbon", "gemini-4-neon", "gemini-4-hydrogen"],
    );
    assert.deepEqual(
      toggleEnabledModel(["gemini-4-hydrogen", "gemini-4-carbon"], "gemini-helium"),
      ["gemini-4-carbon", "gemini-helium", "gemini-4-hydrogen"],
    );

    // Catalog invariant check
    assert.deepEqual(DEFAULT_ENABLED_MODELS, ["gemini-4-neon", "gemini-helium"]);
    assert.deepEqual(
      CURATED_MODEL_CATALOG.filter((m) => m.defaultOn).map((m) => m.id),
      ["gemini-4-neon", "gemini-helium"],
    );
    assert.deepEqual(
      CURATED_MODEL_CATALOG.map((m) => m.id),
      [
        "gemini-4-carbon",
        "gemini-4-neon",
        "gemini-helium",
        "gemini-4-hydrogen",
        "gemini-4-argon",
        "gemini-3.8-flash",
      ],
    );

    // Ollama catalog ordering & :tag ID preservation
    const ollamaAdded = toggleEnabledModel(
      ["gemma4:31b", "kimi-k3.1-pro"],
      "glm-5.3",
      CURATED_OLLAMA_MODEL_CATALOG,
    );
    assert.deepEqual(ollamaAdded, ["gemma4:31b", "glm-5.3", "kimi-k3.1-pro"]);
    assert.deepEqual(
      toggleEnabledModel(["kimi-k3.1-pro"], "kimi-k3.1-pro", CURATED_OLLAMA_MODEL_CATALOG),
      [],
    );
  });

  it("needsSettingsAttention flags attention across Unix, Windows, and unsupported states", () => {
    assert.equal(needsSettingsAttention(null), false);

    const active = loadSnapshot("settings_snapshot_active.json");
    assert.equal(needsSettingsAttention(active), false);

    // Windows with enabled: false + hybrid_active: true + configured key -> no attention
    const winHealthy: SettingsSnapshot = {
      ...active,
      platform: "windows",
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, enabled: false, hybrid_active: true }
        : null,
    };
    assert.equal(needsSettingsAttention(winHealthy), false);

    // Linux state: "unsupported" with hybrid_active: true + configured key -> no attention
    const linuxUnsupported: SettingsSnapshot = {
      ...active,
      platform: "linux",
      launcher_integration: active.launcher_integration
        ? {
            ...active.launcher_integration,
            state: "unsupported",
            enabled: false,
            hybrid_active: true,
          }
        : null,
    };
    assert.equal(needsSettingsAttention(linuxUnsupported), false);

    // Missing Gemini key AND Codex signed out (even when hybrid_active: true) -> needs attention
    const noKey: SettingsSnapshot = {
      ...active,
      config: {
        ...active.config,
        providers: {
          ...active.config.providers,
          gemini: { ...active.config.providers.gemini, api_key_configured: false },
        },
      },
    };
    assert.equal(needsSettingsAttention(noKey), true);

    // Codex-only user (no Gemini key, codex.authenticated: true, hybrid_active: true) -> zero attention dot!
    const codexOnlyHealthy: SettingsSnapshot = {
      ...noKey,
      config: {
        ...noKey.config,
        providers: {
          ...noKey.config.providers,
          codex: { ...noKey.config.providers.codex, authenticated: true },
        },
      },
    };
    assert.equal(needsSettingsAttention(codexOnlyHealthy), false);

    // Ollama-only user (no Gemini/Codex, ollama.api_key_configured: true, hybrid_active: true) -> zero attention dot!
    const ollamaOnlyHealthy: SettingsSnapshot = {
      ...noKey,
      config: {
        ...noKey.config,
        providers: {
          ...noKey.config.providers,
          ollama: { ...noKey.config.providers.ollama, api_key_configured: true },
        },
      },
    };
    assert.equal(needsSettingsAttention(ollamaOnlyHealthy), false);

    // OpenRouter-only user (no Gemini/Codex/Ollama, openrouter.api_key_configured: true, hybrid_active: true) -> zero attention dot!
    const openrouterOnlyHealthy: SettingsSnapshot = {
      ...noKey,
      config: {
        ...noKey.config,
        providers: {
          ...noKey.config.providers,
          openrouter: { ...noKey.config.providers.openrouter, api_key_configured: true },
        },
      },
    };
    assert.equal(needsSettingsAttention(openrouterOnlyHealthy), false);

    // OpenCode Go-only user (no other BYOM provider, hybrid_active: true, openCodeGoConfigured: true) -> zero attention dot!
    assert.equal(needsSettingsAttention(noKey, true), false);

    // Unix disabled -> needs attention
    const unixDisabled: SettingsSnapshot = {
      ...active,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "disabled", enabled: false, hybrid_active: true }
        : null,
    };
    assert.equal(needsSettingsAttention(unixDisabled), true);

    // manual_required -> needs attention
    const manual: SettingsSnapshot = {
      ...active,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, state: "manual_required", hybrid_active: true }
        : null,
    };
    assert.equal(needsSettingsAttention(manual), true);

    // !hybrid_active -> needs attention
    const notHybrid: SettingsSnapshot = {
      ...active,
      launcher_integration: active.launcher_integration
        ? { ...active.launcher_integration, hybrid_active: false }
        : null,
    };
    assert.equal(needsSettingsAttention(notHybrid), true);

    // launcher_integration null -> needs attention
    assert.equal(needsSettingsAttention({ ...active, launcher_integration: null }), true);

    // ls_telemetry_active WITHOUT any BYOM provider configured:
    // does NOT nag for !hybrid_active, unixDisabled, or null integration, but DOES flag manual_required
    const lsNoByomNotHybrid: SettingsSnapshot = {
      ...noKey,
      ls_telemetry_active: true,
      launcher_integration: noKey.launcher_integration
        ? { ...noKey.launcher_integration, state: "enabled", enabled: true, hybrid_active: false }
        : null,
    };
    assert.equal(needsSettingsAttention(lsNoByomNotHybrid), false);
    assert.equal(needsSettingsAttention(lsNoByomNotHybrid, true), true);
    assert.equal(
      needsSettingsAttention({
        ...lsNoByomNotHybrid,
        launcher_integration: lsNoByomNotHybrid.launcher_integration
          ? { ...lsNoByomNotHybrid.launcher_integration, state: "disabled", enabled: false }
          : null,
      }),
      false,
    );
    assert.equal(
      needsSettingsAttention({ ...lsNoByomNotHybrid, launcher_integration: null }),
      false,
    );
    assert.equal(
      needsSettingsAttention({
        ...lsNoByomNotHybrid,
        launcher_integration: lsNoByomNotHybrid.launcher_integration
          ? { ...lsNoByomNotHybrid.launcher_integration, state: "manual_required" }
          : null,
      }),
      true,
    );

    // ls_telemetry_active WITH Gemini key OR Codex auth configured still flags !hybrid_active / unixDisabled
    assert.equal(
      needsSettingsAttention({
        ...notHybrid,
        ls_telemetry_active: true,
      }),
      true,
    );
    assert.equal(
      needsSettingsAttention({
        ...unixDisabled,
        ls_telemetry_active: true,
      }),
      true,
    );
    assert.equal(
      needsSettingsAttention({
        ...lsNoByomNotHybrid,
        config: {
          ...lsNoByomNotHybrid.config,
          providers: {
            ...lsNoByomNotHybrid.config.providers,
            codex: { ...lsNoByomNotHybrid.config.providers.codex, authenticated: true },
          },
        },
      }),
      true,
    );
    assert.equal(
      needsSettingsAttention({
        ...lsNoByomNotHybrid,
        config: {
          ...lsNoByomNotHybrid.config,
          providers: {
            ...lsNoByomNotHybrid.config.providers,
            ollama: { ...lsNoByomNotHybrid.config.providers.ollama, api_key_configured: true },
          },
        },
      }),
      true,
    );
    assert.equal(
      needsSettingsAttention({
        ...active,
        ls_telemetry_active: true,
      }),
      false,
    );
  });

  it("manages catalogRefreshReminder lifecycle, auto-clear reconciliation, wait hints, and platform copy", () => {
    assert.equal(CATALOG_POLL_INTERVAL_MS, 300_000);
    const active = loadSnapshot("settings_snapshot_active.json");
    const offline = loadSnapshot("settings_snapshot_day0_offline.json");

    // Only activates when proxy is reachable AND hybrid_active === true
    assert.equal(createCatalogRefreshReminder(null, offline, 1_747_300_000_000), null);
    assert.equal(
      createCatalogRefreshReminder(
        active,
        {
          ...active,
          proxy: { ...active.proxy, reachable: false },
        },
        1_747_300_000_000,
      ),
      null,
    );
    assert.equal(
      createCatalogRefreshReminder(
        active,
        {
          ...active,
          launcher_integration: active.launcher_integration
            ? { ...active.launcher_integration, hybrid_active: false }
            : null,
        },
        1_747_300_000_000,
      ),
      null,
    );

    const rem = createCatalogRefreshReminder(null, active, 1_747_300_050_000);
    assert.deepEqual(rem, {
      baselineCatalogRefreshAtMs: 1_747_299_990_000,
      changedAtMs: 1_747_300_050_000,
      lsCacheWarmed: false,
    });

    // Falls back to prevSnap timestamp when nextSnap omits it
    const remFromPrev = createCatalogRefreshReminder(
      active,
      { ...active, last_catalog_refresh_at_ms: null },
      1_747_300_050_000,
    );
    assert.deepEqual(remFromPrev, {
      baselineCatalogRefreshAtMs: 1_747_299_990_000,
      changedAtMs: 1_747_300_050_000,
      lsCacheWarmed: false,
    });

    // Reconcile preserves reminder when timestamp is unchanged or older
    assert.equal(reconcileCatalogRefreshReminder(null, active), null);
    assert.deepEqual(reconcileCatalogRefreshReminder(rem, active), rem);
    assert.deepEqual(
      reconcileCatalogRefreshReminder(rem, {
        ...active,
        last_catalog_refresh_at_ms: 1_747_299_980_000,
      }),
      rem,
    );

    // Auto-clears as soon as a newer last_catalog_refresh_at_ms arrives
    assert.equal(
      reconcileCatalogRefreshReminder(rem, {
        ...active,
        last_catalog_refresh_at_ms: 1_747_299_990_001,
      }),
      null,
    );

    // Null baseline auto-clears on any non-null timestamp (clock-skew safe)
    const nullBaselineRem = createCatalogRefreshReminder(
      null,
      { ...active, last_catalog_refresh_at_ms: null },
      1_747_300_050_000,
    );
    assert.deepEqual(nullBaselineRem, {
      baselineCatalogRefreshAtMs: null,
      changedAtMs: 1_747_300_050_000,
      lsCacheWarmed: false,
    });
    assert.deepEqual(
      reconcileCatalogRefreshReminder(nullBaselineRem, {
        ...active,
        last_catalog_refresh_at_ms: null,
      }),
      nullBaselineRem,
    );
    assert.equal(
      reconcileCatalogRefreshReminder(nullBaselineRem, {
        ...active,
        last_catalog_refresh_at_ms: 1_747_300_000_000,
      }),
      null,
    );

    // Clears if proxy becomes unreachable or hybrid_active drops
    assert.equal(
      reconcileCatalogRefreshReminder(rem, {
        ...active,
        proxy: { ...active.proxy, reachable: false },
      }),
      null,
    );
    assert.equal(
      reconcileCatalogRefreshReminder(rem, {
        ...active,
        launcher_integration: active.launcher_integration
          ? { ...active.launcher_integration, hybrid_active: false }
          : null,
      }),
      null,
    );

    // Wait hint formatting across all ranges
    const t0 = 1_750_000_000_000;
    assert.equal(formatCatalogRefreshWaitHint(null, t0), "up to ~5m");
    assert.equal(formatCatalogRefreshWaitHint(0, t0), "up to ~5m");
    assert.equal(formatCatalogRefreshWaitHint(Number.NaN, t0), "up to ~5m");
    assert.equal(formatCatalogRefreshWaitHint(t0 + 1_000, t0), "up to ~5m"); // clock skew
    assert.equal(formatCatalogRefreshWaitHint(t0, t0), "~5m"); // 300s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 10_000), "~5m"); // 290s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 175_000), "~2m"); // 125s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 239_999), "~1m"); // 60.001s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 240_000), "<1m"); // 60s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 299_000), "<1m"); // 1s left
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 300_000), "<1m"); // overdue grace start
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 360_000), "<1m"); // overdue grace end
    assert.equal(formatCatalogRefreshWaitHint(t0, t0 + 360_001), "up to ~5m"); // stale > 6m

    // Platform copy
    assert.equal(
      formatCatalogRefreshCopy("macos", "~2m"),
      "Quit (\u2318Q) & reopen Antigravity, or wait ~2m for the model list to update.",
    );
    assert.equal(
      formatCatalogRefreshCopy("macos", "~2m", false),
      "Quit (\u2318Q) & reopen Antigravity, or wait ~2m for the model list to update.",
    );
    assert.equal(
      formatCatalogRefreshCopy("macos", "~2m", true),
      "Reload Antigravity (\u2318R or View \u2192 Reload) to update the model list.",
    );
    assert.equal(
      formatCatalogRefreshCopy("linux", "<1m"),
      "Quit & reopen Antigravity, or wait <1m for the model list to update.",
    );
    assert.equal(
      formatCatalogRefreshCopy("linux", "<1m", true),
      "Reload Antigravity (Ctrl+R or View \u2192 Reload) to update the model list.",
    );
    assert.equal(
      formatCatalogRefreshCopy("windows", "up to ~5m"),
      "Quit & reopen Antigravity, or wait up to ~5m for the model list to update.",
    );
    assert.equal(
      formatCatalogRefreshCopy("windows", "up to ~5m", true),
      "Quit & reopen Antigravity, or wait up to ~5m for the model list to update.",
    );

    // macOS & Linux LS force-warm reminder: lsCacheWarmed=true on macOS/Linux + ls_catalog_refreshed=true
    const warmedSnap: SettingsSnapshot = { ...active, platform: "macos", ls_catalog_refreshed: true };
    const warmedRem = createCatalogRefreshReminder(active, warmedSnap, 1_747_300_060_000);
    assert.deepEqual(warmedRem, {
      baselineCatalogRefreshAtMs: 1_747_299_990_000,
      changedAtMs: 1_747_300_060_000,
      lsCacheWarmed: true,
    });

    const linuxWarmed = createCatalogRefreshReminder(
      active,
      { ...active, platform: "linux", ls_catalog_refreshed: true },
      1_747_300_060_000,
    );
    assert.equal(linuxWarmed?.lsCacheWarmed, true);

    // Windows never sets lsCacheWarmed even if ls_catalog_refreshed is true
    const winWarmed = createCatalogRefreshReminder(
      active,
      { ...active, platform: "windows", ls_catalog_refreshed: true },
      1_747_300_060_000,
    );
    assert.equal(winWarmed?.lsCacheWarmed, false);

    // Sequential saves transition lsCacheWarmed accurately: true -> false (downgrade) and false -> true (upgrade)
    const downgraded = createCatalogRefreshReminder(
      warmedSnap,
      { ...active, platform: "macos", ls_catalog_refreshed: false },
      1_747_300_070_000,
    );
    assert.equal(downgraded?.lsCacheWarmed, false);
    const upgraded = createCatalogRefreshReminder(
      active,
      warmedSnap,
      1_747_300_080_000,
    );
    assert.equal(upgraded?.lsCacheWarmed, true);

    // reconcileCatalogRefreshReminder does NOT auto-clear lsCacheWarmed=true when last_catalog_refresh_at_ms advances
    assert.deepEqual(
      reconcileCatalogRefreshReminder(warmedRem, {
        ...active,
        last_catalog_refresh_at_ms: 1_747_300_500_000,
      }),
      warmedRem,
    );
    const nullBaselineWarmed = createCatalogRefreshReminder(
      null,
      { ...warmedSnap, last_catalog_refresh_at_ms: null },
      1_747_300_060_000,
    );
    assert.equal(nullBaselineWarmed?.lsCacheWarmed, true);
    assert.deepEqual(
      reconcileCatalogRefreshReminder(nullBaselineWarmed, {
        ...active,
        last_catalog_refresh_at_ms: 1_747_300_500_000,
      }),
      nullBaselineWarmed,
    );

    // Still clears lsCacheWarmed=true when proxy goes offline or hybrid_active drops
    assert.equal(
      reconcileCatalogRefreshReminder(warmedRem, {
        ...active,
        proxy: { ...active.proxy, reachable: false },
      }),
      null,
    );
    assert.equal(
      reconcileCatalogRefreshReminder(warmedRem, {
        ...active,
        launcher_integration: active.launcher_integration
          ? { ...active.launcher_integration, hybrid_active: false }
          : null,
      }),
      null,
    );
  });

  it("detectTimerDriftWake flags post-sleep timer drift > expected + 30s only", () => {
    assert.equal(TIMER_DRIFT_WAKE_THRESHOLD_MS, 30_000);
    const t0 = 1_760_000_000_000;
    assert.equal(detectTimerDriftWake(t0, 10_000, t0 + 10_000), false);
    assert.equal(detectTimerDriftWake(t0, 10_000, t0 + 40_000), false);
    assert.equal(detectTimerDriftWake(t0, 10_000, t0 + 40_001), true);
    assert.equal(detectTimerDriftWake(t0, 10_000, t0 + 3_600_000), true);
    assert.equal(detectTimerDriftWake(Number.NaN, 10_000, t0 + 50_000), false);
  });

  it("nextSidecarFailureState handles 401 session_expired, 3x transport/5xx disconnect, and holdingUpgrading suppression", () => {
    assert.equal(SIDECAR_DISCONNECT_THRESHOLD, 3);

    // 401 immediately flips to session_expired even while holdingUpgrading
    assert.deepEqual(
      nextSidecarFailureState("connected", 0, { status: 401 }, true),
      { status: "session_expired", failStreak: 1 },
    );

    // Transport errors suppressed during holdingUpgrading (Unix execve handoff)
    assert.deepEqual(
      nextSidecarFailureState("connected", 2, { networkError: true }, true),
      { status: "connected", failStreak: 2 },
    );

    // 4xx (non-401) does not trip disconnect
    assert.deepEqual(
      nextSidecarFailureState("connected", 2, { status: 400 }, false),
      { status: "connected", failStreak: 2 },
    );

    // 3 consecutive transport / 5xx failures flip connected -> disconnected
    const f1 = nextSidecarFailureState("connected", 0, { networkError: true }, false);
    assert.deepEqual(f1, { status: "connected", failStreak: 1 });
    const f2 = nextSidecarFailureState(f1.status, f1.failStreak, { status: 503 }, false);
    assert.deepEqual(f2, { status: "connected", failStreak: 2 });
    const f3 = nextSidecarFailureState(f2.status, f2.failStreak, { networkError: true }, false);
    assert.deepEqual(f3, { status: "disconnected", failStreak: 3 });

    // Once session_expired, stays session_expired
    assert.deepEqual(
      nextSidecarFailureState("session_expired", 1, { networkError: true }, false),
      { status: "session_expired", failStreak: 1 },
    );
  });
});

describe("usage SWR cache helpers & cross-range invalidation", () => {
  function makeSummary(
    range: UsageRange,
    totals: Partial<UsageBucket> = {},
  ): UsageSummary {
    return {
      range,
      since_utc: "2026-05-15T00:00:00Z",
      totals: {
        label: "",
        requests: totals.requests ?? 2,
        input_tokens: totals.input_tokens ?? 1000,
        cached_tokens: totals.cached_tokens ?? 500,
        output_tokens: totals.output_tokens ?? 200,
        reasoning_tokens: totals.reasoning_tokens ?? 40,
      },
      buckets: [],
      by_model: [],
      by_provider: [],
      by_project: [],
      by_project_models: [],
    };
  }

  it("exposes 150ms dim delay, 60s TTL, and localDateKey formatting", () => {
    assert.equal(USAGE_REFRESH_DIM_DELAY_MS, 150);
    assert.equal(USAGE_CACHE_TTL_MS, 60_000);
    assert.equal(localDateKey(new Date(2026, 4, 15, 23, 59, 59).getTime()), "2026-05-15");
    assert.equal(localDateKey(new Date(2026, 4, 16, 0, 0, 0).getTime()), "2026-05-16");
  });

  it("validates TTL, local date rollover, range matching, and 1d <= 7d <= 30d monotonicity", () => {
    const t0 = new Date(2026, 4, 15, 12, 0, 0).getTime();
    const cache: UsageCache = {
      "7d": {
        summary: makeSummary("7d", { requests: 5, input_tokens: 2000, output_tokens: 400 }),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
      },
    };

    // Valid within TTL (<= 60_000 ms) on same local date
    assert.equal(getValidCachedUsage(cache, "7d", t0)?.summary.range, "7d");
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 60_000)?.summary.range, "7d");

    // Expired beyond 60_000 ms
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 60_001), null);
    // Negative clock skew
    assert.equal(getValidCachedUsage(cache, "7d", t0 - 1), null);
    // Local date rollover even within 60_000 ms (23:59:50 -> 00:00:10)
    const lateLocal = new Date(2026, 4, 15, 23, 59, 50).getTime();
    const nextLocal = new Date(2026, 4, 16, 0, 0, 10).getTime();
    const rolloverCache: UsageCache = {
      "1d": {
        summary: makeSummary("1d", { requests: 1 }),
        fetchedAtMs: lateLocal,
        localDate: localDateKey(lateLocal),
      },
    };
    assert.equal(getValidCachedUsage(rolloverCache, "1d", nextLocal), null);

    // Mismatched summary.range rejected
    const badRangeCache: UsageCache = {
      "30d": {
        summary: makeSummary("7d"),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
      },
    };
    assert.equal(getValidCachedUsage(badRangeCache, "30d", t0 + 1000), null);

    // Monotonicity: fresher 1d > stale 7d invalidates 7d
    const monoCache: UsageCache = {
      "1d": {
        summary: makeSummary("1d", { requests: 6, input_tokens: 2000, output_tokens: 400 }),
        fetchedAtMs: t0 + 5_000,
        localDate: "2026-05-15",
      },
      "7d": {
        summary: makeSummary("7d", { requests: 5, input_tokens: 2000, output_tokens: 400 }),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
      },
      "30d": {
        summary: makeSummary("30d", { requests: 10, input_tokens: 5000, output_tokens: 900 }),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
      },
    };
    assert.equal(getValidCachedUsage(monoCache, "7d", t0 + 6_000), null);
    assert.equal(getValidCachedUsage(monoCache, "30d", t0 + 6_000)?.summary.range, "30d");

    // Token-only contradiction (e.g. input_tokens or output_tokens larger in fresher narrower entry)
    monoCache["1d"] = {
      summary: makeSummary("1d", { requests: 5, input_tokens: 2500, output_tokens: 400 }),
      fetchedAtMs: t0 + 5_000,
      localDate: "2026-05-15",
    };
    assert.equal(getValidCachedUsage(monoCache, "7d", t0 + 6_000), null);

    // Older narrower entry does NOT invalidate fresher wider entry
    monoCache["7d"] = {
      summary: makeSummary("7d", { requests: 5, input_tokens: 2000, output_tokens: 400 }),
      fetchedAtMs: t0 + 10_000,
      localDate: "2026-05-15",
    };
    assert.equal(getValidCachedUsage(monoCache, "7d", t0 + 11_000)?.summary.range, "7d");

    // Epoch-based same-millisecond tie-breaking:
    // 1d dispatched AFTER 30d (epoch 3 > 2) in the same ms invalidates stale 30d
    const sameMsCache: UsageCache = {
      "1d": {
        summary: makeSummary("1d", { requests: 10, input_tokens: 5000, output_tokens: 900 }),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
        epoch: 3,
      },
      "30d": {
        summary: makeSummary("30d", { requests: 3, input_tokens: 1500, output_tokens: 300 }),
        fetchedAtMs: t0,
        localDate: "2026-05-15",
        epoch: 2,
      },
    };
    assert.equal(getValidCachedUsage(sameMsCache, "30d", t0 + 1_000), null);

    // 1d dispatched BEFORE 30d (epoch 2 < 3) in the same ms does NOT invalidate fresher 30d
    sameMsCache["30d"] = {
      summary: makeSummary("30d", { requests: 3, input_tokens: 1500, output_tokens: 300 }),
      fetchedAtMs: t0,
      localDate: "2026-05-15",
      epoch: 4,
    };
    assert.equal(getValidCachedUsage(sameMsCache, "30d", t0 + 1_000)?.summary.range, "30d");
  });

  it("compares usage totals and detects snapshot invalidation triggers cleanly", () => {
    const baseTotals = makeSummary("7d").totals;
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals }), true);
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals, requests: 3 }), false);
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals, input_tokens: 1001 }), false);
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals, cached_tokens: 501 }), false);
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals, output_tokens: 201 }), false);
    assert.equal(usageTotalsEqual(baseTotals, { ...baseTotals, reasoning_tokens: 41 }), false);

    const snapA = loadSnapshot("settings_snapshot_active.json");
    assert.equal(shouldInvalidateUsageOnSnapshot(null, snapA), false);
    assert.equal(shouldInvalidateUsageOnSnapshot(snapA, structuredClone(snapA)), false);

    const snapStatsDelta = structuredClone(snapA);
    snapStatsDelta.stats!.usage.requests += 1;
    assert.equal(shouldInvalidateUsageOnSnapshot(snapA, snapStatsDelta), true);

    const snapSessionDelta = structuredClone(snapA);
    snapSessionDelta.session_usage = {
      totals: {
        requests: 1,
        input: 100,
        cached: 0,
        output: 20,
        reasoning: 0,
        cache_hit_ratio: 0,
      },
      by_model: [],
      generated_at_utc: "2026-05-15T12:00:00Z",
    };
    assert.equal(shouldInvalidateUsageOnSnapshot(snapA, snapSessionDelta), true);

    const cache: UsageCache = {
      "1d": { summary: makeSummary("1d"), fetchedAtMs: 100, localDate: "2026-05-15" },
      "7d": { summary: makeSummary("7d"), fetchedAtMs: 100, localDate: "2026-05-15" },
      "30d": { summary: makeSummary("30d"), fetchedAtMs: 100, localDate: "2026-05-15" },
    };
    invalidateUsageCacheEntries(cache, "7d");
    assert.equal(cache["1d"], undefined);
    assert.ok(cache["7d"]);
    assert.equal(cache["30d"], undefined);
    invalidateUsageCacheEntries(cache);
    assert.equal(cache["7d"], undefined);
  });

  it("invalidateUsageCacheEntries with beforeEpoch preserves fresher siblings and deletes older or epoch-less entries", () => {
    const cache: UsageCache = {
      "1d": { summary: makeSummary("1d"), fetchedAtMs: 100, localDate: "2026-05-15", epoch: 4 },
      "7d": { summary: makeSummary("7d"), fetchedAtMs: 100, localDate: "2026-05-15", epoch: 2 },
      "30d": { summary: makeSummary("30d"), fetchedAtMs: 100, localDate: "2026-05-15", epoch: 3 },
    };
    invalidateUsageCacheEntries(cache, "30d", 3);
    assert.ok(cache["1d"], "fresher sibling (epoch 4 >= 3) must be preserved");
    assert.equal(cache["7d"], undefined, "older sibling (epoch 2 < 3) must be deleted");
    assert.ok(cache["30d"], "keepRange must be preserved");

    const mixedCache: UsageCache = {
      "1d": { summary: makeSummary("1d"), fetchedAtMs: 100, localDate: "2026-05-15" },
      "7d": { summary: makeSummary("7d"), fetchedAtMs: 100, localDate: "2026-05-15", epoch: 3 },
      "30d": { summary: makeSummary("30d"), fetchedAtMs: 100, localDate: "2026-05-15", epoch: 3 },
    };
    invalidateUsageCacheEntries(mixedCache, "30d", 3);
    assert.equal(mixedCache["1d"], undefined, "epoch-less sibling must be deleted when beforeEpoch is set");
    assert.ok(mixedCache["7d"], "sibling at boundary (epoch 3 >= 3) must be preserved");
    assert.ok(mixedCache["30d"], "keepRange must be preserved");
  });

  it("markUsageCacheStale marks older/epoch-less siblings stale without deleting, and getValidCachedUsage accepts stale entries until TTL, rollover, or monotonicity failure", () => {
    const t0 = new Date(2026, 4, 15, 23, 59, 30).getTime();
    const cache: UsageCache = {
      "1d": { summary: makeSummary("1d", { requests: 1 }), fetchedAtMs: t0, localDate: "2026-05-15", epoch: 4 },
      "7d": { summary: makeSummary("7d", { requests: 5 }), fetchedAtMs: t0, localDate: "2026-05-15", epoch: 2 },
      "30d": { summary: makeSummary("30d", { requests: 10 }), fetchedAtMs: t0, localDate: "2026-05-15", epoch: 3 },
    };

    // With beforeEpoch=3: only older sibling (epoch 2) becomes stale; fresher (epoch 4) & keepRange stay fresh; zero deletions
    markUsageCacheStale(cache, "30d", 3);
    assert.equal(cache["1d"]?.stale, undefined);
    assert.equal(cache["7d"]?.stale, true);
    assert.equal(cache["30d"]?.stale, undefined);

    // Without beforeEpoch: all non-keepRange siblings marked stale, zero deletions
    markUsageCacheStale(cache, "30d");
    assert.equal(cache["1d"]?.stale, true);
    assert.equal(cache["7d"]?.stale, true);
    assert.equal(cache["30d"]?.stale, undefined);

    // Epoch-less sibling also marked stale when beforeEpoch is set
    const epochLessCache: UsageCache = {
      "1d": { summary: makeSummary("1d", { requests: 1 }), fetchedAtMs: t0, localDate: "2026-05-15" },
      "7d": { summary: makeSummary("7d", { requests: 5 }), fetchedAtMs: t0, localDate: "2026-05-15", epoch: 3 },
    };
    markUsageCacheStale(epochLessCache, "7d", 3);
    assert.equal(epochLessCache["1d"]?.stale, true);
    assert.equal(epochLessCache["7d"]?.stale, undefined);

    // getValidCachedUsage returns stale: true entry within TTL & same localDate
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 10_000)?.stale, true);
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 10_000)?.summary.totals.requests, 5);

    // Rejects stale: true on TTL expiry (> 60_000 ms)
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 60_001), null);

    // Rejects stale: true on local-date rollover even within TTL (23:59:30 -> 00:00:05)
    const nextDay = new Date(2026, 4, 16, 0, 0, 5).getTime();
    assert.equal(getValidCachedUsage(cache, "7d", nextDay), null);

    // Rejects stale: true when fresher narrower entry strictly exceeds it (1d > 7d)
    cache["1d"] = {
      summary: makeSummary("1d", { requests: 8 }),
      fetchedAtMs: t0 + 5_000,
      localDate: "2026-05-15",
      epoch: 5,
    };
    assert.equal(getValidCachedUsage(cache, "7d", t0 + 6_000), null);
  });
});

describe("ui/src/style.css theme tokens & WCAG AA contrast", () => {
  const css = fs.readFileSync(new URL("../src/style.css", import.meta.url), "utf8");

  const rootMatch = /:root\s*\{([\s\S]*?)\n\}/.exec(css);
  const lightSwitchMatch =
    /:root\[data-theme="light"\],\s*\.companion-root\[data-theme="light"\]\s*\{([\s\S]*?)\n\}/.exec(
      css,
    );
  const darkSwitchMatch =
    /:root\[data-theme="dark"\],\s*\.companion-root\[data-theme="dark"\]\s*\{([\s\S]*?)\n\}/.exec(
      css,
    );

  it("unifies Light & Dark tokens with light-dark() in :root, switches color-scheme via [data-theme], and meets WCAG AA >= 4.5:1", () => {
    assert.ok(rootMatch, "Expected unified :root block in style.css");
    assert.ok(
      /color-scheme\s*:\s*dark\s+light\s*;/.test(rootMatch[1]),
      "Expected :root to declare color-scheme: dark light;",
    );
    assert.equal(
      /@media\s*\(\s*prefers-color-scheme\s*:\s*light\s*\)/.test(css),
      false,
      "Duplicated @media (prefers-color-scheme: light) block must be removed in favor of light-dark()",
    );

    assert.ok(lightSwitchMatch, 'Expected :root[data-theme="light"] color-scheme switch');
    assert.ok(/color-scheme\s*:\s*light\s*;/.test(lightSwitchMatch[1]));
    assert.equal(
      /--[a-z0-9-]+\s*:/.test(lightSwitchMatch[1]),
      false,
      '[data-theme="light"] must switch color-scheme only with zero duplicated -- tokens',
    );

    assert.ok(darkSwitchMatch, 'Expected :root[data-theme="dark"] color-scheme switch');
    assert.ok(/color-scheme\s*:\s*dark\s*;/.test(darkSwitchMatch[1]));
    assert.equal(
      /--[a-z0-9-]+\s*:/.test(darkSwitchMatch[1]),
      false,
      '[data-theme="dark"] must switch color-scheme only with zero duplicated -- tokens',
    );

    const { light, dark } = extractLightDarkTokens(rootMatch[1]);
    assert.equal(light.size, 17, `Expected 17 light-dark() hex color tokens, found ${light.size}`);
    assert.equal(dark.size, 17, `Expected 17 light-dark() hex color tokens, found ${dark.size}`);
    assert.equal(light.has("--seg-think"), false, "Dead unused --seg-think token must be removed");

    // Exact Light palette pins & WCAG AA contrast
    assert.equal(light.get("--bg"), "#ffffff");
    assert.equal(light.get("--surface"), "#f7f8fa");
    assert.equal(light.get("--brand"), "#1558b0");
    assert.equal(light.get("--brand-fg"), "#ffffff");
    assert.equal(light.get("--seg-new"), "#8430ce");

    // Exact Dark palette pins & WCAG AA contrast
    assert.equal(dark.get("--bg"), "#1b1c1f");
    assert.equal(dark.get("--surface"), "#232428");
    assert.equal(dark.get("--brand"), "#8ab4f8");
    assert.equal(dark.get("--brand-fg"), "#0f1b2e");
    assert.equal(dark.get("--seg-new"), "#c58af9");

    for (const [label, tokens] of [
      ["Light (light-dark())", light],
      ["Dark (light-dark())", dark],
    ] as const) {
      const bg = tokens.get("--bg")!;
      const surface = tokens.get("--surface")!;
      const brand = tokens.get("--brand")!;
      const brandFg = tokens.get("--brand-fg")!;
      const err = tokens.get("--err")!;
      const errFg = tokens.get("--err-fg")!;

      assert.ok(
        contrastRatio(brand, bg) >= 4.5,
        `${label} --brand vs --bg contrast must be >= 4.5:1`,
      );
      assert.ok(
        contrastRatio(brand, brandFg) >= 4.5,
        `${label} --brand vs --brand-fg contrast must be >= 4.5:1`,
      );
      assert.ok(
        contrastRatio(brand, surface) >= 4.5,
        `${label} --brand vs --surface contrast must be >= 4.5:1`,
      );
      assert.ok(
        contrastRatio(err, errFg) >= 4.5,
        `${label} --err vs --err-fg contrast must be >= 4.5:1`,
      );

      for (const key of ["--fg", "--fg-2", "--fg-3", "--ok", "--warn", "--err"] as const) {
        const val = tokens.get(key);
        assert.ok(val, `${label} missing ${key}`);
        assert.ok(
          contrastRatio(val, bg) >= 4.5,
          `${label} ${key} (${val}) vs ${bg} contrast ${contrastRatio(val, bg).toFixed(2)}:1 < 4.5:1`,
        );
      }
    }
  });

  it("uses native :has(:checked), reduced-motion, contrast scrollbar, symmetric side gaps, smooth details, and top-layer popover animations", () => {
    assert.ok(css.includes(".pr-row:has(.pr-inp:checked)"));
    assert.equal(css.includes(".pr-row.sel"), false, "Legacy JS .pr-row.sel class must be removed");

    assert.equal(
      css.includes("scrollbar-gutter:"),
      false,
      "Must not reserve an asymmetric scrollbar-gutter on .pane-scroll",
    );

    const contrastBlock = /@media\s*\(prefers-contrast:\s*more\)\s*\{([\s\S]*?)\n\}/.exec(css);
    assert.ok(contrastBlock, "Expected @media (prefers-contrast: more) block");
    assert.ok(
      /\.bar-tip-caret[^{]*\{[^}]*\bborder-color\s*:\s*var\(--fg\)\s*;/.test(contrastBlock[1]),
      "prefers-contrast: more must give .bar-tip-caret a high-contrast var(--fg) border",
    );
    assert.ok(/@media\s*\(prefers-reduced-motion:\s*reduce\)/.test(css));
    assert.equal(
      /\*\s*\{\s*animation-duration\s*:/.test(css),
      false,
      "Must not use destructive wildcard animation-duration override",
    );
    const reducedBlock = /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{([\s\S]*?)\n\}/.exec(css);
    assert.ok(reducedBlock, "Expected @media (prefers-reduced-motion: reduce) block");
    assert.equal(
      reducedBlock[1].includes(".host-toast"),
      false,
      "prefers-reduced-motion must not touch .host-toast translateX(-50%) centering",
    );
    assert.ok(
      reducedBlock[1].includes("[popover]"),
      "prefers-reduced-motion must disable [popover] transitions and translate",
    );
    assert.ok(
      reducedBlock[1].includes(".model-tooltip.visible"),
      "prefers-reduced-motion must match .model-tooltip.visible specificity",
    );
    assert.ok(
      reducedBlock[1].includes(".ctx-info-btn"),
      "prefers-reduced-motion must disable .ctx-info-btn transitions",
    );
    assert.ok(
      /\.dbar-col[^{]*\{[^}]*\btransition\s*:\s*none\s*;/.test(reducedBlock[1]),
      "prefers-reduced-motion must disable .dbar-col transitions",
    );

    assert.ok(css.includes("interpolate-size: allow-keywords"));
    assert.ok(css.includes("details.adv-details::details-content"));
    assert.ok(css.includes("details.codex-fallback::details-content"));

    // Native top-layer popover + @starting-style + overlay + allow-discrete
    assert.ok(css.includes("@supports selector(:popover-open)"));
    assert.ok(css.includes(":popover-open"));
    assert.ok(css.includes("@starting-style"));
    assert.ok(css.includes("allow-discrete"));
    assert.ok(/\boverlay\b/.test(css));
    assert.ok(
      /\.footer-popover\s*\{[^}]*\bcolor\s*:\s*var\(--fg\)\s*;/.test(css),
      ".footer-popover must declare color: var(--fg) to override UA [popover] CanvasText",
    );
    assert.ok(
      /\[popover\]:not\(:popover-open\)\s*\{[^}]*\bdisplay\s*:\s*none\s*;/.test(css),
      "Closed [popover]:not(:popover-open) must enforce display: none so author display: flex on popovers (e.g. .hdr-popover) never intercepts pointer clicks",
    );

    // 3-tier @container companion header breakpoints, CSS Anchor Positioning, and switch styles
    assert.ok(css.includes("@container companion (max-width: 519px)"));
    assert.ok(css.includes("@container companion (max-width: 439px)"));
    assert.ok(css.includes("@container companion (max-width: 380px)"));
    assert.ok(css.includes(".hdr:has(.hdr-action-pill.is-active:not([hidden]))"));
    assert.ok(css.includes("@supports (anchor-name: --a)"));
    assert.ok(css.includes(".ui-switch[aria-checked=\"true\"]"));
    assert.ok(reducedBlock[1].includes(".hdr-action-pill"));
    assert.ok(reducedBlock[1].includes(".ui-switch"));
    assert.ok(
      css.includes(".tab-panel > section.card"),
      "Expected .tab-panel > section.card opacity transition rule",
    );
    assert.ok(
      css.includes(".tab-panel.is-refreshing > section.card"),
      "Expected .tab-panel.is-refreshing > section.card dim rule",
    );
    assert.ok(
      reducedBlock[1].includes(".tab-panel > section.card"),
      "prefers-reduced-motion must disable .tab-panel > section.card transition",
    );
  });

  it("uses relative rem typography with 1rem === 16px root and zero px font-size declarations", () => {
    const stripped = css.replace(/\/\*[\s\S]*?\*\//g, "");

    assert.deepEqual(
      stripped.match(/\bfont-size\s*:\s*[^;]*\b\d+(?:\.\d+)?px\b/gi) ?? [],
      [],
      "Expected zero px font-size declarations in style.css",
    );
    assert.deepEqual(
      stripped.match(/\bfont\s*:\s*[^;]*\b\d+(?:\.\d+)?px\b/gi) ?? [],
      [],
      "Expected zero px font shorthand declarations in style.css",
    );

    for (const m of stripped.matchAll(/(?:^|\})\s*html(?:\s*,\s*body)?\s*\{([^}]*)\}/g)) {
      assert.equal(
        /\bfont(?:-size)?\s*:/.test(m[1]),
        false,
        "html rule must not declare font or font-size so 1rem stays 16px",
      );
    }

    const bodyMatch = /(?:^|\})\s*body\s*\{([^}]*)\}/.exec(stripped);
    assert.ok(bodyMatch, "Expected standalone body rule in style.css");
    assert.ok(
      /\bfont\s*:\s*0\.8125rem\/1\.45\s+var\(--font-ui\)\s*;/.test(bodyMatch[1]),
      "Expected body to set font: 0.8125rem/1.45 var(--font-ui);",
    );

    const remFontSizes = stripped.match(/\bfont-size\s*:\s*\d+(?:\.\d+)?rem\b/g) ?? [];
    assert.ok(
      remFontSizes.length >= 50,
      `Expected >= 50 rem font-size declarations, found ${remFontSizes.length}`,
    );
  });
});

describe("createThemeController live OS matchMedia & host precedence", () => {
  function createMockMql(initialMatches: boolean): ThemeMediaQueryListLike & {
    emit: (next: boolean) => void;
    listenerCount: () => number;
  } {
    let matches = initialMatches;
    const listeners = new Set<(event: { matches: boolean }) => void>();
    return {
      get matches() {
        return matches;
      },
      addEventListener: (_type, fn) => {
        listeners.add(fn);
      },
      removeEventListener: (_type, fn) => {
        listeners.delete(fn);
      },
      emit: (next: boolean) => {
        matches = next;
        for (const fn of [...listeners]) {
          fn({ matches });
        }
      },
      listenerCount: () => listeners.size,
    };
  }

  it("syncs initial OS theme, follows live matchMedia flips, honors explicit host override, and cleans up on destroy", () => {
    const env = installFakeDom();
    try {
      const root = env.document.createElement("div");
      const mql = createMockMql(false);
      let queried = "";

      const ctrl = createThemeController(
        env.document.documentElement as unknown as HTMLElement,
        root as unknown as HTMLElement,
        (q) => {
          queried = q;
          return mql;
        },
      );

      assert.equal(queried, "(prefers-color-scheme: light)");
      assert.equal(ctrl.currentTheme(), "dark");
      assert.equal(ctrl.isHostExplicit(), false);
      assert.equal(env.document.documentElement.dataset.theme, "dark");
      assert.equal(env.document.documentElement.style.colorScheme, "dark");
      assert.equal(root.getAttribute("data-theme"), "dark");
      assert.equal(mql.listenerCount(), 1);

      // Live OS flip: dark -> light -> dark
      mql.emit(true);
      assert.equal(ctrl.currentTheme(), "light");
      assert.equal(env.document.documentElement.dataset.theme, "light");
      assert.equal(env.document.documentElement.style.colorScheme, "light");
      assert.equal(root.getAttribute("data-theme"), "light");

      mql.emit(false);
      assert.equal(ctrl.currentTheme(), "dark");
      assert.equal(root.getAttribute("data-theme"), "dark");

      // Explicit host theme-change locks precedence over subsequent OS flips
      ctrl.applyHostTheme("dark");
      assert.equal(ctrl.isHostExplicit(), true);
      mql.emit(true);
      assert.equal(ctrl.currentTheme(), "dark");
      assert.equal(env.document.documentElement.dataset.theme, "dark");

      // Subsequent explicit host change still applies
      ctrl.applyHostTheme("light");
      assert.equal(ctrl.currentTheme(), "light");
      assert.equal(env.document.documentElement.style.colorScheme, "light");
      assert.equal(root.getAttribute("data-theme"), "light");

      // destroy() removes listener cleanly
      ctrl.destroy();
      assert.equal(mql.listenerCount(), 0);
      mql.emit(false);
      assert.equal(ctrl.currentTheme(), "light");
    } finally {
      env.teardown();
    }
  });

  it("handles initial OS light preference and missing matchMedia gracefully", () => {
    const env = installFakeDom();
    try {
      const root = env.document.createElement("div");
      const lightMql = createMockMql(true);
      const ctrl1 = createThemeController(
        env.document.documentElement as unknown as HTMLElement,
        root as unknown as HTMLElement,
        () => lightMql,
      );
      assert.equal(ctrl1.currentTheme(), "light");
      assert.equal(env.document.documentElement.dataset.theme, "light");
      ctrl1.destroy();

      const ctrl2 = createThemeController(
        env.document.documentElement as unknown as HTMLElement,
        root as unknown as HTMLElement,
        null,
      );
      assert.equal(ctrl2.currentTheme(), "dark");
      ctrl2.applyHostTheme("light");
      assert.equal(ctrl2.currentTheme(), "light");
      ctrl2.destroy();
    } finally {
      env.teardown();
    }
  });
});

describe("WAI-ARIA tablist keyboard navigation helper", () => {
  const tabs = ["monitor", "usage", "settings"] as const;

  it("wraps ArrowRight/ArrowLeft and jumps Home/End while ignoring other keys", () => {
    assert.equal(nextTabForKey(tabs, "monitor", "ArrowRight"), "usage");
    assert.equal(nextTabForKey(tabs, "settings", "ArrowRight"), "monitor");
    assert.equal(nextTabForKey(tabs, "monitor", "ArrowLeft"), "settings");
    assert.equal(nextTabForKey(tabs, "usage", "ArrowLeft"), "monitor");
    assert.equal(nextTabForKey(tabs, "usage", "Home"), "monitor");
    assert.equal(nextTabForKey(tabs, "monitor", "End"), "settings");
    assert.equal(nextTabForKey(tabs, "monitor", "Enter"), null);
    assert.equal(nextTabForKey([], "monitor", "ArrowRight"), null);
  });
});

describe("UX v2 open-source copy hygiene across ui/src/ and ui/dist/index.html", () => {
  // Exact 8 lowercase tokens mirrored from crates/companion-ui/src/tests.rs
  const FORBIDDEN_CI = [
    "cloudcode",
    "jetski",
    "-cloudcode-pa.googleapis.com",
    "restart required",
    "agy companion",
    "coming soon",
    "refreshbtn",
    "auto \u2192 workspace",
  ] as const;

  it("contains zero forbidden internal/legacy tokens in every ui/src/ file and ui/dist/index.html", () => {
    const uiSrcDir = fileURLToPath(new URL("../src/", import.meta.url));
    const srcFiles = listFilesRecursive(uiSrcDir);
    assert.ok(srcFiles.length >= 10, `Expected >= 10 files under ui/src, found ${srcFiles.length}`);

    for (const file of srcFiles) {
      const lower = fs.readFileSync(file, "utf8").toLowerCase();
      for (const token of FORBIDDEN_CI) {
        assert.equal(
          lower.includes(token),
          false,
          `Forbidden token ${JSON.stringify(token)} found in ${path.basename(file)}`,
        );
      }
    }

    const distPath = fileURLToPath(new URL("../dist/index.html", import.meta.url));
    assert.equal(fs.existsSync(distPath), true, "Expected built ui/dist/index.html to exist");
    const distHtml = fs.readFileSync(distPath, "utf8");
    const distLower = distHtml.toLowerCase();
    for (const token of FORBIDDEN_CI) {
      assert.equal(
        distLower.includes(token),
        false,
        `Forbidden token ${JSON.stringify(token)} found in ui/dist/index.html`,
      );
    }
  });
});
