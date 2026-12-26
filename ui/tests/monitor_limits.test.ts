import assert from "node:assert/strict";
import fs from "node:fs";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createTooltipController } from "../src/dom.ts";
import { buildMonitorLimitsCard, monitorLimitsSignature } from "../src/monitor_limits.ts";
import {
  buildMonitorView,
  computeMonitorSignature,
  createMonitorController,
} from "../src/monitor.ts";
import { createInitialAppState } from "../src/state.ts";
import type { AppState, SettingsSnapshot } from "../src/types.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";
import { loadActiveSnapshot, makeState } from "./helpers/fixtures.ts";

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

const FIXED_NOW = new Date("2026-12-16T12:00:00Z");
const FIXED_NOW_MS = FIXED_NOW.getTime();
const FUTURE_ISO = "2099-01-01T00:00:00Z";
const FUTURE_EPOCH_S = Math.floor(Date.parse(FUTURE_ISO) / 1000);

function baseSnapshot(overrides?: Partial<SettingsSnapshot>): SettingsSnapshot {
  const base = loadActiveSnapshot();
  return {
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        gemini: { ...base.config.providers.gemini, api_key_configured: false, enabled_models: [] },
        codex: { ...base.config.providers.codex, authenticated: false, enabled_models: [] },
        ollama: { ...base.config.providers.ollama, api_key_configured: false, enabled_models: [] },
        openrouter: {
          ...base.config.providers.openrouter,
          api_key_configured: false,
          enabled_models: [],
        },
      },
    },
    antigravity_subscription: null,
    codex_usage_limits: null,
    ollama_balance: null,
    ...overrides,
  };
}

function makeLimitsState(overrides: Partial<AppState> = {}): AppState {
  return makeState({
    ...createInitialAppState(),
    snapshot: baseSnapshot(),
    ...overrides,
  });
}

describe("Monitor Usage limits card", () => {
  it("returns null when no providers are enabled or have quota data, and suppresses configured providers with 0 enabled models", () => {
    const base = baseSnapshot();
    const suppressedState = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: false,
      openCodeGoUsage: {
        rolling: { status: "ok", percent: 25, resets_at: FUTURE_ISO },
      },
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: { ...base.config.providers.codex, authenticated: true, enabled_models: [] },
            ollama: {
              ...base.config.providers.ollama,
              api_key_configured: true,
              enabled_models: [],
            },
            openrouter: {
              ...base.config.providers.openrouter,
              api_key_configured: true,
              enabled_models: [],
            },
          },
        },
        openrouter_key_status: {
          label: null,
          limit_usd: 10,
          limit_remaining_usd: 8,
          limit_reset: "monthly",
          include_byok_in_limit: false,
          usage_usd: 2,
          usage_daily_usd: 0.5,
          usage_weekly_usd: 1.2,
          usage_monthly_usd: 2,
          byok_usage_usd: 0,
          byok_usage_daily_usd: 0,
          byok_usage_weekly_usd: 0,
          byok_usage_monthly_usd: 0,
          is_free_tier: false,
          rate_limit_requests: null,
          rate_limit_interval: null,
          free_model_daily_requests: null,
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_error: null,
        },
        codex_usage_limits: {
          five_hour: { used_percent: 10, resets_at: FUTURE_EPOCH_S, observed_at_ms: 1 },
          weekly: { used_percent: 20, resets_at: FUTURE_EPOCH_S, observed_at_ms: 1 },
        },
        ollama_balance: {
          snapshot: {
            included: { balance_usd: 30, allowance_usd: 60, period_until: FUTURE_ISO },
            purchased_balance_usd: 12.5,
            session: null,
            weekly: null,
            plan_tier: "pro",
          },
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_attempt_at_ms: 1,
          refreshing: false,
          last_error: null,
        },
      }),
    });
    assert.equal(buildMonitorLimitsCard(suppressedState, FIXED_NOW), null);

    // Enabled models without quota payloads: header-driven Codex stays hidden, while
    // poll-backed Ollama and OpenRouter keep their rows visible as "Unavailable".
    const emptyQuotaState = makeLimitsState({
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: {
              ...base.config.providers.codex,
              authenticated: true,
              enabled_models: ["gpt-6.2-sol"],
            },
            ollama: {
              ...base.config.providers.ollama,
              api_key_configured: true,
              enabled_models: ["kimi-k3.1-pro"],
            },
            openrouter: {
              ...base.config.providers.openrouter,
              api_key_configured: true,
              enabled_models: ["anthropic/claude-sonnet-4"],
            },
          },
        },
      }),
    });
    const emptyCard = buildMonitorLimitsCard(emptyQuotaState, FIXED_NOW) as unknown as FakeElement | null;
    assert.ok(emptyCard !== null);
    const emptyRows = emptyCard.querySelectorAll(".monitor-limit-row");
    assert.equal(emptyRows.length, 2);
    assert.equal(emptyRows[0].querySelector(".monitor-limit-label")?.textContent, "Ollama");
    assert.equal(emptyRows[0].querySelector(".monitor-limit-note")?.textContent, "Unavailable");
    assert.equal(emptyRows[1].querySelector(".monitor-limit-label")?.textContent, "OpenRouter");
    assert.equal(emptyRows[1].querySelector(".monitor-limit-note")?.textContent, "Unavailable");
  });

  it("renders uncapped OpenRouter spend cells (1d, 7d, 30d) when limit_usd is null", () => {
    const base = baseSnapshot();
    const state = makeLimitsState({
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            openrouter: {
              ...base.config.providers.openrouter,
              api_key_configured: true,
              enabled_models: ["anthropic/claude-sonnet-4"],
            },
          },
        },
        openrouter_key_status: {
          label: null,
          limit_usd: null,
          limit_remaining_usd: null,
          limit_reset: null,
          include_byok_in_limit: false,
          usage_usd: 12.34,
          usage_daily_usd: 0.25,
          usage_weekly_usd: 3.5,
          usage_monthly_usd: 12.34,
          byok_usage_usd: 0,
          byok_usage_daily_usd: 0,
          byok_usage_weekly_usd: 0,
          byok_usage_monthly_usd: 0,
          is_free_tier: false,
          rate_limit_requests: null,
          rate_limit_interval: null,
          free_model_daily_requests: null,
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_error: null,
        },
      }),
    });
    const cardEl = buildMonitorLimitsCard(state, FIXED_NOW) as unknown as FakeElement | null;
    assert.ok(cardEl !== null);
    const orCells = cardEl.querySelectorAll(".monitor-limit-cell");
    assert.deepEqual(
      orCells.map((c) => `${c.querySelector(".mlim-label")?.textContent}:${c.querySelector(".mlim-pct")?.textContent}`),
      ["1d:$0.25", "7d:$3.50", "30d:$12.34"],
    );
    assert.equal(cardEl.querySelectorAll(".mlim-track").length, 0);
  });

  it("renders Settings provider order, grouped Antigravity tree, aligned compact meter DOM, tones, and barless Top-up", () => {
    const base = baseSnapshot();
    const state = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsage: {
        rolling: { status: "ok", percent: 25, resets_at: "2026-12-16T17:00:00Z" },
        weekly: { status: "ok", percent: 40, resets_at: "2026-12-20T00:00:00Z" },
        monthly: { status: "ok", percent: 15, resets_at: "2027-01-01T00:00:00Z" },
      },
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: {
              ...base.config.providers.codex,
              authenticated: true,
              enabled_models: ["gpt-6.2-sol"],
            },
            ollama: {
              ...base.config.providers.ollama,
              api_key_configured: true,
              enabled_models: ["kimi-k3.1-pro"],
            },
            openrouter: {
              ...base.config.providers.openrouter,
              api_key_configured: true,
              enabled_models: ["anthropic/claude-sonnet-4"],
            },
          },
        },
        openrouter_key_status: {
          label: null,
          limit_usd: 10,
          limit_remaining_usd: 8,
          limit_reset: "monthly",
          include_byok_in_limit: false,
          usage_usd: 2,
          usage_daily_usd: 0.5,
          usage_weekly_usd: 1.2,
          usage_monthly_usd: 2,
          byok_usage_usd: 0,
          byok_usage_daily_usd: 0,
          byok_usage_weekly_usd: 0,
          byok_usage_monthly_usd: 0,
          is_free_tier: false,
          rate_limit_requests: null,
          rate_limit_interval: null,
          free_model_daily_requests: null,
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_error: null,
        },
        antigravity_subscription: {
          tier_name: "Google AI Pro",
          email: "user@example.com",
          groups: [
            {
              display_name: "Gemini Models",
              buckets: [
                {
                  window: "5h",
                  remaining_fraction: 0.97,
                  resets_at_ms: Date.parse("2026-12-16T17:00:00Z"),
                  disabled: false,
                },
                {
                  window: "weekly",
                  remaining_fraction: 0.15,
                  resets_at_ms: Date.parse("2026-12-22T00:00:00Z"),
                  disabled: false,
                },
              ],
            },
            {
              display_name: "Claude and GPT models",
              buckets: [
                {
                  window: "5h",
                  remaining_fraction: 1,
                  resets_at_ms: Date.parse("2026-12-16T17:00:00Z"),
                  disabled: false,
                },
              ],
            },
          ],
        },
        codex_usage_limits: {
          five_hour: { used_percent: 0, resets_at: FUTURE_EPOCH_S, observed_at_ms: 1 },
          weekly: { used_percent: 95, resets_at: FUTURE_EPOCH_S, observed_at_ms: 1 },
        },
        ollama_balance: {
          snapshot: {
            included: { balance_usd: 36.32, allowance_usd: 60, period_until: FUTURE_ISO },
            purchased_balance_usd: 12.5,
            session: null,
            weekly: null,
            plan_tier: "pro",
          },
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_attempt_at_ms: 1,
          refreshing: false,
          last_error: null,
        },
      }),
    });

    const cardEl = buildMonitorLimitsCard(state, FIXED_NOW) as unknown as FakeElement | null;
    assert.ok(cardEl !== null);
    assert.ok(cardEl.classList.contains("monitor-limits-card"));
    assert.equal(cardEl.querySelector(".sec-h .sec-t")?.textContent, "Usage limits");

    // Exact Settings order at top level: Antigravity group -> Codex -> Ollama -> OpenRouter -> OpenCode Go
    const list = cardEl.querySelector(".monitor-limits-list")!;
    assert.equal(list.children.length, 5);
    assert.ok(list.children[0].classList.contains("monitor-limit-group"));
    assert.equal(list.children[0].querySelector(".monitor-limit-group-hdr")?.textContent, "Antigravity");

    const agyRows = list.children[0].querySelectorAll(".monitor-limit-group-rows > .monitor-limit-row.is-subrow");
    assert.equal(agyRows.length, 2);
    assert.deepEqual(
      agyRows.map((r) => r.querySelector(".monitor-limit-label")?.textContent),
      ["Gemini", "Claude & GPT"],
    );
    assert.deepEqual(
      agyRows.map((r) => r.querySelector(".monitor-limit-label")?.title),
      ["Gemini", "Claude & GPT"],
    );
    assert.deepEqual(
      [list.children[1], list.children[2], list.children[3], list.children[4]].map(
        (r) => r.querySelector(".monitor-limit-label.is-provider")?.textContent,
      ),
      ["Codex", "Ollama", "OpenRouter", "OpenCode Go"],
    );

    // Zero legacy .codex-limit / .is-compact / .quota-bottom DOM in compact monitor card
    assert.equal(cardEl.querySelectorAll(".codex-limit").length, 0);
    assert.equal(cardEl.querySelectorAll(".is-compact").length, 0);
    assert.equal(cardEl.querySelectorAll(".quota-bottom").length, 0);

    const cells = cardEl.querySelectorAll(".monitor-limit-cell");
    assert.equal(cells.length, 12);

    // Gemini 5h (healthy) + Wk (15% -> .is-warn)
    const geminiCells = agyRows[0].querySelectorAll(".monitor-limit-cell");
    assert.equal(geminiCells[0].querySelector(".mlim-top .mlim-label")?.textContent, "5h");
    assert.equal(geminiCells[0].querySelector(".mlim-top .mlim-pct.num")?.textContent, "97%");
    assert.equal(geminiCells[0].querySelector(".mlim-track .mlim-fill")?.style.width, "97%");
    assert.equal(geminiCells[0].getAttribute("role"), "progressbar");
    assert.equal(geminiCells[0].getAttribute("tabindex"), "0");
    assert.equal(geminiCells[0].classList.contains("is-warn"), false);
    assert.equal(geminiCells[1].classList.contains("is-warn"), true);
    assert.equal(geminiCells[1].querySelector(".mlim-fill")?.classList.contains("is-warn"), true);
    assert.equal(geminiCells[1].querySelector(".mlim-pct")?.textContent, "15%");

    // Codex Wk (5% -> .is-danger)
    const codexCells = list.children[1].querySelectorAll(".monitor-limit-cell");
    assert.equal(codexCells[1].classList.contains("is-danger"), true);
    assert.equal(codexCells[1].querySelector(".mlim-fill")?.classList.contains("is-danger"), true);
    assert.equal(codexCells[1].querySelector(".mlim-pct")?.textContent, "5%");

    // Ollama Inc (61%) + barless Top-up ($12.50)
    const ollamaCells = list.children[2].querySelectorAll(".monitor-limit-cell");
    assert.equal(ollamaCells.length, 2);
    assert.equal(ollamaCells[0].querySelector(".mlim-label")?.textContent, "Inc");
    assert.equal(ollamaCells[0].querySelector(".mlim-pct")?.textContent, "61%");
    assert.ok(ollamaCells[0].querySelector(".mlim-track") !== null);
    assert.equal(ollamaCells[1].classList.contains("is-balance"), true);
    assert.equal(ollamaCells[1].querySelector(".mlim-label")?.textContent, "Top-up");
    assert.equal(ollamaCells[1].querySelector(".mlim-pct.num")?.textContent, "$12.50");
    assert.equal(ollamaCells[1].querySelector(".mlim-track"), null);
    assert.equal(ollamaCells[1].getAttribute("role"), null);
    assert.equal(ollamaCells[1].getAttribute("aria-label"), "Purchased credits balance");
    assert.equal(ollamaCells[1].getAttribute("tabindex"), "0");

    // OpenRouter capped row: 1d ($0.50) + Cap (80% with .mlim-track)
    const orCells = list.children[3].querySelectorAll(".monitor-limit-cell");
    assert.equal(orCells.length, 2);
    assert.equal(orCells[0].querySelector(".mlim-label")?.textContent, "1d");
    assert.equal(orCells[0].querySelector(".mlim-pct")?.textContent, "$0.50");
    assert.equal(orCells[0].querySelector(".mlim-track"), null);
    assert.equal(orCells[1].querySelector(".mlim-label")?.textContent, "Cap");
    assert.equal(orCells[1].querySelector(".mlim-pct")?.textContent, "80%");
    assert.equal(orCells[1].querySelector(".mlim-track .mlim-fill")?.style.width, "80%");

    // OpenCode Go 3-window percentages (75%, 60%, 85%)
    const ocgoCells = list.children[4].querySelectorAll(".monitor-limit-cell");
    assert.deepEqual(
      ocgoCells.map((c) => `${c.querySelector(".mlim-label")?.textContent}:${c.querySelector(".mlim-pct")?.textContent}`),
      ["5h:75%", "Wk:60%", "Mo:85%"],
    );

    // Hover & focus open #quota-popover with expected details
    env.document.body.append(cardEl);
    ollamaCells[1].focus();
    const pop = env.document.getElementById("quota-popover") as FakeElement | null;
    assert.ok(pop !== null && pop.classList.contains("visible"));
    assert.match(pop.textContent, /Purchased credits/);
    assert.match(pop.textContent, /\$12\.50/);
    ollamaCells[1].blur();
    assert.equal(pop.classList.contains("visible"), false);

    ocgoCells[0].dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(pop.classList.contains("visible"), true);
    assert.match(pop.textContent, /5-hour limit/);
    assert.match(pop.textContent, /75% left/);
    assert.match(pop.textContent, /25% used/);
    ocgoCells[0].dispatchEvent(new FakeEvent("mouseleave"));
    assert.equal(pop.classList.contains("visible"), false);
  });

  it("renders weekly-capped 5h as 0% .is-disabled with 'Blocked by weekly limit' popover and treats elapsed resets as 100%", () => {
    const base = baseSnapshot();
    const state = makeLimitsState({
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: {
              ...base.config.providers.codex,
              authenticated: true,
              enabled_models: ["gpt-6.2-sol"],
            },
          },
        },
        antigravity_subscription: {
          tier_name: "Google AI Pro",
          email: null,
          groups: [
            {
              display_name: "Gemini Models",
              buckets: [
                {
                  window: "5h",
                  remaining_fraction: 0.72,
                  resets_at_ms: Date.parse("2026-12-16T17:00:00Z"),
                  disabled: false,
                },
                {
                  window: "weekly",
                  remaining_fraction: 0,
                  resets_at_ms: Date.parse("2026-12-22T00:00:00Z"),
                  disabled: false,
                },
              ],
            },
          ],
        },
        codex_usage_limits: {
          // Elapsed 5h window resets to 100% remaining even if used_percent was 80
          five_hour: { used_percent: 80, resets_at: Math.floor(FIXED_NOW_MS / 1000) - 60, observed_at_ms: 1 },
          weekly: { used_percent: 100, resets_at: FUTURE_EPOCH_S, observed_at_ms: 1 },
        },
      }),
    });

    const card = buildMonitorLimitsCard(state, FIXED_NOW) as unknown as FakeElement;
    env.document.body.append(card);

    const rows = card.querySelectorAll(".monitor-limit-row");
    const agyCells = rows[0].querySelectorAll(".monitor-limit-cell");
    assert.equal(agyCells[0].classList.contains("is-disabled"), true);
    assert.equal(agyCells[0].querySelector(".mlim-pct")?.textContent, "0%");
    assert.equal(agyCells[1].classList.contains("is-danger"), true);
    assert.equal(agyCells[1].querySelector(".mlim-pct")?.textContent, "0%");

    agyCells[0].dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    assert.match(pop.textContent, /Blocked by weekly limit/);
    assert.match(pop.textContent, /Resets today/);
    agyCells[0].dispatchEvent(new FakeEvent("mouseleave"));

    const codexCells = rows[1].querySelectorAll(".monitor-limit-cell");
    assert.equal(codexCells[0].classList.contains("is-disabled"), true);
    assert.equal(codexCells[0].querySelector(".mlim-pct")?.textContent, "0%");
    codexCells[0].focus();
    assert.match(pop.textContent, /Blocked by weekly limit/);
    codexCells[0].blur();

    // Standalone Codex with only an elapsed 5h window shows 100%.
    const elapsedOnly = makeLimitsState({
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: {
              ...base.config.providers.codex,
              authenticated: true,
              enabled_models: ["gpt-6.2-sol"],
            },
          },
        },
        codex_usage_limits: {
          five_hour: { used_percent: 80, resets_at: Math.floor(FIXED_NOW_MS / 1000) - 60, observed_at_ms: 1 },
          weekly: null,
        },
      }),
    });
    const elapsedCard = buildMonitorLimitsCard(elapsedOnly, FIXED_NOW) as unknown as FakeElement;
    assert.equal(elapsedCard.querySelector(".mlim-pct")?.textContent, "100%");
  });

  it("renders OpenCode Go loading, error, and unavailable notes inside .monitor-limit-pills", () => {
    const loadingState = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsageLoading: true,
    });
    const loadingCard = buildMonitorLimitsCard(loadingState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(
      loadingCard.querySelector(".monitor-limit-pills > .monitor-limit-note")?.textContent,
      "Loading\u2026",
    );

    const errState = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsageError: "Quota fetch failed (503)",
    });
    const errCard = buildMonitorLimitsCard(errState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(
      errCard.querySelector(".monitor-limit-pills > .monitor-limit-note")?.textContent,
      "Quota fetch failed (503)",
    );

    const unavailState = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
    });
    const unavailCard = buildMonitorLimitsCard(unavailState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(
      unavailCard.querySelector(".monitor-limit-pills > .monitor-limit-note")?.textContent,
      "Unavailable",
    );

    // If cached usage exists alongside an error, tiles take priority over note in compact strip.
    const cachedWithErr = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsageError: "Transient timeout",
      openCodeGoUsage: { rolling: { status: "ok", percent: 30, resets_at: FUTURE_ISO } },
    });
    const cachedCard = buildMonitorLimitsCard(cachedWithErr, FIXED_NOW) as unknown as FakeElement;
    assert.equal(cachedCard.querySelectorAll(".monitor-limit-cell").length, 1);
    assert.equal(cachedCard.querySelector(".monitor-limit-note"), null);
  });

  it("updates monitorLimitsSignature and computeMonitorSignature across OpenCode Go, elapsed resets, localDayKey, and renders Usage limits when !telemetryConnected && !session", () => {
    const base = baseSnapshot();
    const stateA = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: false,
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            codex: { ...base.config.providers.codex, authenticated: true, enabled_models: ["gpt-6.2-sol"] },
            ollama: { ...base.config.providers.ollama, api_key_configured: true, enabled_models: ["kimi-k3.1-pro"] },
          },
        },
        antigravity_subscription: {
          tier_name: "Pro",
          email: null,
          groups: [
            {
              display_name: "Gemini Models",
              buckets: [
                { window: "5h", remaining_fraction: 0.5, resets_at_ms: FIXED_NOW_MS + 1_000, disabled: false },
              ],
            },
          ],
        },
        codex_usage_limits: {
          five_hour: { used_percent: 20, resets_at: Math.floor(FIXED_NOW_MS / 1000) + 10, observed_at_ms: 1 },
        },
        ollama_balance: {
          snapshot: {
            included: { balance_usd: 30, allowance_usd: 60, period_until: new Date(FIXED_NOW_MS + 20_000).toISOString() },
            purchased_balance_usd: null,
            session: null,
            weekly: null,
            plan_tier: "pro",
          },
          fetched_at_ms: 1,
          next_allowed_poll_at_ms: 0,
          last_attempt_at_ms: 1,
          refreshing: false,
          last_error: null,
        },
      }),
    });

    const stateEnabled = { ...stateA, openCodeGoEnabled: true, openCodeGoUsageLoading: true };
    const stateLoaded = {
      ...stateEnabled,
      openCodeGoUsageLoading: false,
      openCodeGoUsage: { rolling: { status: "ok", percent: 25, resets_at: FUTURE_ISO } },
    };

    const sigDisabled = JSON.stringify(monitorLimitsSignature(stateA, FIXED_NOW_MS));
    const sigEnabled = JSON.stringify(monitorLimitsSignature(stateEnabled, FIXED_NOW_MS));
    const sigLoaded = JSON.stringify(monitorLimitsSignature(stateLoaded, FIXED_NOW_MS));
    assert.notEqual(sigDisabled, sigEnabled);
    assert.notEqual(sigEnabled, sigLoaded);
    assert.notEqual(computeMonitorSignature(stateA), computeMonitorSignature(stateEnabled));
    assert.notEqual(computeMonitorSignature(stateEnabled), computeMonitorSignature(stateLoaded));

    // Elapsed reset timestamps flip signature even when raw payload is unchanged.
    const sigBeforeElapsed = JSON.stringify(monitorLimitsSignature(stateA, FIXED_NOW_MS));
    const sigAfterElapsed = JSON.stringify(monitorLimitsSignature(stateA, FIXED_NOW_MS + 30_000));
    assert.notEqual(sigBeforeElapsed, sigAfterElapsed);

    // Local calendar day roll flips signature even without elapsed resets.
    const dayTwo = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsage: { rolling: { status: "ok", percent: 10, resets_at: FUTURE_ISO } },
    });
    const localMidday = new Date(2026, 11, 16, 23, 55, 0).getTime();
    const nextLocalDay = new Date(2026, 11, 17, 0, 5, 0).getTime();
    assert.notEqual(
      JSON.stringify(monitorLimitsSignature(dayTwo, localMidday)),
      JSON.stringify(monitorLimitsSignature(dayTwo, nextLocalDay)),
    );

    // !telemetryConnected && !session branch still renders Usage limits card.
    const disconnectedEmpty = makeLimitsState({
      openCodeGoConfigured: true,
      openCodeGoEnabled: true,
      openCodeGoUsage: { rolling: { status: "ok", percent: 25, resets_at: FUTURE_ISO } },
      snapshot: baseSnapshot({
        ls_telemetry_active: false,
        launcher_integration: null,
        session_usage: null,
        stats: null,
      }),
    });
    const host = env.document.createElement("div");
    host.append(buildMonitorView(disconnectedEmpty) as unknown as FakeElement);
    assert.match(host.textContent, /Waiting for Antigravity to connect/);
    assert.match(host.textContent, /Usage limits/);
    assert.match(host.textContent, /OpenCode Go/);
    assert.match(host.textContent, /75%/);
  });

  it("createMonitorController defers repaint while #quota-popover is open or focus is inside panel (Tab + Escape), flushing only after both clear", () => {
    const panel = env.document.createElement("div") as unknown as HTMLElement;
    const fakePanel = panel as unknown as FakeElement;
    env.document.body.append(fakePanel);
    const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
    const ctrl = createMonitorController(panel, tooltip);

    const makeOcgoState = (rollingPct: number, weeklyPct: number) =>
      makeLimitsState({
        openCodeGoConfigured: true,
        openCodeGoEnabled: true,
        openCodeGoUsage: {
          rolling: { status: "ok", percent: rollingPct, resets_at: FUTURE_ISO },
          weekly: { status: "ok", percent: weeklyPct, resets_at: FUTURE_ISO },
        },
      });

    // Initial render: 80% / 90%
    ctrl.update(makeOcgoState(20, 10));
    const initialCells = fakePanel.querySelectorAll(".monitor-limit-cell");
    assert.equal(initialCells.length, 2);

    // 1) Hover opens #quota-popover -> background poll defers -> mouseleave flushes
    initialCells[0].dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover") as FakeElement | null;
    assert.ok(pop !== null && pop.classList.contains("visible"));

    ctrl.update(makeOcgoState(50, 10));
    assert.equal(fakePanel.querySelectorAll(".monitor-limit-cell")[0], initialCells[0]);
    assert.match(fakePanel.textContent, /80%/);
    assert.equal(pop.classList.contains("visible"), true);

    initialCells[0].dispatchEvent(new FakeEvent("mouseleave"));
    assert.equal(pop.classList.contains("visible"), false);
    const cellsAfterHover = fakePanel.querySelectorAll(".monitor-limit-cell");
    assert.notEqual(cellsAfterHover[0], initialCells[0]);
    assert.match(fakePanel.textContent, /50%/);

    // 2) Focus cell 0 -> update defers -> Tab to cell 1 keeps DOM & deferred update -> Escape closes popover while focus stays on cell 1 (still deferred) -> blur outside panel flushes
    cellsAfterHover[0].focus();
    assert.equal(env.document.activeElement, cellsAfterHover[0]);
    assert.equal(pop.classList.contains("visible"), true);

    ctrl.update(makeOcgoState(75, 40));
    assert.equal(fakePanel.querySelectorAll(".monitor-limit-cell")[0], cellsAfterHover[0]);
    assert.match(fakePanel.textContent, /50%/);

    // Tabbing from cell 0 to cell 1 moves focus inside panel; must NOT flush.
    cellsAfterHover[0].blur(cellsAfterHover[1]);
    cellsAfterHover[1].focus();
    assert.equal(env.document.activeElement, cellsAfterHover[1]);
    assert.equal(fakePanel.querySelectorAll(".monitor-limit-cell")[1], cellsAfterHover[1]);
    assert.match(fakePanel.textContent, /50%/);

    // Pressing Escape closes #quota-popover while focus remains on cell 1; must stay deferred!
    env.document.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
    assert.equal(pop.classList.contains("visible"), false);
    assert.equal(env.document.activeElement, cellsAfterHover[1]);
    assert.equal(fakePanel.querySelectorAll(".monitor-limit-cell")[1], cellsAfterHover[1]);
    assert.match(fakePanel.textContent, /50%/);

    // Blurring out of panel flushes the pending update (25% / 60%).
    cellsAfterHover[1].blur(null);
    assert.match(fakePanel.textContent, /25%/);
    assert.match(fakePanel.textContent, /60%/);

    // 3) destroy() cleans up listeners and skips subsequent updates.
    const cellsFinal = fakePanel.querySelectorAll(".monitor-limit-cell");
    cellsFinal[0].focus();
    ctrl.update(makeOcgoState(90, 90));
    ctrl.destroy();
    cellsFinal[0].blur(null);
    ctrl.update(makeOcgoState(95, 95));
    assert.match(fakePanel.textContent, /25%/);
    tooltip.destroy();
  });

  it("createMonitorController keeps pending update deferred when Tabbing from a tooltip anchor (.cdot / .cost-info-btn) to .monitor-limit-cell", () => {
    const panel = env.document.createElement("div") as unknown as HTMLElement;
    const fakePanel = panel as unknown as FakeElement;
    env.document.body.append(fakePanel);
    const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
    const ctrl = createMonitorController(panel, tooltip);

    const base = baseSnapshot({
      ls_telemetry_active: true,
      stats: {
        usage: {
          requests: 1,
          prompt_tokens: 100,
          cached_tokens: 0,
          output_tokens: 10,
          reasoning_tokens: 0,
          cache_hit_ratio: 0,
        },
        proxy_rss_bytes: null,
        max_context_tokens: 100_000,
        recent_calls: [
          {
            timestamp_ms: FIXED_NOW_MS,
            provider: "antigravity",
            source: "builtin",
            model: "gemini-2.5-pro",
            input_tokens: 100,
            cached_tokens: 0,
            output_tokens: 10,
            reasoning_tokens: 0,
            latency_ms: 100,
            cold_start: false,
            cache_break: false,
          },
        ],
        by_model: [],
      },
      session_usage: {
        scope: {
          conversation_id: "c-tab-race",
          root_conversation_id: "c-tab-race",
          is_subagent: false,
          conversation_count: 1,
        },
        totals: {
          requests: 1,
          input: 100,
          cached: 0,
          output: 10,
          reasoning: 0,
          cache_hit_ratio: 0,
        },
        by_model: [
          {
            provider: "antigravity",
            source: "builtin",
            model: "gemini-2.5-pro",
            requests: 1,
            input_tokens: 100,
            cached_tokens: 0,
            output_tokens: 10,
            reasoning_tokens: 0,
            total_latency_ms: 100,
          },
        ],
        generated_at_utc: "2026-12-16T12:00:00Z",
      },
    });

    const makeOcgoWithSession = (rollingPct: number) =>
      makeLimitsState({
        openCodeGoConfigured: true,
        openCodeGoEnabled: true,
        openCodeGoUsage: { rolling: { status: "ok", percent: rollingPct, resets_at: FUTURE_ISO } },
        snapshot: base,
      });

    ctrl.update(makeOcgoWithSession(20));
    const costInfoBtn = fakePanel.querySelector(".cost-info-btn")!;
    const cell0 = fakePanel.querySelector(".monitor-limit-cell")!;

    // Focus cost-info-btn (opens #model-tooltip) while a background poll update arrives.
    costInfoBtn.focus();
    assert.equal(tooltip.isOpenInside(panel), true);
    ctrl.update(makeOcgoWithSession(70));
    assert.match(fakePanel.textContent, /80%/);

    // Real-browser Tab sequence: blur(relatedTarget: cell0) fires before cell0.focus().
    costInfoBtn.blur(cell0);
    assert.equal(
      fakePanel.contains(cell0),
      true,
      "Must not wipe panel DOM during blur while focus moves to .monitor-limit-cell inside panel",
    );
    cell0.focus();
    assert.equal(env.document.activeElement, cell0);
    assert.match(fakePanel.textContent, /80%/);

    // Blurring outside panel flushes the deferred update (30%).
    cell0.blur(null);
    assert.match(fakePanel.textContent, /30%/);
    ctrl.destroy();
    tooltip.destroy();
  });

  it("enforces aligned 3-col grid, Antigravity tree guide, barless cell baseline, and responsive @container stacking in style.css", () => {
    const css = fs
      .readFileSync(new URL("../src/style.css", import.meta.url), "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "");

    const pillsMatch = /(?:^|\})\s*\.monitor-limit-pills\s*\{([^}]*)\}/.exec(css);
    assert.ok(pillsMatch, "Expected .monitor-limit-pills rule in style.css");
    assert.match(pillsMatch[1], /\bdisplay\s*:\s*grid\s*;/);
    assert.match(pillsMatch[1], /\bgrid-template-columns\s*:\s*repeat\(3,\s*minmax\(0,\s*1fr\)\)\s*;/);
    assert.match(css, /\.monitor-limit-pills:has\(>\s*:only-child\)\s*\{\s*grid-template-columns\s*:\s*1fr\s*;/);
    assert.match(css, /\.monitor-limit-pills:has\(>\s*:nth-child\(2\):last-child\)\s*\{\s*grid-template-columns\s*:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\)\s*;/);

    const noteMatch = /(?:^|\})\s*\.monitor-limit-pills\s*>\s*\.monitor-limit-note\s*\{([^}]*)\}/.exec(css);
    assert.ok(noteMatch, "Expected .monitor-limit-pills > .monitor-limit-note rule in style.css");
    assert.match(noteMatch[1], /\bgrid-column\s*:\s*1\s*\/\s*-1\s*;/);

    const guideMatch = /(?:^|\})\s*\.monitor-limit-group-rows::before\s*\{([^}]*)\}/.exec(css);
    assert.ok(guideMatch, "Expected .monitor-limit-group-rows::before vertical guide in style.css");
    assert.match(guideMatch[1], /\bwidth\s*:\s*2px\s*;/);

    const cellMatch = /(?:^|\})\s*\.monitor-limit-cell\s*\{([^}]*)\}/.exec(css);
    assert.ok(cellMatch, "Expected .monitor-limit-cell rule in style.css");
    assert.match(cellMatch[1], /\bjustify-content\s*:\s*flex-start\s*;/);
    assert.match(cellMatch[1], /\balign-self\s*:\s*stretch\s*;/);
    assert.match(cellMatch[1], /\boverflow\s*:\s*hidden\s*;/);

    const balanceMatch = /(?:^|\})\s*\.monitor-limit-cell\.is-balance\s*\{([^}]*)\}/.exec(css);
    assert.ok(balanceMatch, "Expected .monitor-limit-cell.is-balance rule in style.css");
    assert.match(balanceMatch[1], /\bgrid-column\s*:\s*span\s+2\s*;/);

    const containerIdx = css.indexOf("@container companion (max-width: 344px)");
    assert.ok(containerIdx >= 0, "Expected @container companion (max-width: 344px) breakpoint");
    const containerBlock = css.slice(containerIdx, containerIdx + 400);
    assert.match(containerBlock, /\.monitor-limit-row\s*\{[^}]*grid-template-columns\s*:\s*minmax\(0,\s*1fr\)\s*;/);
    assert.match(containerBlock, /\.monitor-limit-row\.is-subrow\s*\{[^}]*padding-left\s*:\s*10px\s*;/);

    assert.match(css, /@media\s*\(prefers-contrast:\s*more\)[\s\S]*\.monitor-limit-cell\s*\{/);
    assert.match(css, /@media\s*\(prefers-reduced-motion:\s*reduce\)[\s\S]*\.monitor-limit-cell\b/);
  });

  it("keeps Ollama row visible across loading, stale-on-error (.is-stale + popover), zero-tile ($0/$0), and ignores volatile poll timestamps in signature", () => {
    const base = baseSnapshot();
    const ollamaEnabledCfg = {
      ...base.config,
      providers: {
        ...base.config.providers,
        ollama: {
          ...base.config.providers.ollama,
          api_key_configured: true,
          enabled_models: ["kimi-k3.1-pro"],
        },
      },
    };

    // 1. Cold-start loading -> "Loading…"
    const loadingState = makeLimitsState({
      snapshot: baseSnapshot({
        config: ollamaEnabledCfg,
        ollama_balance: {
          snapshot: null,
          fetched_at_ms: null,
          next_allowed_poll_at_ms: 0,
          last_attempt_at_ms: null,
          refreshing: true,
          last_error: null,
        },
      }),
    });
    const loadingCard = buildMonitorLimitsCard(loadingState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(loadingCard.querySelector(".monitor-limit-label")?.textContent, "Ollama");
    assert.equal(loadingCard.querySelector(".monitor-limit-note")?.textContent, "Loading\u2026");

    // 2. Zero-tile ($0/$0) payload -> stays visible as "Unavailable" (or last_error)
    const zeroTileState = makeLimitsState({
      snapshot: baseSnapshot({
        config: ollamaEnabledCfg,
        ollama_balance: {
          snapshot: {
            included: { balance_usd: 0, allowance_usd: 0, period_until: FUTURE_ISO },
            purchased_balance_usd: 0,
            session: null,
            weekly: null,
            plan_tier: "free",
          },
          fetched_at_ms: FIXED_NOW_MS - 60_000,
          next_allowed_poll_at_ms: FIXED_NOW_MS + 60_000,
          last_attempt_at_ms: FIXED_NOW_MS - 60_000,
          refreshing: false,
          last_error: null,
        },
      }),
    });
    const zeroCard = buildMonitorLimitsCard(zeroTileState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(zeroCard.querySelector(".monitor-limit-label")?.textContent, "Ollama");
    assert.equal(zeroCard.querySelector(".monitor-limit-note")?.textContent, "Unavailable");

    // 3. Stale cached tiles + transient error -> .is-stale (distinct from .is-disabled) + popover detail
    const staleState = makeLimitsState({
      snapshot: baseSnapshot({
        config: ollamaEnabledCfg,
        ollama_balance: {
          snapshot: {
            included: { balance_usd: 15, allowance_usd: 20, period_until: FUTURE_ISO },
            purchased_balance_usd: 5,
            session: null,
            weekly: null,
            plan_tier: "pro",
          },
          fetched_at_ms: FIXED_NOW_MS - 5 * 60_000,
          next_allowed_poll_at_ms: FIXED_NOW_MS + 15_000,
          last_attempt_at_ms: FIXED_NOW_MS - 5_000,
          refreshing: false,
          last_error: "network timeout",
        },
      }),
    });
    const staleCard = buildMonitorLimitsCard(staleState, FIXED_NOW) as unknown as FakeElement;
    const staleCells = staleCard.querySelectorAll(".monitor-limit-cell");
    assert.equal(staleCells.length, 2);
    assert.equal(staleCells[0].classList.contains("is-stale"), true);
    assert.equal(staleCells[0].classList.contains("is-disabled"), false);
    assert.equal(staleCells[1].classList.contains("is-stale"), true);

    env.document.body.append(staleCard);
    staleCells[0].focus();
    const pop = env.document.getElementById("quota-popover") as FakeElement | null;
    assert.ok(pop !== null && pop.classList.contains("visible"));
    assert.match(pop.textContent, /Cached 5m ago \u00b7 network timeout/);
    staleCells[0].blur();

    // 4. Volatile timestamps (last_attempt_at_ms, next_allowed_poll_at_ms) do NOT change signature
    const staleTickState = makeLimitsState({
      snapshot: baseSnapshot({
        config: ollamaEnabledCfg,
        ollama_balance: {
          ...staleState.snapshot!.ollama_balance!,
          last_attempt_at_ms: FIXED_NOW_MS - 1_000,
          next_allowed_poll_at_ms: FIXED_NOW_MS + 30_000,
        },
      }),
    });
    assert.equal(
      JSON.stringify(monitorLimitsSignature(staleState, FIXED_NOW_MS)),
      JSON.stringify(monitorLimitsSignature(staleTickState, FIXED_NOW_MS)),
    );
  });

  it("renders OpenRouter stale tiles with .is-stale (distinct from .is-disabled) and popover detail", () => {
    const base = baseSnapshot();
    const state = makeLimitsState({
      snapshot: baseSnapshot({
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            openrouter: {
              ...base.config.providers.openrouter,
              api_key_configured: true,
              enabled_models: ["anthropic/claude-sonnet-4"],
            },
          },
        },
        openrouter_key_status: {
          label: null,
          limit_usd: 20,
          limit_remaining_usd: 15,
          limit_reset: "monthly",
          include_byok_in_limit: false,
          usage_usd: 5,
          usage_daily_usd: 1.5,
          usage_weekly_usd: 3,
          usage_monthly_usd: 5,
          byok_usage_usd: 0,
          byok_usage_daily_usd: 0,
          byok_usage_weekly_usd: 0,
          byok_usage_monthly_usd: 0,
          is_free_tier: false,
          rate_limit_requests: null,
          rate_limit_interval: null,
          free_model_daily_requests: null,
          fetched_at_ms: FIXED_NOW_MS - 3 * 60_000,
          next_allowed_poll_at_ms: FIXED_NOW_MS + 60_000,
          last_error: "503 upstream",
        },
      }),
    });
    const card = buildMonitorLimitsCard(state, FIXED_NOW) as unknown as FakeElement;
    const cells = card.querySelectorAll(".monitor-limit-cell");
    assert.equal(cells.length, 2);
    assert.equal(cells[0].classList.contains("is-stale"), true);
    assert.equal(cells[0].classList.contains("is-disabled"), false);
    assert.equal(cells[1].classList.contains("is-stale"), true);

    env.document.body.append(card);
    cells[0].focus();
    const pop = env.document.getElementById("quota-popover") as FakeElement | null;
    assert.ok(pop !== null && pop.classList.contains("visible"));
    assert.match(pop.textContent, /Cached 3m ago \u00b7 503 upstream/);
    cells[0].blur();

    // Volatile next_allowed_poll_at_ms ticks must not change monitorLimitsSignature
    const tickState = makeLimitsState({
      snapshot: baseSnapshot({
        ...state.snapshot!,
        openrouter_key_status: {
          ...state.snapshot!.openrouter_key_status!,
          next_allowed_poll_at_ms: FIXED_NOW_MS + 120_000,
        },
      }),
    });
    assert.equal(
      JSON.stringify(monitorLimitsSignature(state, FIXED_NOW_MS)),
      JSON.stringify(monitorLimitsSignature(tickState, FIXED_NOW_MS)),
    );
  });

  it("renders OpenCode Go Monitor row from snap.opencode_go_usage with .is-stale and popover detail on last_failed", () => {
    // 1. Cached usage + last_failed=true directly from SettingsSnapshot (no Settings card callback state)
    const staleState = makeLimitsState({
      openCodeGoConfigured: undefined,
      openCodeGoEnabled: undefined,
      openCodeGoUsage: undefined,
      openCodeGoUsageError: undefined,
      snapshot: baseSnapshot({
        opencode_go_usage: {
          usage: {
            rolling: { status: "ok", percent: 40, resets_at: FUTURE_ISO },
            weekly: { status: "ok", percent: 25, resets_at: FUTURE_ISO },
            monthly: { status: "ok", percent: 10, resets_at: FUTURE_ISO },
          },
          observed_at_utc: Math.floor((FIXED_NOW_MS - 4 * 60_000) / 1_000),
          stale: true,
          last_failed: true,
        },
      }),
    });
    const staleCard = buildMonitorLimitsCard(staleState, FIXED_NOW) as unknown as FakeElement;
    const cells = staleCard.querySelectorAll(".monitor-limit-cell");
    assert.equal(cells.length, 3);
    assert.equal(cells[0].classList.contains("is-stale"), true);
    assert.equal(cells[0].classList.contains("is-disabled"), false);

    env.document.body.append(staleCard);
    cells[0].focus();
    const pop = env.document.getElementById("quota-popover") as FakeElement | null;
    assert.ok(pop !== null && pop.classList.contains("visible"));
    assert.match(pop.textContent, /Cached 4m ago \u00b7 Usage unavailable/);
    cells[0].blur();

    // 2. last_failed=true with no cached usage -> visible row with error note
    const errOnlyState = makeLimitsState({
      openCodeGoConfigured: undefined,
      openCodeGoEnabled: undefined,
      openCodeGoUsage: undefined,
      openCodeGoUsageError: undefined,
      snapshot: baseSnapshot({
        opencode_go_usage: {
          usage: null,
          observed_at_utc: null,
          stale: true,
          last_failed: true,
        },
      }),
    });
    const errCard = buildMonitorLimitsCard(errOnlyState, FIXED_NOW) as unknown as FakeElement;
    assert.equal(errCard.querySelector(".monitor-limit-label")?.textContent, "OpenCode Go");
    assert.equal(errCard.querySelector(".monitor-limit-note")?.textContent, "Usage unavailable");
  });
});
