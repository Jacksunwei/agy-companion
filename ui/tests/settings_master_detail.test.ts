import assert from "node:assert/strict";
import fs from "node:fs";
import { afterEach, beforeEach, describe, it } from "node:test";
import { formatCodexPlanLabel } from "../src/codex_settings.ts";
import {
  createSettingsHarness,
  loadActiveSnapshot,
  makeState,
} from "./helpers/fixtures.ts";
import { FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";
import type { SettingsSnapshot } from "../src/types.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

function buildRichSnapshot(): SettingsSnapshot {
  const base = loadActiveSnapshot();
  return {
    ...base,
    antigravity_subscription_state: "ready",
    antigravity_subscription: {
      tier_name: "Google AI Pro",
      email: "user@example.com",
      groups: [
        {
          display_name: "Gemini Models",
          buckets: [
            { window: "5h", remaining_fraction: 0.72, resets_at_ms: 1_760_005_000_000, disabled: false },
            { window: "weekly", remaining_fraction: 0.45, resets_at_ms: 1_760_200_000_000, disabled: false },
          ],
        },
        {
          display_name: "Claude and GPT models",
          buckets: [
            { window: "5h", remaining_fraction: 0.18, resets_at_ms: 1_760_005_000_000, disabled: false },
            { window: "weekly", remaining_fraction: 0.04, resets_at_ms: 1_760_200_000_000, disabled: false },
          ],
        },
      ],
    },
    codex_usage_limits: {
      five_hour: { used_percent: 84, resets_at: 1_760_005_000, observed_at_ms: 1_760_000_000_000 },
      weekly: { used_percent: 25, resets_at: 1_760_200_000, observed_at_ms: 1_760_000_000_000 },
    },
    ollama_balance: {
      snapshot: {
        included: null,
        purchased_balance_usd: null,
        session: { remaining_percent: 65, resets_at: null },
        weekly: { remaining_percent: 3, resets_at: null },
      },
      fetched_at_ms: 1_760_000_000_000,
      next_allowed_poll_at_ms: 1_760_060_000_000,
      last_error: null,
      last_attempt_at_ms: 1_760_000_000_000,
      refreshing: false,
    },
    openrouter_key_status: {
      label: "dev",
      limit_usd: 25,
      limit_remaining_usd: 18.4,
      limit_reset: "monthly",
      include_byok_in_limit: false,
      usage_usd: 6.6,
      usage_daily_usd: 1.2,
      usage_weekly_usd: 3.4,
      usage_monthly_usd: 6.6,
      byok_usage_usd: 0,
      byok_usage_daily_usd: 0,
      byok_usage_weekly_usd: 0,
      byok_usage_monthly_usd: 0,
      is_free_tier: false,
      rate_limit_requests: null,
      rate_limit_interval: null,
      free_model_daily_requests: null,
      fetched_at_ms: 1_760_000_000_000,
      next_allowed_poll_at_ms: 1_760_060_000_000,
      last_error: null,
    },
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        codex: {
          ...base.config.providers.codex,
          authenticated: true,
          plan_type: "plus",
          account_hint: "j***@example.com",
        },
        ollama: {
          ...base.config.providers.ollama,
          api_key_configured: true,
          api_key_hint: "ol-...1234",
          enabled_models: ["deepseek-v4.1-flash"],
        },
        ollama_local: {
          enabled: true,
          base_url: "http://127.0.0.1:11434",
          enabled_models: ["qwen3:8b"],
          timeout_secs: 300,
          num_ctx: null,
        },
        openrouter: {
          ...base.config.providers.openrouter,
          api_key_configured: true,
          api_key_hint: "sk-or-...9999",
          enabled_models: ["deepseek/deepseek-v4.1-flash"],
          zdr_only: true,
        },
        custom_endpoints: [
          {
            id: "deepseek",
            name: "DeepSeek Direct",
            base_url: "https://api.deepseek.com/v1",
            enabled: true,
            preset: "deepseek",
            enabled_models: ["deepseek-reasoner"],
            manual_models: [],
            timeout_secs: 600,
            api_key_configured: true,
            api_key_hint: "sk-...abcd",
          },
        ],
      },
    },
  };
}

describe("Settings Master -> Detail (Option C v3)", () => {
  it("renders Level-1 Master list with Antigravity, 5 built-in providers (unified Ollama), Custom Endpoints + Add, and General & Advanced inline toggle", () => {
    const { root, view, calls, tooltip } = createSettingsHarness(env);
    const snap = buildRichSnapshot();
    view.update(makeState({ snapshot: snap }));

    const master = root.querySelector('[data-settings-view="master"]')!;
    assert.equal(master.hidden, false);
    assert.equal(view.getActiveRoute().kind, "master");

    // Verify exact 5-section grouping & order: Antigravity -> Subscriptions -> Pay-as-you-go -> Custom Endpoints -> General & Advanced
    const kickers = master.querySelectorAll("h2.sec-kicker").map((h) => h.textContent);
    assert.deepEqual(kickers, [
      "Antigravity",
      "Subscriptions",
      "Pay-as-you-go",
      "Custom Endpoints",
      "General & Advanced",
    ]);
    const sectionRows = (title: string) => {
      const sec = master
        .querySelectorAll("section.master-sec")
        .find((s) => s.querySelector("h2.sec-kicker")?.textContent === title)!;
      return sec.querySelectorAll("[data-settings-row]").map((r) => r.getAttribute("data-settings-row"));
    };
    assert.deepEqual(sectionRows("Antigravity"), ["antigravity"]);
    assert.deepEqual(sectionRows("Subscriptions"), ["codex", "opencode-go", "ollama"]);
    assert.deepEqual(sectionRows("Pay-as-you-go"), ["gemini", "openrouter", "deepseek"]);
    assert.deepEqual(sectionRows("Custom Endpoints"), ["custom-add"]);
    assert.deepEqual(sectionRows("General & Advanced"), ["auto-check-updates", "advanced"]);

    assert.equal(master.querySelector('[data-settings-row="custom:deepseek"]'), null, "Promoted DeepSeek must not duplicate in Custom Endpoints");
    assert.equal(master.querySelector('[data-settings-row="advanced-plan"]'), null);
    assert.equal(master.querySelector('[data-settings-row="advanced-proxy"]'), null);
    assert.equal(master.querySelector('[data-settings-row="ollama-local"]'), null, "Ollama Local must be unified inside ollama row");

    // Promoted DeepSeek row shows clean model count without · Loopback
    const dsRow = master.querySelector('[data-settings-row="deepseek"]')!;
    assert.equal(dsRow.querySelector(".row-status-meta")?.textContent, "1 model");
    assert.equal(dsRow.textContent.includes("Loopback"), false);

    // Auto-migration: custom endpoint with preset: null & custom id on api.deepseek.com promotes to Pay-as-you-go -> DeepSeek,
    // and when a second deepseek.com endpoint exists, only the promoted one is excluded from Custom Endpoints.
    const migratedSnap: SettingsSnapshot = {
      ...snap,
      config: {
        ...snap.config,
        providers: {
          ...snap.config.providers,
          custom_endpoints: [
            {
              id: "my-ds",
              name: "My DeepSeek",
              base_url: "https://api.deepseek.com/v1",
              enabled: true,
              preset: null,
              enabled_models: ["deepseek-chat", "deepseek-reasoner"],
              manual_models: [],
              timeout_secs: 600,
              api_key_configured: true,
              api_key_hint: "sk-...1111",
            },
            {
              id: "my-ds-alt",
              name: "DeepSeek Backup",
              base_url: "https://api.deepseek.com/v1",
              enabled: true,
              preset: null,
              enabled_models: ["deepseek-chat"],
              manual_models: [],
              timeout_secs: 600,
              api_key_configured: true,
              api_key_hint: "sk-...2222",
            },
          ],
        },
      },
    };
    view.update(makeState({ snapshot: migratedSnap }));
    assert.equal(
      master.querySelector('[data-settings-row="deepseek"] .row-status-meta')?.textContent,
      "2 models",
    );
    assert.equal(master.querySelector('[data-settings-row="custom:my-ds"]'), null);
    assert.ok(master.querySelector('[data-settings-row="custom:my-ds-alt"]'));

    // Non-official base_url with id/preset "deepseek" must NOT be promoted (official deepseek.com host is decisive)
    const spoofedHostSnap: SettingsSnapshot = {
      ...snap,
      config: {
        ...snap.config,
        providers: {
          ...snap.config.providers,
          custom_endpoints: [
            {
              id: "deepseek",
              name: "My DeepSeek Proxy",
              base_url: "https://gateway.example.com/v1",
              enabled: true,
              preset: "deepseek",
              enabled_models: ["deepseek-chat"],
              manual_models: [],
              timeout_secs: 600,
              api_key_configured: true,
              api_key_hint: "sk-...3333",
            },
          ],
        },
      },
    };
    view.update(makeState({ snapshot: spoofedHostSnap }));
    assert.equal(
      master.querySelector('[data-settings-row="deepseek"] .row-status-meta')?.textContent,
      "Not set",
    );
    assert.ok(master.querySelector('[data-settings-row="custom:deepseek"]'));

    // Unconfigured DeepSeek shows "Not set", clicking opens pre-filled Add form, Cancel pops back to Master
    const withoutDeepSeek: SettingsSnapshot = {
      ...snap,
      config: {
        ...snap.config,
        providers: {
          ...snap.config.providers,
          custom_endpoints: [],
        },
      },
    };
    view.update(makeState({ snapshot: withoutDeepSeek }));
    assert.equal(
      master.querySelector('[data-settings-row="deepseek"] .row-status-meta')?.textContent,
      "Not set",
    );
    master.querySelector('[data-settings-row="deepseek"]')!.click();
    assert.equal(view.getActiveRoute().kind, "deepseek");
    assert.equal(master.hidden, true);
    // Unconfigured DeepSeek opens streamlined API-key-only setup (presets, Name, Base URL, and Advanced capabilities all hidden)
    const ceForm = root.querySelector(".ce-form");
    assert.ok(ceForm, "Clicking unconfigured DeepSeek opens streamlined setup form");
    assert.equal(ceForm.querySelector(".ce-presets-row")?.hidden ?? true, true);
    assert.ok(ceForm.textContent.includes("DeepSeek API key"));
    assert.equal(ceForm.querySelector("#ce-name")?.closest(".ce-field")?.hidden, true);
    assert.equal(ceForm.querySelector("#ce-url")?.closest(".ce-field")?.hidden, true);
    assert.equal(ceForm.querySelector("details")?.hidden, true);
    const cancelBtn = ceForm
      .querySelectorAll("button")
      .find((b) => b.textContent === "Cancel");
    assert.ok(cancelBtn);
    cancelBtn.click();
    view.update(makeState({ snapshot: withoutDeepSeek, customEndpointForm: null }));
    assert.equal(view.getActiveRoute().kind, "master");
    assert.equal(master.hidden, false);
    view.update(makeState({ snapshot: snap }));

    // Configured DeepSeek Edit mode also hides presets, Name, Base URL, and Advanced capabilities
    master.querySelector('[data-settings-row="deepseek"]')!.click();
    assert.equal(view.getActiveRoute().kind, "deepseek");
    const editBtn = root
      .querySelectorAll('[data-custom-endpoint-id="deepseek"] button')
      .find((b) => b.textContent === "Edit");
    assert.ok(editBtn, "Configured DeepSeek card should have an Edit button");
    editBtn.click();
    const dsEditForm = root.querySelector(".ce-form")!;
    assert.equal(dsEditForm.querySelector(".ce-presets-row")?.hidden ?? true, true);
    assert.equal(dsEditForm.querySelector("#ce-name")?.closest(".ce-field")?.hidden, true);
    assert.equal(dsEditForm.querySelector("#ce-url")?.closest(".ce-field")?.hidden, true);
    assert.equal(dsEditForm.querySelector("details")?.hidden, true);
    dsEditForm.querySelector("#ce-cancel-btn")!.click();
    root.querySelector('button[data-settings-back="true"]')!.click();

    // Ollama unified Level-1 status copy across Cloud & Local / Cloud / Local / Not set
    const ollamaMeta = () =>
      master.querySelector('[data-settings-row="ollama"] .row-status-meta')?.textContent;
    assert.equal(ollamaMeta(), "2 models (cloud & local)");
    view.update(
      makeState({
        snapshot: {
          ...snap,
          config: {
            ...snap.config,
            providers: {
              ...snap.config.providers,
              ollama_local: {
                enabled: false,
                base_url: "http://127.0.0.1:11434",
                enabled_models: [],
                timeout_secs: 300,
                num_ctx: null,
              },
            },
          },
        },
      }),
    );
    assert.equal(ollamaMeta(), "1 model (cloud)");
    view.update(
      makeState({
        snapshot: {
          ...snap,
          config: {
            ...snap.config,
            providers: {
              ...snap.config.providers,
              ollama: {
                ...snap.config.providers.ollama,
                api_key_configured: false,
                api_key_hint: null,
              },
              ollama_local: {
                enabled: true,
                base_url: "http://127.0.0.1:11434",
                enabled_models: ["qwen3:8b"],
                timeout_secs: 300,
                num_ctx: null,
              },
            },
          },
        },
      }),
    );
    assert.equal(ollamaMeta(), "1 model (local)");
    view.update(
      makeState({
        snapshot: {
          ...snap,
          config: {
            ...snap.config,
            providers: {
              ...snap.config.providers,
              ollama: {
                ...snap.config.providers.ollama,
                api_key_configured: false,
                api_key_hint: null,
              },
              ollama_local: {
                enabled: false,
                base_url: "http://127.0.0.1:11434",
                enabled_models: [],
                timeout_secs: 300,
                num_ctx: null,
              },
            },
          },
        },
      }),
    );
    assert.equal(ollamaMeta(), "Not set");

    // Inline Auto-check for updates toggle calls action without drilling into Detail
    const autoRow = master.querySelector('[data-settings-row="auto-check-updates"]')!;
    const sw = autoRow.querySelector('button[role="switch"]')!;
    assert.equal(sw.getAttribute("aria-checked"), "true");
    sw.click();
    assert.equal(calls.at(-1), "autoCheckUpdates:false");
    assert.equal(view.getActiveRoute().kind, "master");

    tooltip.destroy();
  });

  it("renders Level-1 quota micro-bars with neutral/amber(<=20%)/red(<=5%) thresholds and omits them on AI Studio & Custom Endpoints", () => {
    const { root, view, tooltip } = createSettingsHarness(env);
    const snap = buildRichSnapshot();
    view.update(
      makeState({
        snapshot: snap,
        openCodeGoConfigured: true,
        openCodeGoEnabled: true,
        openCodeGoUsage: {
          rolling: { status: "ok", percent: 40, resets_at: null },
          weekly: { status: "ok", percent: 82, resets_at: null },
          monthly: { status: "ok", percent: 96, resets_at: null },
        },
      }),
    );

    const getItems = (rowKey: string) => {
      const row = root.querySelector(`[data-settings-row="${rowKey}"]`)!;
      return row.querySelectorAll(".l1-q-item");
    };

    // Antigravity: 2 groups (4 micro-bars), 18% amber (is-warn), 4% red (is-danger)
    const agItems = getItems("antigravity");
    assert.equal(agItems.length, 4);
    assert.equal(agItems[0].classList.contains("is-warn"), false);
    assert.equal(agItems[0].classList.contains("is-danger"), false);
    assert.equal(agItems[2].classList.contains("is-warn"), true);
    assert.equal(agItems[3].classList.contains("is-danger"), true);

    // Shared Codex plan label normalizes prolite/pro_lite -> "Pro Lite"
    assert.equal(formatCodexPlanLabel("prolite"), "Pro Lite");
    assert.equal(formatCodexPlanLabel("pro_lite"), "Pro Lite");
    assert.equal(formatCodexPlanLabel("plus"), "Plus");
    assert.equal(formatCodexPlanLabel("enterprise"), "Enterprise");

    // Codex: 5h 16% (amber), Wk 75% (neutral)
    const codexItems = getItems("codex");
    assert.equal(codexItems.length, 2);
    assert.equal(codexItems[0].querySelector(".l1-q-lbl")?.textContent, "5h");
    assert.equal(codexItems[0].querySelector(".l1-q-val")?.textContent, "16%");
    assert.equal(codexItems[0].classList.contains("is-warn"), true);
    assert.equal(codexItems[1].classList.contains("is-warn"), false);

    // Ollama: Ses 65% (neutral), Wk 3% (red) + hover tooltipTitle
    const ollamaItems = getItems("ollama");
    assert.equal(ollamaItems.length, 2);
    assert.equal(ollamaItems[0].querySelector(".l1-q-val")?.textContent, "65%");
    assert.ok(ollamaItems[0].getAttribute("title"), "Ollama micro-bar should expose tooltipTitle");
    assert.equal(ollamaItems[1].classList.contains("is-danger"), true);

    // OpenRouter: Cap $18.40 / $25 + hover tooltipTitle
    const orItems = getItems("openrouter");
    assert.equal(orItems.length, 1);
    assert.equal(orItems[0].querySelector(".l1-q-lbl")?.textContent, "Cap");
    assert.equal(orItems[0].querySelector(".l1-q-val")?.textContent, "$18.40 / $25");
    assert.ok(orItems[0].getAttribute("title"), "OpenRouter micro-bar should expose tooltipTitle");

    // OpenCode Go: 5h 60% (neutral), Wk 18% (amber), Mo 4% (red)
    const ocItems = getItems("opencode-go");
    assert.equal(ocItems.length, 3);
    assert.equal(ocItems[0].classList.contains("is-warn"), false);
    assert.equal(ocItems[1].classList.contains("is-warn"), true);
    assert.equal(ocItems[2].classList.contains("is-danger"), true);

    // AI Studio & promoted DeepSeek must NOT render quota micro-bars
    assert.equal(getItems("gemini").length, 0);
    assert.equal(getItems("deepseek").length, 0);

    // Ollama: purchased credits show as "Extra" even when included balance is $0.00
    view.update(
      makeState({
        snapshot: {
          ...snap,
          ollama_balance: {
            snapshot: {
              included: {
                balance_usd: 0,
                allowance_usd: 20,
              },
              purchased_balance_usd: 12.5,
              session: null,
              weekly: null,
            },
            fetched_at_ms: 1_760_000_000_000,
            next_allowed_poll_at_ms: 1_760_060_000_000,
            last_error: null,
            last_attempt_at_ms: 1_760_000_000_000,
            refreshing: false,
          },
        },
      }),
    );
    const ollamaCreditItems = getItems("ollama");
    assert.equal(ollamaCreditItems.length, 2);
    assert.equal(ollamaCreditItems[0].querySelector(".l1-q-lbl")?.textContent, "Inc");
    assert.equal(ollamaCreditItems[0].querySelector(".l1-q-val")?.textContent, "$0.00 / $20");
    assert.equal(ollamaCreditItems[1].querySelector(".l1-q-lbl")?.textContent, "Extra");
    assert.equal(ollamaCreditItems[1].querySelector(".l1-q-val")?.textContent, "$12.50");

    tooltip.destroy();
  });

  it("supports drill-down, Back button, Escape, Alt+ArrowLeft, popToMaster, and auto-drill focus helpers", () => {
    const { root, view, tooltip } = createSettingsHarness(env);
    const snap = buildRichSnapshot();
    view.update(makeState({ snapshot: snap }));

    const backBtn = root.querySelector('button[data-settings-back="true"]')!;
    const master = root.querySelector('[data-settings-view="master"]')!;

    // Antigravity is a static, non-interactive Level-1 card (no chevron, no drill-down)
    const agCard = master.querySelector('[data-settings-row="antigravity"]')!;
    assert.equal(agCard.tagName, "DIV");
    assert.equal(agCard.classList.contains("is-static"), true);
    assert.equal(agCard.querySelector(".row-chev"), null);
    agCard.click();
    assert.equal(view.getActiveRoute().kind, "master");
    assert.equal(master.hidden, false);

    // Drill into each configurable built-in provider, promoted DeepSeek, custom add, and advanced view
    const targets: Array<[string, string, boolean]> = [
      ["gemini", "gemini", true],
      ["codex", "codex", true],
      ["ollama", "ollama", false],
      ["openrouter", "openrouter", true],
      ["opencode-go", "opencode-go", true],
      ["deepseek", "deepseek", true],
      ["custom-add", "custom-add", true],
      ["advanced", "advanced", false],
    ];
    for (const [rowKey, expectedKind, expectSingleProvider] of targets) {
      root.querySelector(`[data-settings-row="${rowKey}"]`)!.click();
      assert.equal(view.getActiveRoute().kind, expectedKind, `Click ${rowKey} -> ${expectedKind}`);
      assert.equal(master.hidden, true);
      assert.equal(
        view.providerStack.classList.contains("is-single-provider-detail"),
        expectSingleProvider,
        `is-single-provider-detail for ${rowKey}`,
      );
      if (expectedKind === "custom-add") {
        assert.equal(root.querySelector(".detail-hdr-title")?.textContent, "Add custom endpoint");
        assert.equal(root.querySelector(".ce-presets-row")?.hidden ?? true, true);
        assert.equal(root.querySelector("#ce-name")?.closest(".ce-field")?.hidden, false);
        assert.equal(root.querySelector("#ce-url")?.closest(".ce-field")?.hidden, false);
        assert.equal(root.querySelector(".ce-form details")?.hidden, false);
      }
      if (expectedKind === "advanced") {
        const updatesWrap = root.querySelector(".updates-ctrl-wrap");
        assert.equal(updatesWrap?.hidden, true, "Auto-check for updates must not duplicate inside Level-2 Advanced");
      }
      backBtn.click();
      assert.equal(view.getActiveRoute().kind, "master");
      assert.equal(master.hidden, false);
    }

    // Escape pops back to Master
    root.querySelector('[data-settings-row="codex"]')!.click();
    assert.equal(view.getActiveRoute().kind, "codex");
    assert.equal(view.handleEscape(), true);
    assert.equal(view.getActiveRoute().kind, "master");
    assert.equal(view.handleEscape(), false);

    // Alt+ArrowLeft pops back to Master
    root.querySelector('[data-settings-row="ollama"]')!.click();
    assert.equal(view.getActiveRoute().kind, "ollama");
    env.document.dispatchEvent(new FakeEvent("keydown", { key: "ArrowLeft", altKey: true }));
    assert.equal(view.getActiveRoute().kind, "master");

    // popToMaster (active Settings tab click) pops back to Master
    root.querySelector('[data-settings-row="openrouter"]')!.click();
    assert.equal(view.getActiveRoute().kind, "openrouter");
    view.popToMaster();
    assert.equal(view.getActiveRoute().kind, "master");

    // focus* helpers auto-drill into their target provider
    view.focusKeyInput();
    assert.equal(view.getActiveRoute().kind, "gemini");
    view.popToMaster();

    view.focusOllamaKeyInput();
    assert.equal(view.getActiveRoute().kind, "ollama");
    view.popToMaster();

    view.focusOpenRouterKeyInput();
    assert.equal(view.getActiveRoute().kind, "openrouter");

    tooltip.destroy();
  });

  it("renders DeepSeek account balance on Level 1 and Level 2 with USD/CNY formatting, danger tone, tooltips, stale error note, and hides when disconnected/disabled", () => {
    const { root, view, tooltip } = createSettingsHarness(env);
    const snap = buildRichSnapshot();
    const balanceSnap: SettingsSnapshot = {
      ...snap,
      deepseek_balance: {
        snapshot: {
          endpoint_id: "deepseek",
          is_available: true,
          balance_infos: [
            {
              currency: "USD",
              total_balance: 12.5,
              granted_balance: 2.5,
              topped_up_balance: 10.0,
            },
            {
              currency: "CNY",
              total_balance: 110,
              granted_balance: 10,
              topped_up_balance: 100,
            },
          ],
          fetched_at_ms: 1_760_000_000_000,
        },
        last_error: "HTTP 429 rate limited",
        fetched_at_ms: 1_760_000_000_000,
        last_attempt_at_ms: 1_760_000_000_000,
        refreshing: false,
      },
    };

    view.update(makeState({ snapshot: balanceSnap }));
    const dsRow = root.querySelector('[data-settings-row="deepseek"]')!;
    const dsItems = dsRow.querySelectorAll(".l1-q-item");
    assert.equal(dsItems.length, 2);
    assert.equal(dsItems[0].querySelector(".l1-q-lbl")?.textContent, "Balance");
    assert.ok(
      root.querySelector('[data-settings-row="deepseek"] .l1-quota-row.is-end'),
      "Barless Balance row should be right-aligned",
    );
    assert.equal(dsItems[0].querySelector(".l1-q-val")?.textContent, "$12.50");
    assert.equal(dsItems[1].querySelector(".l1-q-val")?.textContent, "\u00a5110.00");
    assert.equal(dsRow.querySelector(".l1-q-track"), null, "Balance telemetry must not render a fake progress bar");
    assert.equal(dsItems[0].classList.contains("is-danger"), false);
    const tip = dsItems[0].getAttribute("title") ?? "";
    assert.ok(tip.includes("Topped up") && tip.includes("Granted"), `Expected breakdown tooltip, got ${tip}`);

    // Level-2 DeepSeek Detail card renders compact Balance strip + stale error note
    dsRow.click();
    const balanceStrip = root.querySelector('[data-deepseek-balance="true"]')!;
    assert.equal(balanceStrip.hidden, false);
    assert.ok(balanceStrip.textContent.includes("Total"));
    assert.ok(balanceStrip.textContent.includes("Topped up"));
    assert.ok(balanceStrip.textContent.includes("Granted"));
    assert.ok(balanceStrip.textContent.includes("$12.50"));
    assert.ok(balanceStrip.textContent.includes("HTTP 429 rate limited"));
    root.querySelector('button[data-settings-back="true"]')!.click();

    // Unavailable balance renders red danger tone on Level 1
    view.update(
      makeState({
        snapshot: {
          ...balanceSnap,
          deepseek_balance: {
            ...balanceSnap.deepseek_balance!,
            snapshot: {
              ...balanceSnap.deepseek_balance!.snapshot!,
              is_available: false,
            },
          },
        },
      }),
    );
    assert.equal(dsRow.querySelectorAll(".l1-q-item")[0].classList.contains("is-danger"), true);

    // Disconnected sidecar hides Level-1 telemetry and Level-2 strip
    view.update(makeState({ sidecarStatus: "disconnected", snapshot: balanceSnap }));
    assert.equal(dsRow.querySelectorAll(".l1-q-item").length, 0);
    dsRow.click();
    assert.equal(root.querySelector('[data-deepseek-balance="true"]')?.hidden, true);
    root.querySelector('button[data-settings-back="true"]')!.click();

    // Disabled endpoint hides Level-1 balance telemetry
    view.update(
      makeState({
        snapshot: {
          ...balanceSnap,
          config: {
            ...balanceSnap.config,
            providers: {
              ...balanceSnap.config.providers,
              custom_endpoints: balanceSnap.config.providers.custom_endpoints!.map((e) => ({
                ...e,
                enabled: false,
              })),
            },
          },
        },
      }),
    );
    assert.equal(dsRow.querySelectorAll(".l1-q-item").length, 0);

    tooltip.destroy();
  });

  it("neutralizes .detail-sticky-hdr negative top margin and adds a top border when .banner-slot is non-empty in style.css", () => {
    const css = fs.readFileSync(new URL("../src/style.css", import.meta.url), "utf8");
    const baseMatch = css.match(/\.detail-sticky-hdr\s*\{([^}]*)\}/);
    assert.ok(baseMatch, "Expected base .detail-sticky-hdr rule in style.css");
    assert.match(baseMatch[1], /position:\s*sticky;/);
    assert.match(baseMatch[1], /top:\s*0;/);

    const bannerOverrideRe =
      /\.banner-slot:not\(:empty\)\s*~\s*\.settings-panel\s+\.detail-sticky-hdr\s*\{([^}]*)\}/;
    const overrideMatch = css.match(bannerOverrideRe);
    assert.ok(
      overrideMatch,
      "Expected .banner-slot:not(:empty) ~ .settings-panel .detail-sticky-hdr rule in style.css",
    );
    assert.match(overrideMatch[1], /margin-top:\s*0;/);
    assert.match(overrideMatch[1], /border-top:\s*1px\s+solid\s+var\(--line\);/);
    assert.doesNotMatch(
      overrideMatch[1],
      /(^|[;\s])margin\s*:/,
      "Override must only reset margin-top so responsive negative horizontal margins stay intact",
    );

    const wideContainerIdx = css.indexOf("@container companion (min-width: 601px)");
    const detailStickyInWideIdx = css.indexOf(".detail-sticky-hdr", wideContainerIdx);
    const overrideIdx = css.search(bannerOverrideRe);
    assert.ok(
      overrideIdx > detailStickyInWideIdx,
      "Banner override must appear after responsive @container .detail-sticky-hdr rules",
    );
  });
});
