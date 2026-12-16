import assert from "node:assert/strict";
import { test } from "node:test";
import { installFakeDom, type FakeNode } from "./fake_dom.ts";
import { buildMonitorLimitsCard, monitorLimitsSignature } from "../src/monitor_limits.ts";
import { buildMonitorView, computeMonitorSignature } from "../src/monitor.ts";
import { createInitialAppState } from "../src/state.ts";
import type { AppState, SettingsSnapshot } from "../src/types.ts";

function baseSnapshot(overrides?: Partial<SettingsSnapshot>): SettingsSnapshot {
  return {
    config: {
      schema_version: 1,
      proxy: { host: "127.0.0.1", port: 24141 },
      providers: {
        gemini: {
          base_url: "https://generativelanguage.googleapis.com",
          default_model: "gemini-4-hydrogen",
          enabled_models: [],
          timeout_secs: 900,
          api_key_configured: false,
          api_key_hint: null,
        },
        codex: {
          base_url: "https://chatgpt.com/backend-api/codex",
          default_model: "gpt-6.2-sol",
          enabled_models: [],
          timeout_secs: 900,
          authenticated: false,
          account_hint: null,
          plan_type: null,
          expires_at_ms: null,
        },
        ollama: {
          base_url: "https://ollama.com",
          default_model: "kimi-k3.1-pro",
          enabled_models: [],
          timeout_secs: 900,
          api_key_configured: false,
          api_key_hint: null,
        },
        openrouter: {
          base_url: "https://openrouter.ai/api/v1",
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          timeout_secs: 900,
          zdr_only: false,
        },
      },
      launcher_auto_start: null,
    },
    binary_version: "0.4.5",
    proxy: { reachable: true, status: "ok", version: "0.4.5", protocol_version: 1, error: null },
    version_skew: false,
    stats: null,
    session_usage: {
      totals: {
        requests: 0,
        input: 0,
        cached: 0,
        output: 0,
        reasoning: 0,
        cache_hit_ratio: 0,
      },
      by_model: [],
      generated_at_utc: "2026-12-16T00:00:00Z",
    },
    launcher_integration: null,
    supported_models: [],
    supported_codex_models: [],
    supported_ollama_models: [],
    codex_login_pending: false,
    antigravity_subscription: null,
    platform: "windows",
    account_plan: { mode: "auto", resolved: "personal" },
    proxy_rss_bytes: null,
    ls_telemetry_active: true,
    reopen_pending: false,
    ls_catalog_refreshed: false,
    last_catalog_refresh_at_ms: null,
    ...overrides,
  };
}

function collectText(node: FakeNode): string {
  const parts: string[] = [];
  if (node.textContent) parts.push(node.textContent);
  for (const child of node.children) {
    parts.push(collectText(child));
  }
  return parts.join(" ");
}

test("buildMonitorLimitsCard returns null when no provider has limits", () => {
  installFakeDom();
  const state: AppState = {
    ...createInitialAppState(),
    snapshot: baseSnapshot(),
  };
  assert.equal(buildMonitorLimitsCard(state, new Date("2026-12-16T00:00:00Z")), null);
});

test("buildMonitorLimitsCard renders Antigravity and OpenCode Go 5h/weekly/monthly windows", () => {
  installFakeDom();
  const now = new Date("2026-12-16T00:00:00Z");
  const state: AppState = {
    ...createInitialAppState(),
    openCodeGoConfigured: true,
    openCodeGoUsage: {
      rolling: { status: "ok", percent: 25, resets_at: "2026-12-16T04:00:00Z" },
      weekly: { status: "ok", percent: 40, resets_at: "2026-12-20T00:00:00Z" },
      monthly: { status: "ok", percent: 15, resets_at: "2027-01-01T00:00:00Z" },
    },
    snapshot: baseSnapshot({
      antigravity_subscription: {
        tier_name: "Google AI Pro",
        email: "user@example.com",
        groups: [
          {
            display_name: "Gemini 4 Neon & Carbon",
            buckets: [
              {
                window: "5h",
                remaining_fraction: 0.8,
                resets_at_ms: Date.parse("2026-12-16T05:00:00Z"),
                disabled: false,
              },
              {
                window: "weekly",
                remaining_fraction: 0.9,
                resets_at_ms: Date.parse("2026-12-22T00:00:00Z"),
                disabled: false,
              },
            ],
          },
        ],
      },
    }),
  };

  const card = buildMonitorLimitsCard(state, now) as unknown as FakeNode | null;
  assert.ok(card !== null);
  const text = collectText(card);
  assert.match(text, /Usage limits/);
  assert.match(text, /Antigravity/);
  assert.match(text, /Gemini 4 Neon & Carbon/);
  assert.match(text, /OpenCode Go/);
  assert.match(text, /5h limit/);
  assert.match(text, /Weekly limit/);
  assert.match(text, /Monthly limit/);
  assert.match(text, /75%/);
  assert.match(text, /60%/);
  assert.match(text, /85%/);

  // Also appears in buildMonitorView even when idle ("No calls yet").
  const view = buildMonitorView(state) as unknown as FakeNode;
  assert.match(collectText(view), /Usage limits/);
  assert.match(collectText(view), /OpenCode Go/);
});

test("monitorLimitsSignature and computeMonitorSignature change when OpenCode Go usage updates", () => {
  const stateA: AppState = {
    ...createInitialAppState(),
    openCodeGoConfigured: true,
    openCodeGoUsageLoading: true,
    snapshot: baseSnapshot(),
  };
  const stateB: AppState = {
    ...stateA,
    openCodeGoUsageLoading: false,
    openCodeGoUsage: {
      rolling: { status: "ok", percent: 10, resets_at: "2026-12-16T04:00:00Z" },
      weekly: { status: "ok", percent: 20, resets_at: "2026-12-20T00:00:00Z" },
      monthly: { status: "ok", percent: 5, resets_at: "2027-01-01T00:00:00Z" },
    },
  };

  assert.notEqual(
    JSON.stringify(monitorLimitsSignature(stateA, Date.parse("2026-12-16T00:00:00Z"))),
    JSON.stringify(monitorLimitsSignature(stateB, Date.parse("2026-12-16T00:00:00Z"))),
  );
  assert.notEqual(computeMonitorSignature(stateA), computeMonitorSignature(stateB));
});
