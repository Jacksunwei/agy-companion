import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { buildMonitorView } from "../src/monitor.ts";
import {
  estimateSessionSummary,
  formatModelLabel,
  formatProviderBadge,
  formatProviderFullName,
  getModelContextWindow,
  getModelListPrice,
  resetLiveOllamaLocalModels,
  setLiveOllamaLocalModels,
} from "../src/pricing.ts";
import { chooseInitialTab, hasConfiguredByomProvider } from "../src/state.ts";
import type { GetOllamaLocalModelsResult, SettingsSnapshot, UsageSummary } from "../src/types.ts";
import { buildUsageView } from "../src/usage.ts";
import { FakeElement, FakeEvent, installFakeDom } from "./fake_dom.ts";
import { loadActiveSnapshot, loadOfflineSnapshot, makeState } from "./helpers/fixtures.ts";

const activeBase = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);
const localModelsFixture = JSON.parse(
  readFileSync(new URL("./fixtures/ollama_local_models.json", import.meta.url), "utf8"),
) as GetOllamaLocalModelsResult;

function makeSnapshotResponse(overrides: {
  enabled: boolean;
  base_url?: string;
  enabled_models?: string[];
  num_ctx?: number | null;
}): Response {
  return Response.json({
    ...activeBase,
    config: {
      ...activeBase.config,
      providers: {
        ...activeBase.config.providers,
        ollama_local: {
          enabled: overrides.enabled,
          base_url: overrides.base_url ?? "http://127.0.0.1:11434",
          enabled_models: overrides.enabled_models ?? [],
          timeout_secs: 900,
          ...(overrides.num_ctx != null ? { num_ctx: overrides.num_ctx } : {}),
        },
      },
    },
  });
}

async function mountOllamaLocalPanel(
  t: TestContext,
  respond: (path: string, body: Record<string, unknown>) => Response | Promise<Response>,
) {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    resetLiveOllamaLocalModels();
    env.teardown();
  });

  const hostEvents = env.document.createElement("div");
  Object.assign(env.window, {
    location: new URL("https://example.test/?token=fake-sidecar-token"),
    addEventListener: hostEvents.addEventListener.bind(hostEvents),
  });
  const root = env.document.createElement("div");
  root.id = "app";
  env.document.body.append(root);

  const calls: Array<{ path: string; body: Record<string, unknown> }> = [];
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    const body =
      typeof init?.body === "string" ? (JSON.parse(init.body) as Record<string, unknown>) : {};
    calls.push({ path, body });
    if (path === "/_api/get_opencode_go") {
      return Response.json({
        api_key_configured: false,
        api_key_hint: null,
        enabled_models: [],
        supported_models: [],
      });
    }
    return respond(path, body);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  root.querySelector("#tab-settings")!.click();
  await setImmediate();

  const card = root.querySelector('[data-provider="ollama-local"]')!;
  assert.ok(card, "expected Ollama Local card inside Settings");
  return { env, root, card, calls };
}

describe("Ollama Local Aux Panel card, lazy discovery, validation, and $0.00 pricing", () => {
  test("stays dormant on Off, enables via switch, lazily discovers models, flags No tools, and saves URL/num_ctx/models", async (t) => {
    let localState = {
      enabled: false,
      base_url: "http://127.0.0.1:11434",
      enabled_models: [] as string[],
      num_ctx: null as number | null,
    };

    const { card, calls } = await mountOllamaLocalPanel(t, (path, body) => {
      if (path === "/_api/get_settings") {
        return makeSnapshotResponse(localState);
      }
      if (path === "/_api/save_settings") {
        const patch = (body.providers as { ollama_local?: Record<string, unknown> })?.ollama_local;
        if (patch) {
          if (typeof patch.enabled === "boolean") localState.enabled = patch.enabled;
          if (typeof patch.base_url === "string") localState.base_url = patch.base_url;
          if (Array.isArray(patch.enabled_models)) {
            localState.enabled_models = patch.enabled_models as string[];
          }
          if ("num_ctx" in patch) {
            localState.num_ctx = (patch.num_ctx as number | null) ?? null;
          }
        }
        return makeSnapshotResponse(localState);
      }
      if (path === "/_api/get_ollama_local_models") {
        return Response.json(localModelsFixture);
      }
      if (path === "/_api/test_connection") {
        return Response.json({ ok: true, message: "Connected · 2 models available" });
      }
      throw new Error(`Unexpected fetch path: ${path}`);
    });

    // 1. Default Off state: zero get_ollama_local_models calls on boot, form & chips hidden
    assert.equal(
      calls.filter((c) => c.path === "/_api/get_ollama_local_models").length,
      0,
      "must not poll local Ollama when disabled",
    );
    const toggle = card.querySelector("#ollama-local-enable-switch")!;
    assert.equal(toggle.getAttribute("aria-checked"), "false");
    assert.ok(card.textContent.includes("Off"));
    assert.equal(card.querySelector("form.olocal-form")!.hidden, true);

    // 2. Enable switch -> save_settings({ enabled: true }) -> lazy get_ollama_local_models({})
    toggle.click();
    await setImmediate();
    await setImmediate();

    assert.equal(toggle.getAttribute("aria-checked"), "true");
    assert.ok(card.textContent.includes("Connected \u00b7 2 models"));
    assert.equal(card.querySelector("form.olocal-form")!.hidden, false);
    assert.equal(
      calls.filter((c) => c.path === "/_api/get_ollama_local_models").length,
      1,
    );

    const chips = card.querySelectorAll(".m-chip");
    assert.equal(chips.length, 2);
    assert.equal(chips[0].dataset.modelId, "qwen3:8b");
    assert.equal(chips[0].textContent.includes("No tools"), false);
    assert.equal(chips[1].dataset.modelId, "llama3.2:latest");
    assert.equal(chips[1].textContent.includes("No tools"), true);

    // 3. Toggle qwen3:8b chip -> saves enabled_models
    chips[0].click();
    await setImmediate();
    assert.deepEqual(localState.enabled_models, ["qwen3:8b"]);
    assert.equal(card.querySelector('.m-chip[data-model-id="qwen3:8b"]')?.getAttribute("aria-checked"), "true");

    // 4. Client validation blocks remote http:// on submit and flags aria-invalid + focuses input
    const urlInput = card.querySelector("#ollama-local-base-url")!;
    const ctxInput = card.querySelector("#ollama-local-num-ctx")!;
    const saveBtn = card.querySelector('button[type="submit"]')!;
    const savesBeforeInvalid = calls.filter((c) => c.path === "/_api/save_settings").length;

    urlInput.value = "http://192.168.1.50:11434";
    urlInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    saveBtn.click();
    await setImmediate();

    assert.equal(urlInput.getAttribute("aria-invalid"), "true");
    assert.ok(card.querySelector("#ollama-local-feedback")!.textContent.includes("https://"));
    assert.equal(
      calls.filter((c) => c.path === "/_api/save_settings").length,
      savesBeforeInvalid,
      "invalid remote HTTP URL must not call save_settings",
    );

    // 5. Fixing to valid https:// + num_ctx clears aria-invalid, saves patch, and force-refreshes discovery
    urlInput.value = "https://gpu.lan.example:11434";
    urlInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.equal(urlInput.getAttribute("aria-invalid"), "false");

    ctxInput.value = "65536";
    ctxInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    saveBtn.click();
    await setImmediate();
    await setImmediate();

    assert.equal(localState.base_url, "https://gpu.lan.example:11434");
    assert.equal(localState.num_ctx, 65_536);
    const modelCalls = calls.filter((c) => c.path === "/_api/get_ollama_local_models");
    assert.equal(modelCalls.length, 2);
    assert.deepEqual(modelCalls[1].body, { force_refresh: true });

    // 6. Test button calls test_connection with provider "ollama_local"
    const testBtn = card.querySelectorAll(".prov-actions button").find((b) => b.textContent === "Test")!;
    testBtn.click();
    await setImmediate();
    await setImmediate();
    const testCalls = calls.filter((c) => c.path === "/_api/test_connection");
    assert.equal(testCalls.length, 1);
    assert.deepEqual(testCalls[0].body, { provider: "ollama_local" });
  });

  test("surfaces Offline state and Missing badge for saved models absent from Ollama", async (t) => {
    const localState = {
      enabled: true,
      base_url: "http://127.0.0.1:11434",
      enabled_models: ["deleted-model:7b"],
      num_ctx: null as number | null,
    };

    const { card } = await mountOllamaLocalPanel(t, (path) => {
      if (path === "/_api/get_settings") {
        return makeSnapshotResponse(localState);
      }
      if (path === "/_api/get_ollama_local_models") {
        return Response.json({
          reachable: false,
          models: [],
          cached: false,
          error: "Ollama Local unreachable — verify Ollama is running",
        });
      }
      throw new Error(`Unexpected fetch path: ${path}`);
    });
    await setImmediate();

    assert.ok(card.textContent.includes("Offline"));
    const chips = card.querySelectorAll(".m-chip");
    assert.equal(chips.length, 1);
    assert.equal(chips[0].dataset.modelId, "deleted-model:7b");
    assert.ok(chips[0].textContent.includes("Missing"));
  });

  test("prices Local Ollama at $0.00, decodes olocal-- slugs, renders Ollama Local badges, and keeps mixed sessions exact", () => {
    resetLiveOllamaLocalModels();
    setLiveOllamaLocalModels(localModelsFixture.models, null);

    // Routing slug decoding & $0.00 list price
    assert.deepEqual(getModelListPrice("olocal--qwen3~c8b"), {
      inputPerM: 0,
      cachedPerM: 0,
      outputPerM: 0,
      contextWindow: 40_960,
    });
    assert.equal(getModelContextWindow("olocal--qwen3~c8b"), 40_960);
    assert.equal(
      formatModelLabel("olocal--hf.co~sunsloth~sQwen3-8B-GGUF~cQ4_K_M", []),
      "hf.co/unsloth/qwen3-8b-gguf:q4_k_m",
    );
    assert.equal(
      formatModelLabel("olocal--qwen3~c8b", [], "qwen3:8b (Ollama Local)"),
      "qwen3:8b",
    );
    assert.equal(formatProviderBadge("ollama-local", "proxy"), "Ollama Local");
    assert.equal(formatProviderFullName("ollama-local", "proxy"), "Ollama Local");

    // Local-only configuration counts as configured BYOM provider -> lands on Monitor tab
    const offline = loadOfflineSnapshot();
    const localOnlySnap: SettingsSnapshot = {
      ...offline,
      config: {
        ...offline.config,
        providers: {
          ...offline.config.providers,
          ollama_local: {
            enabled: true,
            base_url: "http://127.0.0.1:11434",
            enabled_models: ["qwen3:8b"],
            timeout_secs: 900,
            num_ctx: null,
          },
        },
      },
    };
    assert.equal(hasConfiguredByomProvider(localOnlySnap), true);
    assert.equal(chooseInitialTab(localOnlySnap), "monitor");

    // Mixed Claude + Local Ollama session stays fully priced (zero unpriced degradation)
    const mixedCost = estimateSessionSummary([
      {
        provider: "ollama-local",
        source: "proxy",
        model: "qwen3:8b",
        requests: 2,
        input_tokens: 10_000,
        cached_tokens: 0,
        output_tokens: 500,
        reasoning_tokens: 100,
        total_latency_ms: 800,
      },
      {
        provider: "antigravity",
        source: "builtin",
        model: "claude-sonnet-4-5",
        requests: 1,
        input_tokens: 10_000,
        cached_tokens: 0,
        output_tokens: 1_000,
        reasoning_tokens: 0,
        total_latency_ms: 500,
      },
    ]);
    assert.equal(mixedCost.hasPricedModels, true);
    assert.equal(mixedCost.byModelKey.get("ollama-local:proxy:qwen3:8b")?.totalUsd, 0);
    assert.ok(mixedCost.totalUsd > 0);

    // Monitor & Usage views render "Ollama Local" badge and ≈ $0.00
    const env = installFakeDom();
    try {
      const base = loadActiveSnapshot();
      const localSnap: SettingsSnapshot = {
        ...base,
        stats: {
          usage: {
            requests: 1,
            prompt_tokens: 8_000,
            cached_tokens: 0,
            output_tokens: 400,
            reasoning_tokens: 50,
            cache_hit_ratio: 0,
          },
          proxy_rss_bytes: 25_000_000,
          max_context_tokens: null,
          recent_calls: [
            {
              timestamp_ms: 1_747_300_000_000,
              provider: "ollama-local",
              source: "proxy",
              model: "qwen3:8b",
              input_tokens: 8_000,
              cached_tokens: 0,
              output_tokens: 400,
              reasoning_tokens: 50,
              latency_ms: 300,
              cold_start: true,
              cache_break: false,
            },
          ],
          by_model: [
            {
              provider: "ollama-local",
              source: "proxy",
              model: "qwen3:8b",
              requests: 1,
              input_tokens: 8_000,
              cached_tokens: 0,
              output_tokens: 400,
              reasoning_tokens: 50,
              total_latency_ms: 300,
            },
          ],
        },
      };
      const monHost = env.document.createElement("div");
      monHost.append(buildMonitorView(makeState({ snapshot: localSnap })) as unknown as FakeElement);
      assert.equal(monHost.querySelector(".mon-model-hdr .tag")?.textContent, "Ollama Local");
      assert.equal(monHost.querySelector(".mon-model-name")?.textContent, "qwen3:8b");
      assert.equal(monHost.querySelector(".hero-sub")?.textContent, "of 41K");
      assert.equal(monHost.querySelector(".cost-foot-val")?.textContent, "\u2248 $0.00");

      const usageSummary: UsageSummary = {
        range: "7d",
        since_utc: "2026-05-09T00:00:00Z",
        totals: {
          label: "",
          requests: 1,
          input_tokens: 8_000,
          cached_tokens: 0,
          output_tokens: 400,
          reasoning_tokens: 50,
        },
        buckets: [],
        by_model: [
          {
            key: "qwen3:8b",
            provider: "ollama-local",
            source: "proxy",
            model_display_name: null,
            project_display_name: null,
            model_count: null,
            requests: 1,
            input_tokens: 8_000,
            cached_tokens: 0,
            output_tokens: 400,
            reasoning_tokens: 50,
            avg_latency_ms: 300,
          },
        ],
        by_provider: [
          {
            key: "ollama-local",
            provider: "ollama-local",
            source: null,
            model_display_name: null,
            project_display_name: null,
            model_count: 1,
            requests: 1,
            input_tokens: 8_000,
            cached_tokens: 0,
            output_tokens: 400,
            reasoning_tokens: 50,
            avg_latency_ms: 300,
          },
        ],
        by_project: [],
        by_project_models: [],
      };
      const usageHost = env.document.createElement("div");
      usageHost.append(
        buildUsageView(
          makeState({ snapshot: localSnap, usageSummary, usageGroup: "provider" }),
          {
            onSelectRange: () => {},
            onSelectUnit: () => {},
            onSelectGroup: () => {},
          },
        ) as unknown as FakeElement,
      );
      assert.ok(usageHost.textContent.includes("Ollama Local"));
    } finally {
      resetLiveOllamaLocalModels();
      env.teardown();
    }
  });
});
