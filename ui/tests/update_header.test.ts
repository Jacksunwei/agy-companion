import assert from "node:assert/strict";
import fs from "node:fs";
import { afterEach, beforeEach, describe, it } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { createFooterController } from "../src/footer.ts";
import { callSidecarApi } from "../src/transport.ts";
import { parseSettingsSnapshot, parseUpdateStatusSnapshot } from "../src/decoders.ts";
import {
  type AppState,
  type HostPlatform,
  type SettingsSnapshot,
  type UpdateStatusSnapshot,
} from "../src/types.ts";
import {
  FRESH_CONFIRM_AUTO_DISMISS_MS,
  RELOAD_PILL_AUTO_DISMISS_MS,
  createUpdateHeaderController,
  formatChannelLabel,
  formatRelativeAge,
  type UpdateHeaderOptions,
} from "../src/update_header.ts";
import {
  UPGRADE_DISCONNECT_GRACE_MS,
  UPGRADE_MIN_DISCONNECT_POLLS,
  UPGRADE_POLL_INTERVAL_MS,
  createUpgradePoller,
} from "../src/upgrade_poller.ts";
import {
  WHATS_NEW_ENTRIES,
  WHATS_NEW_RELEASES_URL,
  compareSemVer,
  resolveWhatsNew,
  type WhatsNewEntry,
} from "../src/whats_new.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

function loadFixture<T>(name: string): T {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as T;
}

function loadActiveSnapshot(overrides: Partial<SettingsSnapshot> = {}): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(loadFixture("settings_snapshot_active.json"));
  assert.ok(parsed !== null);
  return { ...parsed, ...overrides };
}

const FIXED_NOW_MS = 1_760_000_300_000; // 5m after 1_760_000_000_000

function makeUpdate(overrides: Partial<UpdateStatusSnapshot> = {}): UpdateStatusSnapshot {
  return {
    state: "up_to_date",
    channel: "npx",
    current_version: "0.1.3",
    latest_version: "0.1.3",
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

function makeAppState(snapshot: SettingsSnapshot): AppState {
  return {
    connected: true,
    standalone: false,
    hydratedFromInitialResult: true,
    initialTabApplied: true,
    tabPinnedByUser: false,
    activeTab: "monitor",
    snapshot,
    snapshotEpoch: 1,
    loadError: null,
    sidecarStatus: "connected",
    sidecarFailStreak: 0,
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
  };
}

describe("update wire types, SemVer comparator, formatters, and transport allow-list", () => {
  it("parses UpdateStatusSnapshot and embeds it in SettingsSnapshot", () => {
    const rawUpdate = makeUpdate({
      state: "available",
      channel: "uvx",
      current_version: "0.1.3-dev.1",
      latest_version: "0.1.4",
      can_one_click_upgrade: false,
      fallback_command: "uvx --refresh agy-companion install",
    });
    const parsed = parseUpdateStatusSnapshot(rawUpdate);
    assert.deepEqual(parsed, rawUpdate);

    assert.equal(parseUpdateStatusSnapshot(null), null);
    assert.equal(parseUpdateStatusSnapshot({ ...rawUpdate, state: "bogus" }), null);
    assert.equal(parseUpdateStatusSnapshot({ ...rawUpdate, channel: "brew" }), null);
    assert.equal(parseUpdateStatusSnapshot({ ...rawUpdate, current_version: "" }), null);

    const rawSnap = loadFixture<Record<string, unknown>>("settings_snapshot_active.json");
    const withUpdate = parseSettingsSnapshot({ ...rawSnap, update: rawUpdate });
    assert.ok(withUpdate !== null);
    assert.deepEqual(withUpdate.update, rawUpdate);

    const withoutUpdate = parseSettingsSnapshot(rawSnap);
    assert.ok(withoutUpdate !== null);
    assert.equal(withoutUpdate.update, null);
  });

  it("compares SemVer 2.0.0 versions and formats relative ages and channel labels", () => {
    assert.equal(compareSemVer("0.1.2", "0.1.3"), -1);
    assert.equal(compareSemVer("0.1.3-dev.2", "0.1.3"), -1);
    assert.equal(compareSemVer("0.1.3-dev.2", "0.1.3-dev.10"), -1);
    assert.equal(compareSemVer("0.1.3", "0.1.3"), 0);
    assert.equal(compareSemVer("0.2.0", "0.1.9"), 1);
    assert.equal(compareSemVer("v0.1.3", "0.1.3"), null);

    assert.equal(formatChannelLabel("npx"), "npx");
    assert.equal(formatChannelLabel("uvx"), "uvx");
    assert.equal(formatChannelLabel("direct"), "direct");
    assert.equal(formatChannelLabel("local"), "local dev");

    assert.equal(formatRelativeAge(FIXED_NOW_MS, FIXED_NOW_MS), "just now");
    assert.equal(formatRelativeAge(FIXED_NOW_MS - 45_000, FIXED_NOW_MS), "just now");
    assert.equal(formatRelativeAge(FIXED_NOW_MS - 300_000, FIXED_NOW_MS), "5m ago");
    assert.equal(formatRelativeAge(FIXED_NOW_MS - 7_200_000, FIXED_NOW_MS), "2h ago");
    assert.equal(formatRelativeAge(FIXED_NOW_MS - 172_800_000, FIXED_NOW_MS), "2d ago");
  });

  it("allows get_update_status, check_update, and start_upgrade without conversation_id", async () => {
    const requests: Array<{
      url: string;
      headers: Record<string, string>;
      body: Record<string, unknown>;
    }> = [];
    const origFetch = globalThis.fetch;
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      requests.push({
        url,
        headers: (init?.headers ?? {}) as Record<string, string>,
        body,
      });
      return new Response(JSON.stringify(makeUpdate()), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    try {
      const ctx = { token: "tok-upd", conversationId: "conv-upd-123456" };
      for (const tool of ["get_update_status", "check_update", "start_upgrade"] as const) {
        const res = await callSidecarApi(ctx, tool, {}, parseUpdateStatusSnapshot);
        assert.equal(res.ok, true, `${tool} should succeed`);
      }
      assert.deepEqual(
        requests.map((r) => r.url),
        ["/_api/get_update_status", "/_api/check_update", "/_api/start_upgrade"],
      );
      for (const req of requests) {
        assert.equal(req.headers["X-Sidecar-Token"], "tok-upd");
        assert.equal("conversation_id" in req.body, false);
      }
    } finally {
      globalThis.fetch = origFetch;
    }
  });
});

describe("createUpdateHeaderController morphing action pill & honest popovers", () => {
  let env: FakeDomEnv;

  beforeEach(() => {
    env = installFakeDom();
  });

  afterEach(() => {
    env.teardown();
  });

  function mountHeader(options?: UpdateHeaderOptions) {
    const root = document.createElement("div") as unknown as HTMLElement;
    const brand = document.createElement("div") as unknown as HTMLElement;
    root.append(brand);
    document.body.append(root);

    let checkCalls = 0;
    let upgradeCalls = 0;
    let reloadCalls = 0;
    const externalUrls: Array<{ url: string; displayUrl: string }> = [];
    const toasts: string[] = [];

    const ctrl = createUpdateHeaderController(
      brand,
      root,
      {
        onCheckUpdate: () => {
          checkCalls += 1;
        },
        onStartUpgrade: () => {
          upgradeCalls += 1;
        },
        onReloadPanel: () => {
          reloadCalls += 1;
        },
        onOpenExternalUrl: (url, displayUrl) => {
          externalUrls.push({ url, displayUrl });
        },
        onToast: (msg) => {
          toasts.push(msg);
        },
      },
      { nowMs: () => FIXED_NOW_MS, ...options },
    );

    return {
      ctrl,
      get checkCalls() {
        return checkCalls;
      },
      get upgradeCalls() {
        return upgradeCalls;
      },
      get reloadCalls() {
        return reloadCalls;
      },
      externalUrls,
      toasts,
    };
  }

  it("renders quiet Check for updates pill when idle, handles manual Checking -> 2.5s Up to date, keeps hourly checks visually silent, and hides ONLY on env disable", () => {
    let now = FIXED_NOW_MS;
    let nextId = 1;
    const timers = new Map<number, { at: number; cb: () => void }>();
    const scheduleFn = (cb: () => void, ms: number) => {
      const id = nextId++;
      timers.set(id, { at: now + ms, cb });
      return id;
    };
    const clearFn = (id: number) => {
      timers.delete(id);
    };
    const advance = (ms: number) => {
      now += ms;
      for (const [id, entry] of Array.from(timers.entries())) {
        if (entry.at <= now) {
          timers.delete(id);
          entry.cb();
        }
      }
    };

    const h = mountHeader({ scheduleFn, clearFn, nowMs: () => now });
    const snap = loadActiveSnapshot({
      binary_version: "0.1.3",
      update: makeUpdate({ state: "up_to_date", channel: "npx", current_version: "0.1.3" }),
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.versionBtn.hidden, false);
    assert.equal(h.ctrl.versionBtn.textContent, "0.1.3");
    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(h.ctrl.upgradeBtn.textContent, "Check for updates");
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-expanded"), null);
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), null);

    // Clicking idle header pill triggers onCheckUpdate directly
    (h.ctrl.upgradeBtn as unknown as FakeElement).dispatchEvent(new FakeEvent("click"));
    assert.equal(h.checkCalls, 1);

    // Silent hourly background check (effective.checking === true, checkingUpdate === false)
    // keeps header pill quiet is-idle while #version-popover reflects Checking for updates…
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({ state: "up_to_date", checking: true }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(h.ctrl.upgradeBtn.textContent, "Check for updates");
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Checking for updates\u2026/);

    // Manual check (checkingUpdate === true) transitions header pill to Checking… spinner
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: true,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-checking is-active");
    assert.equal(h.ctrl.upgradeBtn.disabled, true);
    assert.ok(h.ctrl.upgradeBtn.querySelector(".hdr-spinner") !== null);
    assert.match(h.ctrl.upgradeBtn.textContent ?? "", /Checking\u2026/);

    // Manual check finishes up-to-date -> brief 2.5s ✓ Up to date -> returns to quiet Check for updates
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    h.ctrl.notifyManualCheckUpToDate();
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-fresh");
    assert.equal(h.ctrl.upgradeBtn.textContent, "\u2713 Up to date");
    assert.equal(h.ctrl.upgradeBtn.disabled, true);

    advance(FRESH_CONFIRM_AUTO_DISMISS_MS - 1);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-fresh");
    advance(1);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(h.ctrl.upgradeBtn.textContent, "Check for updates");

    // Env kill-switch hides action pill completely and disables popover Check button
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "disabled",
          auto_check_enabled: false,
          auto_check_disabled_by_env: true,
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.hidden, true);
    const checkBtn = h.ctrl.versionPopover.querySelector("button") as unknown as FakeElement;
    assert.equal(checkBtn.disabled, true);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Disabled by env/);
    h.ctrl.destroy();
  });

  it("renders honest #version-popover states (Not checked yet, Check failed, Auto-check off with manual check enabled, Checked 5m ago)", () => {
    const h = mountHeader();
    const checkBtn = h.ctrl.versionPopover.querySelector("button") as unknown as FakeElement;

    // 1. Unchecked (checked_at_ms === null) -> "Not checked yet", NEVER "Up to date"
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({ state: "up_to_date", checked_at_ms: null }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Not checked yet/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Checks hourly while running/);
    assert.doesNotMatch(h.ctrl.versionPopover.textContent ?? "", /Up to date/);

    // 2. Check failed (check_error !== null) -> "Check failed" + error + "Last checked 5m ago", NEVER "Up to date"
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "up_to_date",
          checked_at_ms: FIXED_NOW_MS - 300_000,
          check_error: "DNS lookup failed",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Check failed/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /DNS lookup failed/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Last checked 5m ago/);
    assert.doesNotMatch(h.ctrl.versionPopover.textContent ?? "", /Up to date/);

    // 3. Auto-check off (not env disabled) -> "Auto-check off · Checked 5m ago", manual button stays enabled
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "up_to_date",
          checked_at_ms: FIXED_NOW_MS - 300_000,
          auto_check_enabled: false,
          auto_check_disabled_by_env: false,
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Up to date/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Auto-check off · Checked 5m ago/);
    assert.equal(checkBtn.disabled, false);
    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    checkBtn.dispatchEvent(new FakeEvent("click"));
    assert.equal(h.checkCalls, 1);

    // 4. Normal up_to_date with checked_at_ms -> "Up to date" + "Checked 5m ago"
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "up_to_date",
          checked_at_ms: FIXED_NOW_MS - 300_000,
          auto_check_enabled: true,
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.match(h.ctrl.versionPopover.textContent ?? "", /v0\.1\.3 · npx/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Up to date/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Checked 5m ago/);
    h.ctrl.destroy();
  });

  it("shows Update Available / Update (NO version number in pill), triggers direct 1-click upgrade with NO confirmation popover, and announces via aria-live", () => {
    const h = mountHeader();
    const snap = loadActiveSnapshot({
      binary_version: "0.1.3",
      update: makeUpdate({
        state: "available",
        current_version: "0.1.3",
        latest_version: "0.2.0",
        can_one_click_upgrade: true,
        fallback_command: "npx -y agy-companion@latest install",
      }),
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-available is-active");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-full")?.textContent, "Update Available");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-compact")?.textContent, "Update");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-compact")?.getAttribute("aria-hidden"), "true");
    // Explicit user decision: NO version number in the header pill text
    assert.equal((h.ctrl.upgradeBtn.textContent ?? "").includes("0.2.0"), false);
    // Target version lives in title tooltip and #version-popover
    assert.match(h.ctrl.upgradeBtn.title, /v0\.2\.0/);
    assert.match(h.ctrl.versionPopover.textContent ?? "", /v0\.2\.0 available/);
    // Direct 1-click state omits popover ARIA attributes
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-expanded"), null);
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), null);
    // Live region announces transition
    assert.equal(h.ctrl.liveRegion.getAttribute("aria-live"), "polite");
    assert.match(h.ctrl.liveRegion.textContent ?? "", /Update available.*v0\.2\.0/);

    (h.ctrl.upgradeBtn as unknown as FakeElement).dispatchEvent(new FakeEvent("click"));
    assert.equal(h.upgradeCalls, 1);
    assert.equal(h.ctrl.isUpgradePopoverOpen(), false);
    h.ctrl.destroy();
  });

  it("opens copyable fallback command popover with popover ARIA attributes when can_one_click_upgrade is false (local/direct/missing PATH)", () => {
    const h = mountHeader();
    const snap = loadActiveSnapshot({
      binary_version: "0.1.3",
      update: makeUpdate({
        state: "available",
        channel: "local",
        current_version: "0.1.3",
        latest_version: "0.2.0",
        can_one_click_upgrade: false,
        fallback_command: "git pull && ./scripts/dev-install.sh",
      }),
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), "upgrade-popover");
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-expanded"), "false");

    (h.ctrl.upgradeBtn as unknown as FakeElement).dispatchEvent(new FakeEvent("click"));
    assert.equal(h.upgradeCalls, 0);
    assert.equal(h.ctrl.isUpgradePopoverOpen(), true);
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-expanded"), "true");
    assert.match(h.ctrl.upgradePopover.textContent ?? "", /v0\.1\.3 \u2192 v0\.2\.0/);
    assert.match(
      h.ctrl.upgradePopover.textContent ?? "",
      /Local dev build \u2014 update from your checkout:/,
    );
    const code = h.ctrl.upgradePopover.querySelector(".cmd code");
    assert.equal(code?.textContent, "git pull && ./scripts/dev-install.sh");
    const copyBtn = h.ctrl.upgradePopover.querySelector(".cmd button");
    assert.equal(copyBtn?.textContent, "Copy");
    h.ctrl.destroy();
  });

  it("renders disabled spinner pill during upgrading and disables Check for updates", () => {
    const h = mountHeader();
    const snap = loadActiveSnapshot({
      binary_version: "0.1.3",
      update: makeUpdate({
        state: "upgrading",
        current_version: "0.1.3",
        latest_version: "0.2.0",
      }),
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap,
      checkingUpdate: false,
      holdingUpgrading: true,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-upgrading is-active");
    assert.equal(h.ctrl.upgradeBtn.disabled, true);
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), null);
    assert.ok(h.ctrl.upgradeBtn.querySelector(".hdr-spinner") !== null);
    assert.match(h.ctrl.upgradeBtn.textContent ?? "", /Upgrading\u2026/);
    const checkBtn = h.ctrl.versionPopover.querySelector("button") as unknown as FakeElement;
    assert.equal(checkBtn.disabled, true);
    h.ctrl.destroy();
  });

  it("renders Windows Updated pill with platform quitReopenCapitalized popover copy and Unix Reload panel pill", () => {
    const h = mountHeader();

    // Windows upgraded
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "windows",
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.3",
          latest_version: "0.2.0",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.upgradeBtn.textContent, "\u2713 Updated");
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), "upgrade-popover");
    (h.ctrl.upgradeBtn as unknown as FakeElement).dispatchEvent(new FakeEvent("click"));
    assert.equal(h.ctrl.isUpgradePopoverOpen(), true);
    assert.equal(h.reloadCalls, 0);
    assert.match(
      h.ctrl.upgradePopover.textContent ?? "",
      /Proxy updated to v0\.2\.0\. Quit Antigravity \(File \u2192 Exit\) and reopen it from the "Antigravity \(Companion\)" Start Menu shortcut/,
    );

    // Unix upgraded (seen without initiating from this tab)
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.3",
          latest_version: "0.2.0",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-full")?.textContent, "\u2713 Reload panel");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-compact")?.textContent, "\u2713 Reload");
    assert.equal(h.ctrl.upgradeBtn.getAttribute("aria-controls"), null);
    (h.ctrl.upgradeBtn as unknown as FakeElement).dispatchEvent(new FakeEvent("click"));
    assert.equal(h.reloadCalls, 1);
    h.ctrl.destroy();
  });

  it("auto-opens failed popover ONLY on live upgrading -> failed transition, NEVER on fresh mount/reopen", () => {
    // 1. Fresh panel mount with pre-existing failed state must NOT auto-open popover
    const hMount = mountHeader();
    hMount.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "failed",
          latest_version: "0.2.0",
          error: "previous failure",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(hMount.ctrl.upgradeBtn.querySelector(".lbl-full")?.textContent, "Upgrade failed");
    assert.equal(hMount.ctrl.upgradeBtn.querySelector(".lbl-compact")?.textContent, "Failed");
    assert.equal(hMount.ctrl.isUpgradePopoverOpen(), false);
    hMount.ctrl.destroy();

    // 2. Live transition upgrading -> failed auto-opens popover with error, fallback cmd, and conditional Retry
    const h = mountHeader();
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({ state: "upgrading", latest_version: "0.2.0" }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.isUpgradePopoverOpen(), false);

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "failed",
          latest_version: "0.2.0",
          can_one_click_upgrade: true,
          fallback_command: "npx -y agy-companion@latest install",
          error: "npm exited with code 1",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.isUpgradePopoverOpen(), true);
    assert.equal(h.ctrl.liveRegion.textContent, "Upgrade failed");
    assert.match(h.ctrl.upgradePopover.textContent ?? "", /npm exited with code 1/);
    assert.equal(
      h.ctrl.upgradePopover.querySelector(".cmd code")?.textContent,
      "npx -y agy-companion@latest install",
    );

    const retryBtn = h.ctrl.upgradePopover.querySelector(
      ".hdr-pop-act-row button",
    ) as unknown as FakeElement;
    assert.ok(retryBtn);
    assert.equal(retryBtn.textContent, "Retry");
    retryBtn.dispatchEvent(new FakeEvent("click"));
    assert.equal(h.upgradeCalls, 1);
    assert.equal(h.ctrl.isUpgradePopoverOpen(), false);

    // Failed without PATH hides Retry button
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "failed",
          can_one_click_upgrade: false,
          error: "npx missing",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradePopover.querySelector(".hdr-pop-act-row button"), null);
    h.ctrl.destroy();
  });

  it("converges immediately on Unix fresh mount when binary_version >= latest_version (preserves #118)", () => {
    const h = mountHeader();
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.1.1",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.1",
          latest_version: "0.1.1",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    // Morphs directly to quiet idle pill (no Reload panel pill) and Up to date in popover
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(h.ctrl.upgradeBtn.textContent, "Check for updates");
    assert.match(h.ctrl.versionPopover.textContent ?? "", /Up to date/);
    assert.doesNotMatch(h.ctrl.versionPopover.textContent ?? "", /Updated to/);
    h.ctrl.destroy();
  });

  it("auto-dismisses Unix Reload panel after RELOAD_PILL_AUTO_DISMISS_MS back to quiet idle, stays dismissed across polls, and re-arms on new upgrade (#118)", () => {
    let now = 1_000_000;
    let nextId = 1;
    const timers = new Map<number, { at: number; cb: () => void }>();
    const scheduleFn = (cb: () => void, ms: number) => {
      const id = nextId++;
      timers.set(id, { at: now + ms, cb });
      return id;
    };
    const clearFn = (id: number) => {
      timers.delete(id);
    };
    const advance = (ms: number) => {
      now += ms;
      for (const [id, entry] of Array.from(timers.entries())) {
        if (entry.at <= now) {
          timers.delete(id);
          entry.cb();
        }
      }
    };

    const h = mountHeader({ scheduleFn, clearFn });

    // Panel initially opened on vOld (0.1.0)
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.1.0",
        update: makeUpdate({
          state: "up_to_date",
          current_version: "0.1.0",
          latest_version: "0.1.0",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");

    // Sidecar upgrades to 0.1.1 -> already-open vOld tab sees state: "upgraded"
    const upgradedSnap = loadActiveSnapshot({
      platform: "macos",
      binary_version: "0.1.1",
      update: makeUpdate({
        state: "upgraded",
        current_version: "0.1.1",
        latest_version: "0.1.1",
      }),
    });
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: upgradedSnap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-upgraded is-active");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-full")?.textContent, "\u2713 Reload panel");
    assert.equal(timers.size, 1);

    // Still active just before timeout
    advance(RELOAD_PILL_AUTO_DISMISS_MS - 1);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-upgraded is-active");

    // Auto-dismisses at RELOAD_PILL_AUTO_DISMISS_MS back to quiet is-idle
    advance(1);
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(timers.size, 0);

    // Stays quiet on subsequent update() polls with state: "upgraded"
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: upgradedSnap,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-idle");
    assert.equal(timers.size, 0);

    // Leaving "upgraded" and entering a new upgrade cycle re-arms the pill + timer
    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.1.1",
        update: makeUpdate({
          state: "available",
          current_version: "0.1.1",
          latest_version: "0.1.2",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-available is-active");

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.1.2",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.2",
          latest_version: "0.1.2",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(h.ctrl.upgradeBtn.className, "hdr-action-pill is-upgraded is-active");
    assert.equal(h.ctrl.upgradeBtn.querySelector(".lbl-full")?.textContent, "\u2713 Reload panel");
    assert.equal(timers.size, 1);

    h.ctrl.destroy();
    assert.equal(timers.size, 0);
  });

  it("cancels pending auto-dismiss timers cleanly on destroy()", () => {
    let nextId = 1;
    const timers = new Map<number, () => void>();
    const cleared: number[] = [];

    const h = mountHeader({
      scheduleFn: (cb) => {
        const id = nextId++;
        timers.set(id, cb);
        return id;
      },
      clearFn: (id) => {
        cleared.push(id);
        timers.delete(id);
      },
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "linux",
        binary_version: "0.1.0",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.0",
          latest_version: "0.1.1",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(timers.size, 1);

    h.ctrl.destroy();
    assert.equal(timers.size, 0);
    assert.equal(cleared.length, 1);
  });

  it("keeps Windows Updated pill visible without auto-dismissing when binary_version < latest_version", () => {
    let now = 1_000_000;
    let nextId = 1;
    const timers = new Map<number, { at: number; cb: () => void }>();

    const h = mountHeader({
      scheduleFn: (cb, ms) => {
        const id = nextId++;
        timers.set(id, { at: now + ms, cb });
        return id;
      },
      clearFn: (id) => {
        timers.delete(id);
      },
    });

    h.ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        platform: "windows",
        binary_version: "0.1.3",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.1.3",
          latest_version: "0.2.0",
        }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    assert.equal(h.ctrl.upgradeBtn.textContent, "\u2713 Updated");
    assert.equal(timers.size, 0);

    now += RELOAD_PILL_AUTO_DISMISS_MS * 2;
    assert.equal(h.ctrl.upgradeBtn.hidden, false);
    assert.equal(h.ctrl.upgradeBtn.textContent, "\u2713 Updated");
    h.ctrl.destroy();
  });
});

describe("createUpgradePoller sleep-safe disconnect grace, onWake(), and Unix auto-reload once", () => {
  function createFakeClock() {
    let now = 1_000_000;
    let nextId = 1;
    const timers = new Map<number, { at: number; cb: () => void }>();

    return {
      nowMs: () => now,
      jumpWallClock: (ms: number) => {
        now += ms;
      },
      scheduleFn: (cb: () => void, ms: number) => {
        const id = nextId++;
        timers.set(id, { at: now + ms, cb });
        return id;
      },
      clearFn: (id: number) => {
        timers.delete(id);
      },
      async advance(ms: number) {
        now += ms;
        for (const [id, entry] of Array.from(timers.entries())) {
          if (entry.at <= now) {
            timers.delete(id);
            entry.cb();
            await Promise.resolve();
            await Promise.resolve();
          }
        }
      },
      pendingCount: () => timers.size,
    };
  }

  it("holds Upgrading across <10s Unix execve disconnect blips and auto-reloads once on new version", async () => {
    const clock = createFakeClock();
    const responses: Array<
      { ok: true; data: UpdateStatusSnapshot } | { ok: false; error: string }
    > = [
      { ok: false, error: "Failed to fetch" },
      { ok: false, error: "Failed to fetch" },
      {
        ok: true,
        data: makeUpdate({
          state: "up_to_date",
          current_version: "0.2.0",
          latest_version: "0.2.0",
        }),
      },
    ];
    let pollIdx = 0;
    let reloadCount = 0;
    let disconnectTimeouts = 0;
    const platform: HostPlatform = "macos";

    const poller = createUpgradePoller({
      pollUpdateStatus: async () => responses[Math.min(pollIdx++, responses.length - 1)],
      getPlatform: () => platform,
      onUpdateStatus: () => {},
      onHoldingChange: () => {},
      onDisconnectTimeout: () => {
        disconnectTimeouts += 1;
      },
      reloadPage: () => {
        reloadCount += 1;
      },
      nowMs: clock.nowMs,
      scheduleFn: clock.scheduleFn,
      clearFn: clock.clearFn,
    });

    poller.notifyUpgradeStarted(
      makeUpdate({ state: "upgrading", current_version: "0.1.3", latest_version: "0.2.0" }),
    );
    assert.equal(poller.isHoldingUpgrading(), true);
    assert.equal(poller.isPolling(), true);

    await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    assert.equal(poller.isHoldingUpgrading(), true);
    assert.equal(reloadCount, 0);
    assert.equal(disconnectTimeouts, 0);

    await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    assert.equal(poller.isHoldingUpgrading(), true);
    assert.equal(reloadCount, 0);

    await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    assert.equal(reloadCount, 1);
    assert.equal(poller.didAutoReload(), true);
    assert.equal(poller.isHoldingUpgrading(), false);
    assert.equal(poller.isPolling(), false);

    // Further snapshots must NOT trigger a second reload
    poller.syncSettingsSnapshot(
      loadActiveSnapshot({
        platform: "macos",
        binary_version: "0.2.0",
        update: makeUpdate({
          state: "upgraded",
          current_version: "0.2.0",
          latest_version: "0.2.0",
        }),
      }),
    );
    assert.equal(reloadCount, 1);
    poller.destroy();
  });

  it("requires BOTH >=10s AND >=5 consecutive disconnects, and onWake() resets disconnect counters and probes immediately", async () => {
    const clock = createFakeClock();
    assert.equal(UPGRADE_MIN_DISCONNECT_POLLS, 5);
    let failMode = true;
    let pollCount = 0;
    let disconnectTimeouts = 0;
    let reloadCount = 0;

    const poller = createUpgradePoller({
      pollUpdateStatus: async () => {
        pollCount += 1;
        if (failMode) {
          return { ok: false, error: "connection refused" };
        }
        return {
          ok: true,
          data: makeUpdate({
            state: "upgraded",
            current_version: "0.2.0",
            latest_version: "0.2.0",
          }),
        };
      },
      getPlatform: () => "linux",
      onUpdateStatus: () => {},
      onHoldingChange: () => {},
      onDisconnectTimeout: () => {
        disconnectTimeouts += 1;
      },
      reloadPage: () => {
        reloadCount += 1;
      },
      nowMs: clock.nowMs,
      scheduleFn: clock.scheduleFn,
      clearFn: clock.clearFn,
    });

    poller.notifyUpgradeStarted(
      makeUpdate({ state: "upgrading", current_version: "0.1.3", latest_version: "0.2.0" }),
    );

    // Poll #1 fails -> starts firstDisconnectAtMs, consecutiveDisconnects = 1
    await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    assert.equal(disconnectTimeouts, 0);

    // Simulate 60s OS sleep before poll #2 fires -> wall elapsed >= 10s, but only 2 polls (< 5) -> MUST NOT timeout!
    clock.jumpWallClock(60_000);
    await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    assert.equal(pollCount, 2);
    assert.equal(disconnectTimeouts, 0);
    assert.equal(poller.isHoldingUpgrading(), true);

    // onWake() resets disconnect counters and fires immediate probe
    failMode = false;
    poller.onWake();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(pollCount, 3);
    assert.equal(disconnectTimeouts, 0);
    assert.equal(reloadCount, 1);
    poller.destroy();
  });

  it("releases hold and invokes onDisconnectTimeout only once BOTH >=10s AND >=5 consecutive disconnects elapse", async () => {
    const clock = createFakeClock();
    let disconnectTimeouts = 0;

    const poller = createUpgradePoller({
      pollUpdateStatus: async () => ({ ok: false, error: "connection refused" }),
      getPlatform: () => "linux",
      onUpdateStatus: () => {},
      onHoldingChange: () => {},
      onDisconnectTimeout: () => {
        disconnectTimeouts += 1;
      },
      reloadPage: () => {
        assert.fail("must not reload on disconnect timeout");
      },
      nowMs: clock.nowMs,
      scheduleFn: clock.scheduleFn,
      clearFn: clock.clearFn,
    });

    poller.notifyUpgradeStarted(
      makeUpdate({ state: "upgrading", current_version: "0.1.3", latest_version: "0.2.0" }),
    );

    // 6 polls over 12s -> poll #1 starts clock at t+2s, poll #6 at t+12s has elapsed=10s & count=6 (>=5)
    for (
      let elapsed = 0;
      elapsed <= UPGRADE_DISCONNECT_GRACE_MS + UPGRADE_POLL_INTERVAL_MS;
      elapsed += UPGRADE_POLL_INTERVAL_MS
    ) {
      await clock.advance(UPGRADE_POLL_INTERVAL_MS);
    }

    assert.equal(disconnectTimeouts, 1);
    assert.equal(poller.isHoldingUpgrading(), false);
    assert.equal(poller.isPolling(), false);
    poller.destroy();
  });

  it("does NOT auto-reload on Windows and delivers upgraded status to UI", async () => {
    const clock = createFakeClock();
    let reloadCount = 0;
    const delivered: UpdateStatusSnapshot[] = [];

    const poller = createUpgradePoller({
      pollUpdateStatus: async () => ({
        ok: true,
        data: makeUpdate({
          state: "upgraded",
          current_version: "0.1.3",
          latest_version: "0.2.0",
        }),
      }),
      getPlatform: () => "windows",
      onUpdateStatus: (status) => {
        delivered.push(status);
      },
      onHoldingChange: () => {},
      onDisconnectTimeout: () => {},
      reloadPage: () => {
        reloadCount += 1;
      },
      nowMs: clock.nowMs,
      scheduleFn: clock.scheduleFn,
      clearFn: clock.clearFn,
    });

    poller.notifyUpgradeStarted(
      makeUpdate({ state: "upgrading", current_version: "0.1.3", latest_version: "0.2.0" }),
    );
    await clock.advance(UPGRADE_POLL_INTERVAL_MS);

    assert.equal(reloadCount, 0);
    assert.equal(delivered.length, 1);
    assert.equal(delivered[0].state, "upgraded");
    assert.equal(poller.isPolling(), false);
    poller.destroy();
  });
});

describe("footer version-skew suppression during upgrading/upgraded", () => {
  let env: FakeDomEnv;

  beforeEach(() => {
    env = installFakeDom();
  });

  afterEach(() => {
    env.teardown();
  });

  it("suppresses Reopen needed while update.state is upgrading or upgraded", () => {
    const container = document.createElement("div") as unknown as HTMLElement;
    document.body.append(container);
    const footer = createFooterController(container, {
      onOpenExternalUrl: () => {},
    });

    const skewed = loadActiveSnapshot({
      version_skew: true,
      binary_version: "0.2.0",
      update: makeUpdate({ state: "up_to_date" }),
    });
    footer.update(makeAppState(skewed));
    assert.match(footer.footer.textContent ?? "", /Reopen needed/);
    assert.match(footer.popover.textContent ?? "", /Companion/);
    assert.match(footer.popover.textContent ?? "", /Reopen needed/);

    footer.update(
      makeAppState({
        ...skewed,
        update: makeUpdate({ state: "upgrading", latest_version: "0.2.0" }),
      }),
    );
    assert.match(footer.footer.textContent ?? "", /Live/);
    assert.doesNotMatch(footer.footer.textContent ?? "", /Reopen needed/);
    assert.match(footer.popover.textContent ?? "", /Live/);
    assert.doesNotMatch(footer.popover.textContent ?? "", /Reopen needed/);

    footer.update(
      makeAppState({
        ...skewed,
        update: makeUpdate({ state: "upgraded", latest_version: "0.2.0" }),
      }),
    );
    assert.match(footer.footer.textContent ?? "", /Live/);
    assert.doesNotMatch(footer.footer.textContent ?? "", /Reopen needed/);
    assert.match(footer.popover.textContent ?? "", /Live/);
    assert.doesNotMatch(footer.popover.textContent ?? "", /Reopen needed/);

    footer.destroy();
  });
});

describe("resolveWhatsNew minor-version comparison and #version-popover rendering", () => {
  let env: FakeDomEnv;

  beforeEach(() => {
    env = installFakeDom();
  });

  afterEach(() => {
    env.teardown();
  });

  it("resolves curated 0.1 highlights, explicit prevLabel cross-minor/major comparisons, -dev.N fallbacks, and invalid/unknown finals", () => {
    const dev019 = resolveWhatsNew("0.1.9-dev.5");
    assert.ok(dev019 !== null);
    assert.equal(dev019.minor, "0.1");
    assert.equal(dev019.isDev, true);
    assert.equal(dev019.heading, "Highlights in 0.1 (dev)");
    assert.equal(dev019.diffLabel, "0.1.0 \u2192 0.1.9");
    assert.equal(dev019.emptyNote, null);
    assert.equal(dev019.highlights.length, 4);
    assert.equal(
      dev019.compareUrl,
      "https://github.com/Jacksunwei/agy-companion/blob/main/CHANGELOG.md",
    );
    assert.equal(
      dev019.compareDisplayUrl,
      "github.com/Jacksunwei/agy-companion/blob/main/CHANGELOG.md",
    );

    const final018 = resolveWhatsNew("0.1.8");
    assert.ok(final018 !== null);
    assert.equal(final018.isDev, false);
    assert.equal(final018.heading, "Highlights in 0.1");
    assert.equal(final018.diffLabel, "0.1.0 \u2192 0.1.8");

    const launch010 = resolveWhatsNew("0.1.0");
    assert.ok(launch010 !== null);
    assert.equal(launch010.heading, "Highlights in 0.1");
    assert.equal(launch010.diffLabel, "Launch");

    const customEntries: ReadonlyArray<WhatsNewEntry> = [
      ...WHATS_NEW_ENTRIES.filter((entry) => entry.minor !== "0.3" && entry.minor !== "1.0"),
      {
        // A minor that is deliberately not in the curated manifest yet, so this fixture keeps
        // testing "future release" resolution even after 0.2 became a real entry.
        minor: "0.3",
        prevLabel: "0.2",
        compareUrl: "https://github.com/Jacksunwei/agy-companion/compare/v0.2.0...v0.3.0",
        highlights: [
          {
            kind: "new",
            title: "Feature A",
            detail: "Ships in 0.3.",
          },
        ],
      },
      {
        minor: "1.0",
        prevLabel: "0.2",
        compareUrl: "https://github.com/Jacksunwei/agy-companion/compare/v0.2.0...v1.0.0",
        highlights: [
          {
            kind: "improved",
            title: "Major polish",
            detail: "From beta \u2192 to GA.",
          },
        ],
      },
    ];

    const v020 = resolveWhatsNew("0.3.0", customEntries);
    assert.ok(v020 !== null);
    assert.equal(v020.heading, "What's new in 0.3");
    assert.equal(v020.diffLabel, "0.2 \u2192 0.3");

    const v021 = resolveWhatsNew("0.3.1", customEntries);
    assert.ok(v021 !== null);
    assert.equal(v021.heading, "What's new in 0.3");
    assert.equal(v021.diffLabel, "0.2 \u2192 0.3");

    const v020Dev = resolveWhatsNew("0.3.0-dev.0", customEntries);
    assert.ok(v020Dev !== null);
    assert.equal(v020Dev.heading, "What's new in 0.3 (dev)");
    assert.equal(v020Dev.diffLabel, "0.2 \u2192 0.3");

    const v100 = resolveWhatsNew("1.0.0", customEntries);
    assert.ok(v100 !== null);
    assert.equal(v100.heading, "What's new in 1.0");
    assert.equal(v100.diffLabel, "0.2 \u2192 1.0");

    const unknownDev = resolveWhatsNew("0.9.0-dev.0");
    assert.ok(unknownDev !== null);
    assert.equal(unknownDev.isDev, true);
    assert.equal(unknownDev.heading, "What's new in 0.9 (dev)");
    assert.equal(unknownDev.diffLabel, "0.5 \u2192 0.9");
    assert.match(unknownDev.emptyNote ?? "", /In-progress 0\.9 development build/);
    assert.equal(unknownDev.highlights.length, 0);
    assert.equal(unknownDev.compareUrl, WHATS_NEW_RELEASES_URL);

    const unknownDevEmptyEntries = resolveWhatsNew("0.9.0-dev.0", []);
    assert.ok(unknownDevEmptyEntries !== null);
    assert.equal(unknownDevEmptyEntries.diffLabel, "0.9 (dev)");

    assert.equal(resolveWhatsNew("0.9.0"), null);
    assert.equal(resolveWhatsNew(""), null);
    assert.equal(resolveWhatsNew("v0.1.8"), null);
    assert.equal(resolveWhatsNew("not-a-semver"), null);
  });

  it("renders grouped New/Improved sections in #version-popover, preserves checkBtn first, caches DOM across polls, and opens changelog URL", () => {
    const root = document.createElement("div") as unknown as HTMLElement;
    const brand = document.createElement("div") as unknown as HTMLElement;
    root.append(brand);
    document.body.append(root);

    let checkCalls = 0;
    const opened: Array<{ url: string; displayUrl: string }> = [];
    const ctrl = createUpdateHeaderController(
      brand,
      root,
      {
        onCheckUpdate: () => {
          checkCalls += 1;
        },
        onStartUpgrade: () => {},
        onReloadPanel: () => {},
        onOpenExternalUrl: (url, displayUrl) => {
          opened.push({ url, displayUrl });
        },
        onToast: () => {},
      },
      { nowMs: () => FIXED_NOW_MS },
    );

    const snap019 = loadActiveSnapshot({
      binary_version: "0.1.9-dev.5",
      update: makeUpdate({
        state: "up_to_date",
        channel: "local",
        current_version: "0.1.9-dev.5",
        latest_version: "0.1.9-dev.5",
      }),
    });

    ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap019,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });

    // Option A: no .hdr-ver-dot inside versionBtn
    assert.equal(ctrl.versionBtn.querySelector(".hdr-ver-dot"), null);
    assert.equal(ctrl.versionBtn.textContent, "0.1.9-dev.5");

    // checkBtn stays the first <button> inside #version-popover
    const firstBtn = ctrl.versionPopover.querySelector("button") as unknown as FakeElement;
    assert.equal(firstBtn.textContent, "Check for updates");
    firstBtn.dispatchEvent(new FakeEvent("click"));
    assert.equal(checkCalls, 1);

    const body = ctrl.versionPopover.querySelector(".whats-new-body") as unknown as FakeElement;
    const foot = ctrl.versionPopover.querySelector(".whats-new-foot") as unknown as FakeElement;
    assert.equal(body.hidden, false);
    assert.equal(foot.hidden, false);
    assert.equal(body.querySelector(".whats-new-title")?.textContent, "Highlights in 0.1 (dev)");
    assert.equal(body.querySelector(".whats-new-diff-pill")?.textContent, "0.1.0 \u2192 0.1.9");

    const groups = body.querySelectorAll(".whats-new-group");
    assert.equal(groups.length, 2);
    assert.equal(groups[0].querySelector(".whats-new-group-hdr.is-new")?.textContent, "New");
    assert.ok(groups[0].querySelector(".whats-new-group-dot.is-new") !== null);
    assert.equal(groups[0].querySelectorAll("ul.whats-new-group-list.is-new li.whats-new-item").length, 2);
    assert.equal(groups[1].querySelector(".whats-new-group-hdr.is-improved")?.textContent, "Improved");
    assert.ok(groups[1].querySelector(".whats-new-group-dot.is-improved") !== null);
    assert.equal(groups[1].querySelectorAll("ul.whats-new-group-list.is-improved li.whats-new-item").length, 2);

    const groupsNodeBeforePoll = body.querySelector(".whats-new-groups");
    // Repeat poll with same version does NOT rebuild .whats-new-body DOM
    ctrl.update({
      connected: true,
      standalone: false,
      snapshot: snap019,
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.strictEqual(body.querySelector(".whats-new-groups"), groupsNodeBeforePoll);

    const changelogBtn = foot.querySelector("button.lnk") as unknown as FakeElement;
    assert.equal(changelogBtn.textContent, "Full changelog \u2197");
    changelogBtn.dispatchEvent(new FakeEvent("click"));
    assert.deepEqual(opened, [
      {
        url: "https://github.com/Jacksunwei/agy-companion/blob/main/CHANGELOG.md",
        displayUrl: "github.com/Jacksunwei/agy-companion/blob/main/CHANGELOG.md",
      },
    ]);

    // Unknown minor -dev.N shows note fallback without groups
    ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.9.0-dev.0",
        update: makeUpdate({ current_version: "0.9.0-dev.0" }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(body.hidden, false);
    assert.equal(foot.hidden, false);
    assert.match(body.querySelector(".whats-new-note")?.textContent ?? "", /In-progress 0\.9/);
    assert.equal(body.querySelector(".whats-new-groups"), null);

    // Unknown minor final hides .whats-new-body and .whats-new-foot cleanly
    ctrl.update({
      connected: true,
      standalone: false,
      snapshot: loadActiveSnapshot({
        binary_version: "0.9.0",
        update: makeUpdate({ current_version: "0.9.0" }),
      }),
      checkingUpdate: false,
      holdingUpgrading: false,
      optimisticUpdate: null,
    });
    assert.equal(body.hidden, true);
    assert.equal(foot.hidden, true);
    assert.equal(body.children.length, 0);

    ctrl.destroy();
  });
});

describe("mountApp UpgradePoller snapshotEpoch & failed optimisticUpdate retention", () => {
  function mountUpdateApp(
    t: { mock: { method: (obj: object, name: never, fn: (...args: never[]) => unknown) => void } },
    respond: (path: string, init?: RequestInit) => Response | Promise<Response>,
  ) {
    const env = installFakeDom();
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

    t.mock.method(globalThis, "fetch" as never, (async (path: string, init?: RequestInit) => {
      if (path === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      return respond(path, init);
    }) as never);

    const mounted = mountApp();
    assert.ok(mounted);
    return {
      env,
      root,
      teardown: () => {
        mounted.destroy();
        env.teardown();
      },
      flushTimersByDelay: (targetDelay: number): number => {
        const matching = [...trackedTimers.values()].filter((entry) => entry.delay === targetDelay);
        for (const entry of matching) {
          trackedTimers.delete(entry.id);
          origClearTimeout(entry.id);
          entry.fn();
        }
        return matching.length;
      },
    };
  }

  it("applyUpdateStatus bumps snapshotEpoch so an in-flight get_settings poll cannot overwrite live upgrade status", async (t) => {
    const stalePoll = Promise.withResolvers<Response>();
    let settingsCalls = 0;
    const availableUpdate = makeUpdate({
      state: "available",
      current_version: "0.1.3",
      latest_version: "0.2.0",
    });
    const upgradingUpdate = makeUpdate({
      state: "upgrading",
      current_version: "0.1.3",
      latest_version: "0.2.0",
    });
    const upgradedUpdate = makeUpdate({
      state: "upgraded",
      current_version: "0.1.3",
      latest_version: "0.2.0",
    });

    const app = mountUpdateApp(t, (path) => {
      if (path === "/_api/get_settings") {
        settingsCalls += 1;
        if (settingsCalls === 1) {
          return Response.json(loadActiveSnapshot({ platform: "windows", update: availableUpdate }));
        }
        return stalePoll.promise;
      }
      if (path === "/_api/start_upgrade") {
        return Response.json(upgradingUpdate);
      }
      if (path === "/_api/get_update_status") {
        return Response.json(upgradedUpdate);
      }
      throw new Error(`unexpected call ${path}`);
    });

    try {
      await setImmediate();
      await setImmediate();

      const pill = () => app.root.querySelector(".hdr-action-pill")!;
      assert.ok(pill().classList.contains("is-available"));

      pill().click();
      await setImmediate();
      await setImmediate();
      assert.ok(pill().classList.contains("is-upgrading"));

      // Start a 10s get_settings poll while UpgradePoller is running (poll #2 remains in flight).
      assert.equal(app.flushTimersByDelay(10_000), 1);
      assert.equal(settingsCalls, 2);

      // UpgradePoller completes (2s timer) -> applyUpdateStatus sets "upgraded" and bumps snapshotEpoch.
      assert.equal(app.flushTimersByDelay(UPGRADE_POLL_INTERVAL_MS), 1);
      await setImmediate();
      await setImmediate();
      assert.ok(pill().classList.contains("is-upgraded"));

      // Now the older in-flight get_settings poll resolves with stale "available" -> must be discarded!
      stalePoll.resolve(Response.json(loadActiveSnapshot({ platform: "windows", update: availableUpdate })));
      await setImmediate();
      await setImmediate();
      assert.ok(
        pill().classList.contains("is-upgraded"),
        "stale pre-applyUpdateStatus get_settings poll must not revert upgraded pill to available",
      );
    } finally {
      app.teardown();
    }
  });

  it("retains failed start_upgrade optimisticUpdate across subsequent 10s get_settings polls still reporting available", async (t) => {
    const availableUpdate = makeUpdate({
      state: "available",
      current_version: "0.1.3",
      latest_version: "0.2.0",
    });
    const app = mountUpdateApp(t, (path) => {
      if (path === "/_api/get_settings") {
        return Response.json(loadActiveSnapshot({ platform: "windows", update: availableUpdate }));
      }
      if (path === "/_api/start_upgrade") {
        return Response.json({ error: "Permission denied" }, { status: 500 });
      }
      throw new Error(`unexpected call ${path}`);
    });

    try {
      await setImmediate();
      await setImmediate();

      const pill = () => app.root.querySelector(".hdr-action-pill")!;
      assert.ok(pill().classList.contains("is-available"));

      pill().click();
      await setImmediate();
      await setImmediate();
      assert.ok(pill().classList.contains("is-failed"));

      // Next 10s poll still returns backend state="available" -> local failed state must remain visible.
      assert.equal(app.flushTimersByDelay(10_000), 1);
      await setImmediate();
      await setImmediate();
      assert.ok(
        pill().classList.contains("is-failed"),
        "failed optimisticUpdate must survive subsequent 10s get_settings poll with state=available",
      );
    } finally {
      app.teardown();
    }
  });
});
