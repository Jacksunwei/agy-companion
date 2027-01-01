import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import {
  BASE_URL_HINT_DEFAULT,
  decodeCustomEndpointPresets,
  decodeCustomEndpoints,
  deriveCustomEndpointId,
  isReservedCustomEndpointName,
  parseDiscoverCustomModelsResult,
  parseTestCustomEndpointResult,
  validateCustomEndpointNameClient,
  validateCustomEndpointUrlClient,
  validateCustomModelIdClient,
} from "../src/custom_endpoints_decoders.ts";
import { resetLiveCustomEndpointsMeta } from "../src/pricing.ts";
import { chooseInitialTab, hasConfiguredByomProvider } from "../src/state.ts";
import type {
  CustomEndpointPresetDto,
  RedactedCustomEndpointConfig,
  SettingsSnapshot,
} from "../src/types.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";
import { loadOfflineSnapshot } from "./helpers/fixtures.ts";

const activeBase = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

const DEEPSEEK_PRESET: CustomEndpointPresetDto = {
  id: "deepseek",
  name: "DeepSeek",
  default_base_url: "https://api.deepseek.com/v1",
  key_portal_url: "https://platform.deepseek.com/api_keys",
  key_portal_display: "platform.deepseek.com/api_keys",
  default_capabilities: {
    reasoning_text_echo_field: "reasoning_content",
    reasoning_request_format: "open_ai_effort",
    max_tokens_field: "max_tokens",
    send_stream_options_include_usage: true,
    repair_stringified_tool_args: true,
  },
};

function makeSnapshotWithEndpoints(
  endpoints: RedactedCustomEndpointConfig[],
  opts: { presets?: CustomEndpointPresetDto[]; base?: typeof activeBase } = {},
): Response {
  const base = opts.base ?? activeBase;
  return Response.json({
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        custom_endpoints: endpoints,
      },
    },
    ...(opts.presets ? { custom_endpoint_presets: opts.presets } : { custom_endpoint_presets: [DEEPSEEK_PRESET] }),
  });
}

async function mountCustomEndpointsPanel(
  t: TestContext,
  respond: (path: string, body: Record<string, unknown>) => Response | Promise<Response>,
) {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    resetLiveCustomEndpointsMeta();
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

  const section = root.querySelector('[data-section="custom-endpoints"]')!;
  assert.ok(section, "expected custom-endpoints section inside Settings");
  return { env, root, section, calls };
}

describe("custom_endpoints_decoders pure validators & parsers", () => {
  test("deriveCustomEndpointId enforces [a-z0-9-], zero '--', no -2/-3 suffix, and rejects non-ASCII", () => {
    assert.equal(deriveCustomEndpointId("DeepSeek"), "deepseek");
    assert.equal(deriveCustomEndpointId("My--vLLM  Gateway!!"), "my-vllm-gateway");
    assert.equal(deriveCustomEndpointId("中文网关"), null);
    assert.equal(deriveCustomEndpointId(""), null);
    const longId = deriveCustomEndpointId("a".repeat(40));
    assert.ok(longId !== null && longId.length === 32);
    assert.equal(longId, "a".repeat(32));

    assert.equal(isReservedCustomEndpointName("AI Studio"), true);
    assert.equal(isReservedCustomEndpointName("ollama  local"), true);
    assert.equal(isReservedCustomEndpointName("DeepSeek"), false);

    const existing = [{ id: "deepseek", name: "DeepSeek" }];
    assert.equal(validateCustomEndpointNameClient("deepseek", existing).ok, false);
    assert.equal(validateCustomEndpointNameClient("DeepSeek!", existing).ok, false);
    assert.equal(validateCustomEndpointNameClient("OpenRouter", existing).ok, false);
    assert.equal(validateCustomEndpointNameClient("本地网关", existing).ok, false);
    assert.deepEqual(validateCustomEndpointNameClient("Local Gateway", existing), {
      ok: true,
      name: "Local Gateway",
      id: "local-gateway",
    });
  });

  test("validateCustomEndpointUrlClient enforces S3 bounds and smart /v1 vs /v3 /v4 preservation", () => {
    assert.equal(validateCustomEndpointUrlClient("").message, BASE_URL_HINT_DEFAULT);
    assert.equal(validateCustomEndpointUrlClient("http://api.deepseek.com").valid, false);
    assert.equal(validateCustomEndpointUrlClient("http://[::1]:4000").valid, false);
    assert.equal(validateCustomEndpointUrlClient("https://user:pass@api.deepseek.com").valid, false);
    assert.equal(validateCustomEndpointUrlClient("https://api.deepseek.com/v1?x=1").valid, false);
    assert.equal(validateCustomEndpointUrlClient("https://api.deepseek.com/v1#frag").valid, false);

    const ds = validateCustomEndpointUrlClient("https://api.deepseek.com");
    assert.equal(ds.valid, true);
    assert.equal(ds.normalizedPreview, "https://api.deepseek.com/v1");

    const v3 = validateCustomEndpointUrlClient("https://ark.cn-beijing.volces.com/api/v3");
    assert.equal(v3.valid, true);
    assert.equal(v3.normalizedPreview, "https://ark.cn-beijing.volces.com/api/v3");

    const v4 = validateCustomEndpointUrlClient("https://open.bigmodel.cn/api/paas/v4/chat/completions");
    assert.equal(v4.valid, true);
    assert.equal(v4.normalizedPreview, "https://open.bigmodel.cn/api/paas/v4");

    const loopback = validateCustomEndpointUrlClient("http://127.0.0.1:4000");
    assert.equal(loopback.valid, true);
    assert.equal(loopback.isLoopback, true);
    assert.equal(loopback.normalizedPreview, "http://127.0.0.1:4000/v1");
  });

  test("validateCustomModelIdClient & response decoders handle valid and malformed payloads", () => {
    assert.equal(validateCustomModelIdClient("deepseek-reasoner"), null);
    assert.ok(validateCustomModelIdClient("") !== null);
    assert.ok(validateCustomModelIdClient("../secret") !== null);
    assert.ok(validateCustomModelIdClient("bad?model") !== null);

    assert.deepEqual(decodeCustomEndpoints(undefined), []);
    assert.equal(decodeCustomEndpoints("not-an-array"), null);
    assert.deepEqual(decodeCustomEndpointPresets([DEEPSEEK_PRESET]).length, 1);

    const disc = parseDiscoverCustomModelsResult({
      supported: true,
      normalized_base_url: "https://api.deepseek.com/v1",
      models: [{ id: "deepseek-chat" }, { id: "deepseek-reasoner", context_window: 128_000 }],
    });
    assert.ok(disc);
    assert.equal(disc.models.length, 2);
    assert.equal(parseDiscoverCustomModelsResult({ supported: "yes" }), null);

    const tested = parseTestCustomEndpointResult({
      ok: true,
      discovery_supported: true,
      normalized_base_url: "https://api.deepseek.com/v1",
      latency_ms: 88,
      models_found: 2,
      message: "Connected · 2 models found",
    });
    assert.ok(tested);
    assert.equal(tested.latency_ms, 88);
    assert.equal(parseTestCustomEndpointResult({ ok: true }), null);
  });

  test("hasConfiguredByomProvider and chooseInitialTab recognize enabled custom endpoints on Day 0", () => {
    const offline = loadOfflineSnapshot();
    assert.equal(hasConfiguredByomProvider(offline), false);
    assert.equal(chooseInitialTab(offline), "settings");

    const withDisabled: SettingsSnapshot = {
      ...offline,
      config: {
        ...offline.config,
        providers: {
          ...offline.config.providers,
          custom_endpoints: [
            {
              id: "deepseek",
              name: "DeepSeek",
              base_url: "https://api.deepseek.com/v1",
              enabled: false,
              enabled_models: [],
              manual_models: [],
              timeout_secs: 600,
              api_key_configured: true,
              api_key_hint: "sk-...9a2f",
            },
          ],
        },
      },
    };
    assert.equal(hasConfiguredByomProvider(withDisabled), false);
    assert.equal(chooseInitialTab(withDisabled), "settings");

    const withEnabled: SettingsSnapshot = {
      ...offline,
      config: {
        ...offline.config,
        providers: {
          ...offline.config.providers,
          custom_endpoints: [
            {
              id: "deepseek",
              name: "DeepSeek",
              base_url: "https://api.deepseek.com/v1",
              enabled: true,
              enabled_models: ["deepseek-chat"],
              manual_models: [],
              timeout_secs: 600,
              api_key_configured: true,
              api_key_hint: "sk-...9a2f",
            },
          ],
        },
      },
    };
    assert.equal(hasConfiguredByomProvider(withEnabled), true);
    assert.equal(chooseInitialTab(withEnabled), "monitor");
  });
});

describe("Custom Endpoints Aux Panel UI (States 1-4, C3 hygiene, lockout)", () => {
  test("State 1 & 2: DeepSeek preset add, S3 preview, Test Connection, Save & Fetch Models, C3 key clear, Cancel, Edit, Remove", async (t) => {
    let endpoints: RedactedCustomEndpointConfig[] = [];

    const { root, section, calls } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") {
        return makeSnapshotWithEndpoints(endpoints);
      }
      if (path === "/_api/test_custom_endpoint") {
        return Response.json({
          ok: true,
          discovery_supported: true,
          normalized_base_url: String(body.base_url),
          latency_ms: 42,
          models_found: 2,
          message: "Connected \u00b7 2 models found",
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        const id = String(body.id);
        const existing = endpoints.find((e) => e.id === id);
        const apiKeyPatch = body.api_key;
        const apiKeyConfigured =
          apiKeyPatch === "clear"
            ? false
            : apiKeyPatch && typeof apiKeyPatch === "object"
              ? true
              : (existing?.api_key_configured ?? false);
        const nextEp: RedactedCustomEndpointConfig = {
          id,
          name: String(body.name),
          base_url: String(body.base_url),
          enabled: Boolean(body.enabled),
          ...(typeof body.preset === "string" ? { preset: body.preset } : {}),
          enabled_models: Array.isArray(body.enabled_models) ? (body.enabled_models as string[]) : [],
          manual_models: Array.isArray(body.manual_models)
            ? (body.manual_models as RedactedCustomEndpointConfig["manual_models"])
            : [],
          timeout_secs: Number(body.timeout_secs ?? 600),
          capabilities: body.capabilities as RedactedCustomEndpointConfig["capabilities"],
          api_key_configured: apiKeyConfigured,
          api_key_hint: apiKeyConfigured ? "sk-...9a2f" : null,
        };
        endpoints = [...endpoints.filter((e) => e.id !== id), nextEp];
        return makeSnapshotWithEndpoints(endpoints, {
          base: { ...activeBase, ls_catalog_refreshed: true },
        });
      }
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: "https://api.deepseek.com/v1",
          models: [
            { id: "deepseek-chat", display_name: "DeepSeek Chat", context_window: 65_536 },
            { id: "deepseek-reasoner", display_name: "DeepSeek Reasoner (DeepSeek)", context_window: 128_000 },
          ],
        });
      }
      if (path === "/_api/delete_custom_endpoint") {
        endpoints = endpoints.filter((e) => e.id !== body.id);
        return makeSnapshotWithEndpoints(endpoints);
      }
      return Response.json({ error: `unexpected ${path}` }, { status: 404 });
    });

    // Empty state
    const emptyCard = section.querySelector('[data-provider="custom-endpoints"]')!;
    assert.ok(emptyCard);
    assert.ok(emptyCard.textContent.includes("Not set"));
    assert.ok(!emptyCard.textContent.includes("Connect any OpenAI-compatible"));
    assert.ok(emptyCard.querySelector("button.ctx-info-btn"));

    // Open Add form via Add OpenAI-Compatible Endpoint
    const addBtn = section.querySelector("#ce-add-btn")!;
    assert.equal(addBtn.textContent, "Add OpenAI-Compatible Endpoint");
    addBtn.click();
    const formCard = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    assert.equal(formCard.hidden, false);
    assert.ok(formCard.textContent.includes("Add OpenAI-Compatible Endpoint"));

    // Generic Add form hides stale promoted DeepSeek preset bar and uses non-DeepSeek placeholders
    const nameInput = formCard.querySelector("#ce-name")!;
    const urlInput = formCard.querySelector("#ce-url")!;
    const urlHint = formCard.querySelector("#ce-url-hint")!;
    assert.equal(urlHint.textContent, BASE_URL_HINT_DEFAULT);
    assert.equal(formCard.querySelector(".ce-slug-tag"), null);
    assert.equal(formCard.querySelector(".ce-presets-row")?.hidden ?? true, true);
    assert.equal(formCard.querySelectorAll(".ce-preset-btn").length, 0);
    assert.equal(nameInput.placeholder, "e.g. LiteLLM, vLLM, Local Gateway");
    assert.equal(
      urlInput.placeholder,
      "https://gateway.example.com/v1 or http://127.0.0.1:4000",
    );

    // Client-side S3 validation preview rejects remote http://
    urlInput.value = "http://api.example.com/v1";
    urlInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    assert.ok(urlHint.className.includes("is-err"));

    // Cancel generic Add form
    formCard.querySelector("#ce-cancel-btn")!.click();
    assert.equal(section.querySelector('[data-provider="custom-endpoints-form"]'), null);

    // Open promoted DeepSeek streamlined setup via Pay-as-you-go -> DeepSeek
    root.querySelector('[data-settings-row="deepseek"]')!.click();
    const dsForm = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    assert.equal(dsForm.hidden, false);
    assert.equal(dsForm.querySelector(".ce-presets-row")?.hidden ?? true, true);
    const dsNameInput = dsForm.querySelector("#ce-name")!;
    const dsUrlInput = dsForm.querySelector("#ce-url")!;
    const dsKeyInput = dsForm.querySelector("#ce-key")!;
    assert.equal(dsNameInput.value, "DeepSeek");
    assert.equal(dsUrlInput.value, "https://api.deepseek.com/v1");
    assert.equal(dsForm.querySelector(".ce-slug-tag"), null);
    const echoCheckbox = dsForm.querySelector("#ce-cap-echo")!;
    const effortCheckbox = dsForm.querySelector("#ce-cap-effort")!;
    assert.equal(echoCheckbox.checked, true);
    assert.equal(effortCheckbox.checked, true);

    // Key portal link opens external URL
    const portalBtn = dsForm.querySelector(".ce-label-row button.lnk")!;
    assert.equal(portalBtn.hidden, false);

    // Type synthetic API key, verify Cancel clears draft (C3)
    dsKeyInput.value = "sk-synthetic-secret";
    dsKeyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    dsForm.querySelector("#ce-cancel-btn")!.click();
    assert.equal(dsKeyInput.value, "");
    assert.equal(section.querySelector('[data-provider="custom-endpoints-form"]'), null);

    // Re-open via promoted DeepSeek row, enter key, Test Connection, then Save & Fetch Models
    root.querySelector('[data-settings-row="deepseek"]')!.click();
    const form2 = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    const keyInput2 = form2.querySelector("#ce-key")!;
    keyInput2.value = "sk-synthetic-secret-2";
    keyInput2.dispatchEvent(new FakeEvent("input", { bubbles: true }));

    form2.querySelector("#ce-test-btn")!.click();
    await setImmediate();
    assert.ok(form2.textContent.includes("Connected \u00b7 2 models found"));

    form2.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    await setImmediate();

    // C3: draft key wiped from DOM immediately on Save
    assert.equal(keyInput2.value, "");

    const saveCall = calls.find((c) => c.path === "/_api/save_custom_endpoint");
    assert.ok(saveCall);
    assert.equal(saveCall.body.id, "deepseek");
    assert.equal(saveCall.body.preset, "deepseek");
    assert.deepEqual(saveCall.body.api_key, { set: "sk-synthetic-secret-2" });

    // State 2: Endpoint card rendered with status badge, masked key hint, suffix-free chip labels
    const epCard = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
    assert.ok(epCard);
    assert.equal(epCard.querySelector(".ce-meta-row"), null);
    const epStatusTag = epCard.querySelector("button.ce-status-tag")!;
    assert.ok(epStatusTag.textContent.includes("Connected \u00b7 2 models"));
    epStatusTag.dispatchEvent(new FakeEvent("focus"));
    assert.ok(root.textContent.includes("Key: sk-...9a2f"));
    epStatusTag.dispatchEvent(new FakeEvent("blur"));
    const chips = epCard.querySelectorAll(".m-chip");
    assert.equal(chips.length, 2);
    assert.ok(chips.some((c) => c.textContent.includes("DeepSeek Reasoner") && !c.textContent.includes("(DeepSeek)")));

    // Toggle chip enables model and updates catalog refresh banner
    chips[1].click();
    await setImmediate();
    assert.equal(chips[1].getAttribute("aria-checked"), "true");
    assert.ok(root.querySelector(".banner-slot")?.textContent.includes("Reload Antigravity"));

    // Edit locks name/ID and allows clearing stored key (C3)
    epCard.querySelectorAll(".prov-actions button").find((b) => b.textContent === "Edit")!.click();
    const editForm = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    assert.equal(editForm.querySelector(".ce-slug-tag"), null);
    assert.equal(editForm.querySelector("#ce-name")!.disabled, true);
    const clearKeyCb = editForm.querySelector("#ce-clear-key")!;
    clearKeyCb.checked = true;
    clearKeyCb.dispatchEvent(new FakeEvent("change", { bubbles: true }));
    editForm.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    await setImmediate();
    const updatedTag = epCard.querySelector("button.ce-status-tag")!;
    updatedTag.dispatchEvent(new FakeEvent("focus"));
    assert.ok(root.textContent.includes("No key"));
    updatedTag.dispatchEvent(new FakeEvent("blur"));

    // 2-click Remove deletes endpoint
    epCard.querySelectorAll(".prov-actions button").find((b) => b.textContent === "Remove")!.click();
    const confirmRow = epCard.querySelector(".confirm-row")!;
    assert.equal(confirmRow.hidden, false);
    confirmRow.querySelector(".btn-danger-solid")!.click();
    await setImmediate();
    assert.equal(section.querySelector('[data-custom-endpoint-id="deepseek"]'), null);
    assert.ok(calls.some((c) => c.path === "/_api/delete_custom_endpoint" && c.body.id === "deepseek"));
  });

  test("State 3: Large catalog (> 8 models) filters chips while preserving hidden enabled selections", async (t) => {
    const manyModels = Array.from({ length: 12 }, (_, idx) => ({
      id: idx < 2 ? `deepseek/model-${idx}` : `qwen/model-${idx}`,
      display_name: idx < 2 ? `DeepSeek ${idx}` : `Qwen ${idx}`,
    }));
    let endpoints: RedactedCustomEndpointConfig[] = [
      {
        id: "xllm",
        name: "xllm.app",
        base_url: "https://xllm.app/v1",
        enabled: true,
        enabled_models: ["deepseek/model-0"],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: true,
        api_key_hint: "xl-...4c10",
      },
    ];

    const { section, calls } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints(endpoints);
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: "https://xllm.app/v1",
          models: manyModels,
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        endpoints = endpoints.map((ep) =>
          ep.id === body.id ? { ...ep, enabled_models: body.enabled_models as string[] } : ep,
        );
        return makeSnapshotWithEndpoints(endpoints);
      }
      return Response.json({});
    });

    const card = section.querySelector('[data-custom-endpoint-id="xllm"]')!;
    card.querySelector(".or-refresh-btn")!.click();
    await setImmediate();

    const searchInput = card.querySelector("#ce-search-xllm")!;
    assert.equal(card.querySelector(".ce-search-wrap")!.hidden, false);
    assert.equal(card.querySelectorAll(".m-chip").length, 12);

    // Filter for "qwen" -> hides deepseek/model-0, shows 10 qwen chips + hidden enabled notice
    searchInput.focus();
    searchInput.value = "qwen";
    searchInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));

    const visibleChips = card.querySelectorAll(".m-chip");
    assert.equal(visibleChips.length, 10);
    assert.ok(card.querySelector(".ce-filter-note")!.textContent.includes("1 enabled model hidden"));

    // Toggling a visible qwen model preserves hidden enabled "deepseek/model-0"
    visibleChips[0].click();
    await setImmediate();
    const saveCall = calls.filter((c) => c.path === "/_api/save_custom_endpoint").at(-1)!;
    assert.deepEqual(saveCall.body.enabled_models, ["deepseek/model-0", "qwen/model-2"]);
  });

  test("State 4: No /models fallback banner + manual Model ID & Display Name add/remove on loopback endpoint", async (t) => {
    let endpoints: RedactedCustomEndpointConfig[] = [
      {
        id: "local-gw",
        name: "Local Gateway",
        base_url: "http://127.0.0.1:20128/v1",
        enabled: true,
        enabled_models: [],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: false,
        api_key_hint: null,
      },
    ];

    const { root, section } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints(endpoints);
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: false,
          normalized_base_url: "http://127.0.0.1:20128/v1",
          models: [],
          message: "Endpoint /models returned HTTP 404 \u2014 add models manually",
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        endpoints = endpoints.map((ep) =>
          ep.id === body.id
            ? {
                ...ep,
                enabled_models: body.enabled_models as string[],
                manual_models: body.manual_models as RedactedCustomEndpointConfig["manual_models"],
              }
            : ep,
        );
        return makeSnapshotWithEndpoints(endpoints);
      }
      return Response.json({});
    });

    const card = section.querySelector('[data-custom-endpoint-id="local-gw"]')!;
    assert.equal(card.querySelector(".ce-meta-row"), null);
    const statusTag = card.querySelector("button.ce-status-tag")!;
    assert.ok(statusTag, "expected focusable button.ce-status-tag");
    statusTag.dispatchEvent(new FakeEvent("focus"));
    assert.ok(root.textContent.includes("http://127.0.0.1:20128/v1"));
    assert.ok(root.textContent.includes("No key (loopback)"));
    statusTag.dispatchEvent(new FakeEvent("blur"));

    // Trigger /models refresh -> 404 fallback
    card.querySelector(".or-refresh-btn")!.click();
    await setImmediate();

    assert.ok(card.textContent.includes("Manual models"));
    const fallbackBanner = card.querySelector(".ce-fallback-banner")!;
    assert.equal(fallbackBanner.hidden, false);
    assert.ok(fallbackBanner.textContent.includes("HTTP 404"));
    assert.ok(fallbackBanner.querySelector("button")?.textContent === "Retry");

    const manualForm = card.querySelector(".ce-manual-form")!;
    assert.equal(manualForm.hidden, false);
    const idInput = card.querySelector("#ce-manual-id-local-gw")!;
    const displayInput = card.querySelector("#ce-manual-display-local-gw")!;

    // Invalid model ID shows inline validation error directly beneath manualForm
    idInput.value = "../bad";
    idInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    manualForm.dispatchEvent(new FakeEvent("submit", { bubbles: true }));
    await setImmediate();
    const manualErr = card.querySelector(".ce-manual-error")!;
    assert.equal(manualErr.hidden, false);
    assert.ok(manualErr.textContent.includes("printable non-whitespace ASCII"));
    assert.equal(idInput.getAttribute("aria-invalid"), "true");
    assert.equal(card.querySelector(".status-line")!.hidden, true);

    // Valid manual model adds & auto-enables it with clean label and clears inputs
    idInput.value = "Anna_max";
    idInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    displayInput.value = "Anna Max";
    displayInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    manualForm.dispatchEvent(new FakeEvent("submit", { bubbles: true }));
    await setImmediate();
    assert.equal(idInput.value, "");
    assert.equal(displayInput.value, "");
    assert.equal(manualErr.hidden, true);

    const chip = card.querySelector('.m-chip[data-model-id="Anna_max"]')!;
    assert.ok(chip);
    assert.equal(chip.getAttribute("aria-checked"), "true");
    assert.ok(chip.textContent.includes("Anna Max"));

    // Remove manual model via × button
    card.querySelector(".ce-chip-remove")!.click();
    await setImmediate();
    assert.equal(card.querySelector('.m-chip[data-model-id="Anna_max"]'), null);
  });

  test("Multi-endpoint & isWriteInFlight lockout disables sibling controls during save_custom_endpoint", async (t) => {
    const endpoints: RedactedCustomEndpointConfig[] = [
      {
        id: "ep-1",
        name: "Endpoint One",
        base_url: "https://one.example.com/v1",
        enabled: true,
        enabled_models: ["m1"],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: true,
        api_key_hint: "sk-...1111",
      },
      {
        id: "ep-2",
        name: "Endpoint Two",
        base_url: "http://localhost:4000/v1",
        enabled: false,
        enabled_models: [],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: false,
        api_key_hint: null,
      },
    ];

    let resolveSave: ((res: Response) => void) | null = null;

    const { root, section } = await mountCustomEndpointsPanel(t, (path) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints(endpoints);
      if (path === "/_api/save_custom_endpoint") {
        return new Promise<Response>((resolve) => {
          resolveSave = resolve;
        });
      }
      return Response.json({});
    });

    const card1 = section.querySelector('[data-custom-endpoint-id="ep-1"]')!;
    const card2 = section.querySelector('[data-custom-endpoint-id="ep-2"]')!;
    assert.ok(card1);
    assert.ok(card2);
    assert.ok(card2.textContent.includes("Disabled"));

    const geminiTestBtn = root
      .querySelector('[data-provider="gemini"]')!
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Test")!;
    assert.equal(geminiTestBtn.disabled, false);

    // Click enable switch on ep-2 -> enters writeBusy state
    const switch2 = card2.querySelector(".ui-switch")!;
    switch2.click();

    // Sibling Gemini card AND ep-1 switch are locked while custom endpoint write is in flight
    assert.equal(geminiTestBtn.disabled, true);
    assert.equal(card1.querySelector(".ui-switch")!.disabled, true);

    assert.ok(resolveSave !== null);
    (resolveSave as (res: Response) => void)(
      makeSnapshotWithEndpoints(endpoints.map((e) => (e.id === "ep-2" ? { ...e, enabled: true } : e))),
    );
    await setImmediate();

    assert.equal(geminiTestBtn.disabled, false);
    assert.equal(card1.querySelector(".ui-switch")!.disabled, false);
  });

  test("Save & Fetch Models rejects duplicate, reserved, and non-ASCII names and locks name on edit", async (t) => {
    let endpoints: RedactedCustomEndpointConfig[] = [
      {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        enabled: true,
        preset: "deepseek",
        enabled_models: [],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: true,
        api_key_hint: "sk-...1111",
      },
    ];

    const { section, calls } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints(endpoints);
      if (path === "/_api/save_custom_endpoint") {
        const nextEp: RedactedCustomEndpointConfig = {
          id: String(body.id),
          name: String(body.name),
          base_url: String(body.base_url),
          enabled: true,
          enabled_models: [],
          manual_models: [],
          timeout_secs: 600,
          api_key_configured: false,
          api_key_hint: null,
        };
        endpoints = [...endpoints.filter((e) => e.id !== nextEp.id), nextEp];
        return makeSnapshotWithEndpoints(endpoints);
      }
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: String(body.base_url),
          models: [],
        });
      }
      return Response.json({});
    });

    const addAnotherBtn = section.querySelector("#ce-add-another-btn")!;
    assert.equal(addAnotherBtn.textContent, "+ Add OpenAI-Compatible Endpoint");
    addAnotherBtn.click();
    const form = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    const nameInput = form.querySelector("#ce-name")!;
    const urlInput = form.querySelector("#ce-url")!;
    const feedback = form.querySelector('[role="status"]')!;
    urlInput.value = "https://relay.example.com/v1";
    urlInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));

    // 1. Duplicate name rejected (no -2 suffix, no sidecar call).
    nameInput.value = "deepseek";
    nameInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    form.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(calls.filter((c) => c.path === "/_api/save_custom_endpoint").length, 0);
    assert.ok(feedback.textContent.includes("already exists"));

    // 2. Reserved built-in provider name rejected.
    nameInput.value = "OpenRouter";
    nameInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    form.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(calls.filter((c) => c.path === "/_api/save_custom_endpoint").length, 0);
    assert.ok(feedback.textContent.includes("reserved"));

    // 3. Non-ASCII name with no ASCII alphanumeric chars rejected.
    nameInput.value = "本地网关";
    nameInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    form.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(calls.filter((c) => c.path === "/_api/save_custom_endpoint").length, 0);
    assert.ok(feedback.textContent.includes("ASCII letter or digit"));

    // 4. Distinct valid name saves cleanly.
    nameInput.value = "My Relay";
    nameInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    form.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    await setImmediate();

    const saveCalls = calls.filter((c) => c.path === "/_api/save_custom_endpoint");
    assert.equal(saveCalls.length, 1);
    assert.equal(saveCalls[0].body.id, "my-relay");
    assert.equal(saveCalls[0].body.name, "My Relay");

    // 5. Edit mode locks the name input.
    const editBtn = section
      .querySelector('[data-custom-endpoint-id="deepseek"]')!
      .querySelectorAll("button")
      .find((b) => b.textContent === "Edit")!;
    editBtn.click();
    const editForm = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    const editNameInput = editForm.querySelector("#ce-name")!;
    assert.equal(editNameInput.disabled, true);
  });

  test("isWriteInFlight blocks save_settings while save_custom_endpoint is pending and vice versa", async (t) => {
    const endpoints: RedactedCustomEndpointConfig[] = [
      {
        id: "ep-1",
        name: "Endpoint One",
        base_url: "https://one.example.com/v1",
        enabled: true,
        enabled_models: ["m1"],
        manual_models: [],
        timeout_secs: 600,
        api_key_configured: true,
        api_key_hint: "sk-...1111",
      },
    ];

    let resolveCustomSave: ((res: Response) => void) | null = null;
    let resolveSettingsSave: ((res: Response) => void) | null = null;

    const { root, section, calls } = await mountCustomEndpointsPanel(t, (path) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints(endpoints);
      if (path === "/_api/save_custom_endpoint") {
        return new Promise<Response>((resolve) => {
          resolveCustomSave = resolve;
        });
      }
      if (path === "/_api/save_settings") {
        return new Promise<Response>((resolve) => {
          resolveSettingsSave = resolve;
        });
      }
      return Response.json({});
    });

    const card1 = section.querySelector('[data-custom-endpoint-id="ep-1"]')!;
    const switch1 = card1.querySelector(".ui-switch")!;
    const advPlanRadio = root.querySelector("#antigravity-plan-personal")!;
    assert.ok(advPlanRadio);

    // 1. Start custom endpoint write -> blocks save_settings & sibling custom delete/toggle.
    switch1.click();
    assert.equal(advPlanRadio.disabled, true);
    advPlanRadio.checked = true;
    advPlanRadio.dispatchEvent(new FakeEvent("change", { bubbles: true }));
    assert.equal(calls.filter((c) => c.path === "/_api/save_settings").length, 0);
    assert.equal(calls.filter((c) => c.path === "/_api/save_custom_endpoint").length, 1);

    assert.ok(resolveCustomSave !== null);
    (resolveCustomSave as (res: Response) => void)(makeSnapshotWithEndpoints(endpoints));
    await setImmediate();
    assert.equal(advPlanRadio.disabled, false);

    // 2. Start save_settings -> blocks custom endpoint mutations (switch, edit, remove, add).
    advPlanRadio.checked = true;
    advPlanRadio.dispatchEvent(new FakeEvent("change", { bubbles: true }));
    assert.equal(switch1.disabled, true);
    assert.equal(section.querySelector("#ce-add-another-btn")!.disabled, true);
    switch1.click();
    assert.equal(calls.filter((c) => c.path === "/_api/save_settings").length, 1);
    assert.equal(calls.filter((c) => c.path === "/_api/save_custom_endpoint").length, 1);

    assert.ok(resolveSettingsSave !== null);
    (resolveSettingsSave as (res: Response) => void)(makeSnapshotWithEndpoints(endpoints));
    await setImmediate();
    assert.equal(switch1.disabled, false);
  });

  test("Initial Monitor tab resolves custom:<eid> provider badge and manual_models display_name before opening Settings", async (t) => {
    const env = installFakeDom();
    let mounted: ReturnType<typeof mountApp> = null;
    t.after(() => {
      mounted?.destroy();
      resetLiveCustomEndpointsMeta();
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

    t.mock.method(globalThis, "fetch", async (path: string) => {
      if (path === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      if (path === "/_api/get_settings") {
        return Response.json({
          ...activeBase,
          host_surface: "desktop_sidecar",
          config: {
            ...activeBase.config,
            providers: {
              ...activeBase.config.providers,
              gemini: {
                ...activeBase.config.providers.gemini,
                api_key_configured: false,
                api_key_hint: null,
              },
              custom_endpoints: [
                {
                  id: "local-gw",
                  name: "Local Gateway",
                  base_url: "http://127.0.0.1:20128/v1",
                  enabled: true,
                  enabled_models: ["Anna_max"],
                  manual_models: [{ id: "Anna_max", display_name: "Anna Max" }],
                  timeout_secs: 600,
                  api_key_configured: false,
                  api_key_hint: null,
                },
              ],
            },
          },
          stats: {
            ...activeBase.stats,
            usage: {
              requests: 1,
              prompt_tokens: 120,
              cached_tokens: 0,
              output_tokens: 30,
              reasoning_tokens: 0,
              cache_hit_ratio: 0,
            },
            recent_calls: [
              {
                timestamp_ms: 1747300060000,
                provider: "custom:local-gw",
                source: "proxy",
                model: "Anna_max",
                model_display_name: "Anna Max (Local Gateway)",
                input_tokens: 120,
                cached_tokens: 0,
                output_tokens: 30,
                reasoning_tokens: 0,
                latency_ms: 48,
                cold_start: true,
                cache_break: false,
              },
            ],
            by_model: [
              {
                provider: "custom:local-gw",
                source: "proxy",
                model: "Anna_max",
                model_display_name: "Anna Max (Local Gateway)",
                requests: 1,
                input_tokens: 120,
                cached_tokens: 0,
                output_tokens: 30,
                reasoning_tokens: 0,
                total_latency_ms: 48,
              },
            ],
          },
        });
      }
      return Response.json({});
    });

    mounted = mountApp();
    assert.ok(mounted);
    await setImmediate();

    const monitorPanel = root.querySelector("#panel-monitor")!;
    assert.equal(monitorPanel.hidden, false);
    assert.ok(
      monitorPanel.textContent.includes("Local Gateway"),
      `Expected Monitor panel to show endpoint name "Local Gateway", got: ${monitorPanel.textContent}`,
    );
    assert.ok(
      monitorPanel.textContent.includes("Anna Max") &&
        !monitorPanel.textContent.includes("Anna Max (Local Gateway)"),
      `Expected Monitor panel to show clean "Anna Max" without "(Local Gateway)" suffix, got: ${monitorPanel.textContent}`,
    );
  });

  test("Manual model form supports Cancel & Escape dismiss (even on 404 fallback), wipes drafts/errors, and updates aria-expanded", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      enabled_models: ["deepseek-chat"],
      manual_models: [],
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };

    const { section } = await mountCustomEndpointsPanel(t, (path) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
      if (path === "/_api/save_custom_endpoint") {
        return makeSnapshotWithEndpoints([endpoint]);
      }
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: false,
          normalized_base_url: "https://api.deepseek.com/v1",
          models: [],
          message: "Endpoint returned HTTP 404 for /models.",
        });
      }
      return Response.json({});
    });

    const card = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
    const toggleBtn = card
      .querySelectorAll(".sec-right button.lnk")
      .find((b) => b.textContent.includes("Add model ID"))!;
    const manualForm = card.querySelector(".ce-manual-form")!;
    const idInput = card.querySelector("#ce-manual-id-deepseek")!;
    const displayInput = card.querySelector("#ce-manual-display-deepseek")!;
    const cancelBtn = manualForm
      .querySelectorAll("button")
      .find((b) => b.textContent === "Cancel")!;
    assert.ok(cancelBtn, "expected Cancel button inside manual model form");
    assert.equal(manualForm.hidden, true);
    assert.equal(toggleBtn.getAttribute("aria-expanded"), "false");

    // 404 fallback with existing enabled_models stays green Ready · 1 enabled
    const statusTag = card.querySelector("button.ce-status-tag")!;
    assert.ok(statusTag.className.includes("tag-ok"));
    assert.ok(statusTag.textContent.includes("Ready"));

    // Open -> type invalid -> submit -> Cancel clears draft & error & hides form
    toggleBtn.click();
    assert.equal(manualForm.hidden, false);
    assert.equal(toggleBtn.getAttribute("aria-expanded"), "true");

    idInput.value = "../invalid";
    idInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    displayInput.value = "Bad Model";
    displayInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    manualForm.dispatchEvent(new FakeEvent("submit", { bubbles: true }));
    await setImmediate();
    assert.equal(card.querySelector(".ce-manual-error")!.hidden, false);

    cancelBtn.click();
    assert.equal(manualForm.hidden, true);
    assert.equal(toggleBtn.getAttribute("aria-expanded"), "false");
    assert.equal(idInput.value, "");
    assert.equal(displayInput.value, "");
    assert.equal(card.querySelector(".ce-manual-error")!.hidden, true);

    // Reopen and dismiss with Escape
    toggleBtn.click();
    assert.equal(manualForm.hidden, false);
    idInput.value = "draft-model";
    idInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    const esc = new FakeEvent("keydown", { bubbles: true }) as FakeEvent & {
      key: string;
    };
    esc.key = "Escape";
    manualForm.dispatchEvent(esc);
    assert.equal(manualForm.hidden, true);
    assert.equal(idInput.value, "");
  });

  test("Auto-hydrates unchecked discovered models silently on Settings load and clears stale Synced toast on 404", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      enabled_models: ["deepseek-chat"],
      manual_models: [],
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };

    let discoverMode: "ok" | "404" = "ok";
    const { section, calls } = await mountCustomEndpointsPanel(t, (path) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
      if (path === "/_api/save_custom_endpoint") {
        return makeSnapshotWithEndpoints([endpoint]);
      }
      if (path === "/_api/discover_custom_models") {
        if (discoverMode === "404") {
          return Response.json({
            supported: false,
            normalized_base_url: "https://api.deepseek.com/v1",
            models: [],
            message: "HTTP 404 for /models",
          });
        }
        return Response.json({
          supported: true,
          normalized_base_url: "https://api.deepseek.com/v1",
          models: [
            { id: "deepseek-chat", display_name: "DeepSeek-V4.1-Flash" },
            { id: "deepseek-reasoner", display_name: "DeepSeek-V4-Pro" },
          ],
        });
      }
      return Response.json({});
    });

    await setImmediate();
    const card = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
    const discoverCalls = calls.filter((c) => c.path === "/_api/discover_custom_models");
    assert.equal(discoverCalls.length, 1, "should auto-hydrate once on load");
    // Unchecked discovered model appears immediately without clicking refresh
    assert.ok(card.querySelector('.m-chip[data-model-id="deepseek-chat"]'));
    assert.ok(card.querySelector('.m-chip[data-model-id="deepseek-reasoner"]'));
    assert.equal(
      card.querySelector('.m-chip[data-model-id="deepseek-reasoner"]')?.getAttribute("aria-checked"),
      "false",
    );
    // Silent auto-hydration does not show toast or block status-line
    assert.equal(card.querySelector(".prov-inline-status")!.hidden, true);
    assert.equal(card.querySelector(".status-line")!.hidden, true);

    // Explicit refresh renders transient ok feedback inline in header (no block .status-line jump)
    card.querySelector(".or-refresh-btn")!.click();
    await setImmediate();
    const inlineStatus = card.querySelector(".prov-inline-status")!;
    assert.equal(inlineStatus.hidden, false);
    assert.ok(inlineStatus.textContent.includes("Synced 2 models"));
    assert.equal(card.querySelector(".status-line")!.hidden, true);

    // Refreshing into 404 clears stale "Synced 2 models" inline status
    discoverMode = "404";
    card.querySelector(".or-refresh-btn")!.click();
    await setImmediate();
    assert.equal(inlineStatus.hidden, true);
    assert.equal(card.querySelector(".ce-fallback-banner")!.hidden, false);
  });

  test("Refresh and toggle persist full discovered model_metadata including effort_levels and supports_images", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      enabled_models: ["deepseek-flash"],
      manual_models: [],
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };

    let savedArgs: Array<Record<string, unknown>> = [];
    const { section } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: "https://api.deepseek.com/v1",
          models: [
            {
              id: "deepseek-flash",
              display_name: "DeepSeek-V4.1-Flash",
              context_window: 1048576,
              max_output_tokens: 393216,
              supports_images: true,
              effort_levels: ["low", "high", "max"],
              default_effort: "high",
            },
            {
              id: "deepseek-v4-pro",
              display_name: "DeepSeek-V4-Pro",
              context_window: 1048576,
              supports_images: false,
            },
          ],
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        const payload = body as Record<string, unknown>;
        savedArgs.push(payload);
        return makeSnapshotWithEndpoints([
          {
            ...endpoint,
            enabled_models: (payload.enabled_models as string[]) ?? endpoint.enabled_models,
            model_metadata: (payload.model_metadata as RedactedCustomEndpointConfig["model_metadata"]) ?? {},
          },
        ]);
      }
      return Response.json({});
    });

    await setImmediate();
    const card = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;

    // Explicit refresh backfills metadata for already-enabled deepseek-flash
    card.querySelector(".or-refresh-btn")!.click();
    await setImmediate();
    assert.equal(savedArgs.length, 1);
    const refreshedMeta = savedArgs[0]!.model_metadata as Record<string, unknown>;
    assert.deepEqual(refreshedMeta["deepseek-flash"], {
      display_name: "DeepSeek-V4.1-Flash",
      context_window: 1048576,
      max_output_tokens: 393216,
      supports_images: true,
      effort_levels: ["low", "high", "max"],
      default_effort: "high",
    });

    // Toggling on deepseek-v4-pro captures its discovered metadata too
    card.querySelector('.m-chip[data-model-id="deepseek-v4-pro"]')!.click();
    await setImmediate();
    assert.equal(savedArgs.length, 2);
    const toggledMeta = savedArgs[1]!.model_metadata as Record<string, unknown>;
    assert.deepEqual(toggledMeta["deepseek-v4-pro"], {
      display_name: "DeepSeek-V4-Pro",
      context_window: 1048576,
      supports_images: false,
    });
  });

  test("Session ID header defaults to x-session-id, allows custom/empty, and rejects forbidden headers", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "ocgogo",
      name: "ocgogo",
      base_url: "https://opencode.ai/inference/go/openai/v1",
      enabled: true,
      enabled_models: [],
      manual_models: [],
      timeout_secs: 600,
      session_id_header: "x-session-id",
      api_key_configured: true,
      api_key_hint: "sk-1...2345",
    };

    const savedPayloads: Array<Record<string, unknown>> = [];
    const { section } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
      if (path === "/_api/save_custom_endpoint") {
        const payload = body as Record<string, unknown>;
        savedPayloads.push(payload);
        return makeSnapshotWithEndpoints([
          { ...endpoint, session_id_header: String(payload.session_id_header ?? "") },
        ]);
      }
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: endpoint.base_url,
          models: [],
        });
      }
      return Response.json({});
    });

    await setImmediate();
    const card = section.querySelector('[data-custom-endpoint-id="ocgogo"]')!;
    card.querySelectorAll(".prov-actions button").find((b) => b.textContent === "Edit")!.click();
    await setImmediate();

    const headerInput = section.querySelector("#ce-session-header")!;
    assert.equal(headerInput.value, "x-session-id");

    // Rejects forbidden header client-side without calling save_custom_endpoint
    headerInput.value = "Authorization";
    headerInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    section.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(savedPayloads.length, 0);
    assert.ok(section.querySelector(".ce-form-card .status-line")!.textContent?.includes("forbidden"));

    // Custom header (x-opencode-session) saves lowercased
    headerInput.value = "X-OpenCode-Session";
    headerInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    section.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(savedPayloads.length, 1);
    assert.equal(savedPayloads[0]!.session_id_header, "x-opencode-session");

    // Empty header disables session header cleanly
    section.querySelector('[data-custom-endpoint-id="ocgogo"]')!.querySelectorAll(".prov-actions button").find((b) => b.textContent === "Edit")!.click();
    await setImmediate();
    const headerInput2 = section.querySelector("#ce-session-header")!;
    headerInput2.value = "";
    headerInput2.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    section.querySelector("#ce-save-btn")!.click();
    await setImmediate();
    assert.equal(savedPayloads.length, 2);
    assert.equal(savedPayloads[1]!.session_id_header, "");
  });

  test("Silent hydration backfills updated model_metadata safely without mutating models or showing banners", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      enabled_models: ["deepseek-flash", "omitted-model"],
      manual_models: [{ id: "manual-one", display_name: "Manual One" }],
      model_metadata: {
        "omitted-model": {
          display_name: "Keep Me",
          context_window: 65536,
        },
      },
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };

    const savedPayloads: Array<Record<string, unknown>> = [];
    let currentEp = endpoint;
    const { section } = await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([currentEp]);
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: endpoint.base_url,
          models: [
            {
              id: "deepseek-flash",
              display_name: "DeepSeek-V4.1-Flash",
              context_window: 1048576,
              max_output_tokens: 393216,
              supports_images: true,
              effort_levels: ["low", "high", "max"],
              default_effort: "high",
            },
          ],
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        const payload = body as Record<string, unknown>;
        savedPayloads.push(payload);
        currentEp = {
          ...currentEp,
          enabled_models: (payload.enabled_models as string[]) ?? currentEp.enabled_models,
          manual_models:
            (payload.manual_models as RedactedCustomEndpointConfig["manual_models"]) ??
            currentEp.manual_models,
          model_metadata:
            (payload.model_metadata as RedactedCustomEndpointConfig["model_metadata"]) ??
            currentEp.model_metadata,
        };
        return makeSnapshotWithEndpoints([currentEp]);
      }
      return Response.json({});
    });

    await setImmediate();
    assert.equal(savedPayloads.length, 1, "silent hydration should backfill missing metadata once");
    assert.deepEqual(savedPayloads[0]!.enabled_models, ["deepseek-flash", "omitted-model"]);
    assert.deepEqual(savedPayloads[0]!.manual_models, [
      { id: "manual-one", display_name: "Manual One" },
    ]);
    assert.deepEqual(savedPayloads[0]!.model_metadata, {
      "omitted-model": {
        display_name: "Keep Me",
        context_window: 65536,
      },
      "deepseek-flash": {
        display_name: "DeepSeek-V4.1-Flash",
        context_window: 1048576,
        max_output_tokens: 393216,
        supports_images: true,
        effort_levels: ["low", "high", "max"],
        default_effort: "high",
      },
    });
    // Verify no error or toast is rendered
    const card = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
    assert.equal(card.querySelector(".prov-inline-status")!.hidden, true);
    assert.equal(card.querySelector(".status-line")!.hidden, true);
  });

  test("Silent hydration skips writes when metadata is already in sync", async (t) => {
    const syncedEp: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      enabled_models: ["deepseek-flash"],
      manual_models: [],
      model_metadata: {
        "deepseek-flash": {
          display_name: "DeepSeek-V4.1-Flash",
          context_window: 1048576,
          max_output_tokens: 393216,
          supports_images: true,
          effort_levels: ["low", "high", "max"],
          default_effort: "high",
        },
      },
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };
    const savedSynced: Array<Record<string, unknown>> = [];
    await mountCustomEndpointsPanel(t, (path, body) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([syncedEp]);
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: syncedEp.base_url,
          models: [
            {
              id: "deepseek-flash",
              display_name: "DeepSeek-V4.1-Flash",
              context_window: 1048576,
              max_output_tokens: 393216,
              supports_images: true,
              effort_levels: ["low", "high", "max"],
              default_effort: "high",
            },
          ],
        });
      }
      if (path === "/_api/save_custom_endpoint") {
        savedSynced.push(body as Record<string, unknown>);
        return makeSnapshotWithEndpoints([syncedEp]);
      }
      return Response.json({});
    });
    await setImmediate();
    assert.equal(savedSynced.length, 0);
  });

  for (const mode of ["error", "unsupported", "empty", "save-error"] as const) {
    test(`Silent hydration is safe on discovery mode=${mode}`, async (t) => {
      const endpoint: RedactedCustomEndpointConfig = {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        enabled: true,
        enabled_models: ["deepseek-flash"],
        manual_models: [{ id: "manual-one", display_name: "Manual One" }],
        model_metadata: {
          "deepseek-flash": {
            display_name: "Old Name",
            context_window: 65536,
          },
        },
        timeout_secs: 600,
        api_key_configured: true,
        api_key_hint: "sk-3...d2c8",
      };
      const writes: unknown[] = [];
      const panel = await mountCustomEndpointsPanel(t, (path, body) => {
        if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
        if (path === "/_api/discover_custom_models") {
          if (mode === "error") {
            return Response.json({ error: "boom" }, { status: 500 });
          }
          if (mode === "unsupported") {
            return Response.json({
              supported: false,
              normalized_base_url: endpoint.base_url,
              models: [],
              message: "HTTP 404",
            });
          }
          if (mode === "empty") {
            return Response.json({
              supported: true,
              normalized_base_url: endpoint.base_url,
              models: [],
            });
          }
          return Response.json({
            supported: true,
            normalized_base_url: endpoint.base_url,
            models: [{ id: "deepseek-flash", display_name: "DeepSeek-V4.1-Flash" }],
          });
        }
        if (path === "/_api/save_custom_endpoint") {
          writes.push(body);
          return Response.json({ error: "disk busy" }, { status: 500 });
        }
        return Response.json({});
      });
      await setImmediate();
      if (mode === "save-error") {
        assert.equal(writes.length, 1);
      } else {
        assert.equal(writes.length, 0, `expected zero writes for discovery mode=${mode}`);
      }
      const card = panel.section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
      assert.equal(card.querySelector(".prov-inline-status")!.hidden, true);
      assert.equal(card.querySelector(".status-line")!.hidden, true);
    });
  }

  test("Edit mode hides Quick presets, Escape closes form/confirm & wipes C3 secret", async (t) => {
    const endpoint: RedactedCustomEndpointConfig = {
      id: "deepseek",
      name: "DeepSeek",
      base_url: "https://api.deepseek.com/v1",
      enabled: true,
      preset: "deepseek",
      enabled_models: ["deepseek-chat"],
      manual_models: [],
      timeout_secs: 600,
      api_key_configured: true,
      api_key_hint: "sk-3...d2c8",
    };

    const { section } = await mountCustomEndpointsPanel(t, (path) => {
      if (path === "/_api/get_settings") return makeSnapshotWithEndpoints([endpoint]);
      if (path === "/_api/save_custom_endpoint") {
        return makeSnapshotWithEndpoints([endpoint]);
      }
      if (path === "/_api/discover_custom_models") {
        return Response.json({
          supported: true,
          normalized_base_url: "https://api.deepseek.com/v1",
          models: [{ id: "deepseek-chat", display_name: "DeepSeek-V4.1-Flash" }],
        });
      }
      return Response.json({});
    });

    const card = section.querySelector('[data-custom-endpoint-id="deepseek"]')!;
    // Open Edit -> Quick presets hidden
    const editBtn = card
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Edit")!;
    editBtn.click();
    const formCard = section.querySelector('[data-provider="custom-endpoints-form"]')!;
    assert.equal(formCard.hidden, false);
    assert.equal(formCard.querySelector(".ce-presets-row")!.hidden, true);

    // Enter secret then press Escape -> closes form & wipes DOM input (C3)
    const keyInput = formCard.querySelector("#ce-key")!;
    keyInput.value = "sk-secret-to-wipe";
    keyInput.dispatchEvent(new FakeEvent("input", { bubbles: true }));
    const escForm = new FakeEvent("keydown", { bubbles: true }) as FakeEvent & {
      key: string;
    };
    escForm.key = "Escape";
    formCard.dispatchEvent(escForm);
    assert.equal(formCard.hidden, true);
    assert.equal(keyInput.value, "");

    // Open Remove confirm -> Escape closes confirm row
    const removeBtn = card
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Remove")!;
    removeBtn.click();
    const confirmRow = card.querySelector(".confirm-row")!;
    assert.equal(confirmRow.hidden, false);
    const escConfirm = new FakeEvent("keydown", { bubbles: true }) as FakeEvent & {
      key: string;
    };
    escConfirm.key = "Escape";
    confirmRow.dispatchEvent(escConfirm);
    assert.equal(confirmRow.hidden, true);
  });
});
