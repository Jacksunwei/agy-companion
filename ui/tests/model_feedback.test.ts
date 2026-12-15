import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const base = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

type Provider = "gemini" | "codex" | "ollama";

function snapshot(provider: Provider, enabledModels?: string[]): Response {
  const current = base.config.providers[provider];
  const configured = {
    ...current,
    enabled_models: enabledModels ?? current.enabled_models,
    ...(provider === "codex" ? { authenticated: true } : {}),
    ...(provider === "ollama" ? { api_key_configured: true } : {}),
  };
  return Response.json({
    ...base,
    config: {
      ...base.config,
      providers: { ...base.config.providers, [provider]: configured },
    },
  });
}

async function mountProviderPanel(t: TestContext, provider: Provider) {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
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

  const saves: Array<Record<string, unknown>> = [];
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_settings") return snapshot(provider);
    assert.equal(path, "/_api/save_settings");
    const body = JSON.parse(String(init?.body ?? "{}"));
    saves.push(body);
    return snapshot(provider, body.providers[provider].enabled_models);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  root.querySelector("#tab-settings")!.click();
  return { env, card: root.querySelector(`[data-provider="${provider}"]`)!, saves };
}

for (const [provider, chipIndex] of [
  ["gemini", 3],
  ["codex", 2],
  ["ollama", 2],
] as const) {
  test(`${provider} model-save success feedback replaces the count and auto-dismisses`, async (t) => {
    const { env, card, saves } = await mountProviderPanel(t, provider);
    card.querySelectorAll(".m-chip")[chipIndex].click();
    await setImmediate();
    await setImmediate();

    assert.equal(saves.length, 1);
    const count = card.querySelector(".sec-count")!;
    assert.match(count.textContent, /^Saved · \d+ models? enabled$/, "save feedback replaces the count");
    assert.equal(count.getAttribute("role"), "status", "inline feedback remains announced");
    assert.equal(count.classList.contains("ok"), true, "save feedback uses the success color");
    assert.equal(
      card.querySelectorAll(".status-line.ok").some((node) => !node.hidden),
      false,
      "success feedback does not add a status row",
    );

    env.flushTimers();
    await setImmediate();
    assert.match(count.textContent, /^\d+ enabled$/, "the count returns after the dismissal timer");
    assert.equal(count.classList.contains("ok"), false, "the restored count uses its normal color");
  });
}

test("OpenRouter search tray + provider_actions normalize deepseek/deepseek-v4.1-flash-1214 to canonical deepseek-v4.1-flash", async (t) => {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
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

  let enabled = ["anthropic/claude-opus-5.5"];
  const saves: string[][] = [];
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_opencode_go") {
      return Response.json({ api_key_configured: false, api_key_hint: null, enabled_models: [], supported_models: [] });
    }
    if (path === "/_api/get_openrouter_key") {
      return Response.json({ configured: true, key_status: null, stale: false, last_error: null });
    }
    if (path === "/_api/get_openrouter_models") {
      return Response.json({
        models: [
          {
            id: "deepseek/deepseek-v4.1-flash-1214",
            name: "DeepSeek V4.1 Flash",
            context_length: 1_048_576,
            max_output_tokens: 65_536,
            pricing: { prompt: 0.0000001, completion: 0.0000004, input_cache_read: 0.000000002 },
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            supports_structured_outputs: true,
            coding_ready: true,
            coding_filter_reasons: [],
            zdr_supported: true,
            zdr_strict: false,
          },
          {
            id: "deepseek/deepseek-v4.1-flash:tee",
            name: "DeepSeek V4.1 Flash (TEE)",
            context_length: 1_048_576,
            max_output_tokens: 65_536,
            pricing: { prompt: 0.0000003, completion: 0.0000012, input_cache_read: 0.00000003 },
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            supports_structured_outputs: true,
            coding_ready: true,
            coding_filter_reasons: [],
            zdr_supported: true,
            zdr_strict: true,
          },
        ],
        total_count: 2,
        coding_ready_count: 2,
        zdr_fetched: true,
        zdr_error: null,
        cached: false,
        fetched_at_ms: 1_765_000_000_000,
        curated_models: [],
      });
    }
    if (path === "/_api/save_settings") {
      const body = JSON.parse(String(init?.body ?? "{}"));
      enabled = body.providers.openrouter.enabled_models;
      saves.push(enabled);
    }
    return Response.json({
      ...base,
      config: {
        ...base.config,
        providers: {
          ...base.config.providers,
          openrouter: {
            base_url: "https://openrouter.ai/api/v1",
            api_key_configured: true,
            api_key_hint: "sk-o...abcd",
            enabled_models: enabled,
            timeout_secs: 900,
            zdr_only: false,
          },
        },
      },
    });
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  await setImmediate();
  root.querySelector("#tab-settings")!.click();

  const card = root.querySelector('[data-provider="openrouter"]')!;
  const searchInp = card.querySelector("#or-inline-search")!;
  searchInp.focus();
  const rows = card.querySelectorAll(".or-row");
  rows.find((r) => r.dataset.modelId === "deepseek/deepseek-v4.1-flash-1214")!
    .querySelector("button")!.click();
  await setImmediate();
  await setImmediate();

  assert.deepEqual(saves[0], ["anthropic/claude-opus-5.5", "deepseek-v4.1-flash"]);
  assert.equal(card.querySelectorAll('.m-chip[data-model-id="deepseek-v4.1-flash"]').length, 1);
  assert.equal(card.querySelector('.m-chip[data-model-id="deepseek/deepseek-v4.1-flash-1214"]'), null);

  // :tee variant stays an independent custom chip
  searchInp.dispatchEvent(new FakeEvent("keydown", { key: "ArrowDown" }));
  searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
  await setImmediate();
  await setImmediate();
  assert.deepEqual(saves[1], [
    "anthropic/claude-opus-5.5",
    "deepseek-v4.1-flash",
    "deepseek/deepseek-v4.1-flash:tee",
  ]);
});
