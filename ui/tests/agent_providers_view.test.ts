import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import {
  chooseInitialTab,
  createInitialAppState,
  isWriteInFlight,
  needsSettingsAttention,
} from "../src/state.ts";
import type { AgentProvidersStatus, RedactedAgentProvidersConfig } from "../src/types.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";
import { loadOfflineSnapshot } from "./helpers/fixtures.ts";

const activeBase = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);
const agentFixture = JSON.parse(
  readFileSync(new URL("./fixtures/agent_providers.json", import.meta.url), "utf8"),
) as {
  agent_providers: RedactedAgentProvidersConfig;
  agent_providers_status: AgentProvidersStatus;
};

function makeAgentSnapshotResponse(opts: {
  agent_providers?: RedactedAgentProvidersConfig;
  agent_providers_status?: AgentProvidersStatus | null;
}): Response {
  return Response.json({
    ...activeBase,
    config: {
      ...activeBase.config,
      ...(opts.agent_providers ? { agent_providers: opts.agent_providers } : {}),
    },
    ...(opts.agent_providers_status !== undefined
      ? { agent_providers_status: opts.agent_providers_status }
      : {}),
  });
}

async function mountAgentProvidersPanel(
  t: TestContext,
  respond: (path: string, body: Record<string, unknown>) => Response | Promise<Response>,
) {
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

  const settingsPanel = root.querySelector("#panel-settings")!;
  assert.ok(settingsPanel, "expected Settings panel");
  return { env, root, settingsPanel, calls, hostEvents };
}

describe("Agent providers Settings section, cards, actions, C3 hygiene, and write lockouts", () => {
  test("renders Agent providers peer section below Model providers and above Advanced in deterministic order", async (t) => {
    const { settingsPanel } = await mountAgentProvidersPanel(t, (path) => {
      if (path === "/_api/get_settings") {
        return makeAgentSnapshotResponse({
          agent_providers: agentFixture.agent_providers,
          agent_providers_status: agentFixture.agent_providers_status,
        });
      }
      return Response.json({ ok: false, error: `unexpected ${path}` }, { status: 400 });
    });

    const kickers = settingsPanel.querySelectorAll("h2.sec-kicker");
    assert.equal(kickers.length, 2);
    assert.equal(kickers[0].textContent, "Model providers");
    assert.equal(kickers[1].textContent, "Agent providers");

    const children = settingsPanel.children;
    const modelStackIdx = children.findIndex((el) => el.classList.contains("provider-stack"));
    const agentKickerIdx = children.indexOf(kickers[1]);
    const agentStack = children.find(
      (el, idx) => idx > agentKickerIdx && el.classList.contains("agent-provider-stack"),
    );
    const advIdx = children.findIndex((el) => el.classList.contains("adv-details"));
    assert.ok(modelStackIdx >= 0 && agentKickerIdx > modelStackIdx);
    assert.ok(agentStack && advIdx > children.indexOf(agentStack));

    const cards = agentStack.querySelectorAll("[data-agent-provider]");
    assert.deepEqual(
      cards.map((c) => c.getAttribute("data-agent-provider")),
      ["codex", "claude", "grok-build"],
    );
    assert.ok(cards[0].textContent.includes("Ready \u00b7 ChatGPT"));
    assert.ok(cards[1].textContent.includes("Ready \u00b7 Max"));
    assert.ok(cards[2].textContent.includes("Runtime ready"));
  });

  test("toggles enable, switches default mode, saves default model, and runs Test provider", async (t) => {
    const state: RedactedAgentProvidersConfig = {
      codex: { enabled: false, default_mode: "plan", default_model: null, default_effort: null },
      claude: { enabled: false, default_mode: "plan", default_model: null, default_effort: null },
      grok_build: {
        enabled: false,
        default_mode: "plan",
        default_model: null,
        default_effort: null,
        api_key_configured: false,
        api_key_hint: null,
      },
    };
    const status: AgentProvidersStatus = {
      codex: {
        cli_found: true,
        cli_version: "0.149.1",
        authenticated: true,
        auth_source: "chatgpt_oauth",
        account_hint: "j***@example.com",
        plan_hint: "pro",
        runtime_ready: true,
        error: null,
      },
      claude: {
        cli_found: true,
        cli_version: "2.1.330",
        authenticated: false,
        auth_source: null,
        account_hint: null,
        plan_hint: null,
        runtime_ready: false,
        error: null,
      },
      grok_build: {
        cli_found: false,
        cli_version: null,
        authenticated: false,
        auth_source: null,
        account_hint: null,
        plan_hint: null,
        runtime_ready: false,
        error: "Node.js >= 22.13 not found on PATH",
      },
      checked_at_ms: 1_765_000_000_000,
    };

    const { settingsPanel, calls } = await mountAgentProvidersPanel(t, (path, body) => {
      if (path === "/_api/get_settings") {
        return makeAgentSnapshotResponse({ agent_providers: state, agent_providers_status: status });
      }
      if (path === "/_api/save_settings") {
        const patch = body.agent_providers as Record<string, Record<string, unknown>> | undefined;
        if (patch?.codex) {
          if (typeof patch.codex.enabled === "boolean") state.codex.enabled = patch.codex.enabled;
          if (patch.codex.default_mode === "plan" || patch.codex.default_mode === "agent") {
            state.codex.default_mode = patch.codex.default_mode;
          }
          if ("default_model" in patch.codex) {
            state.codex.default_model = (patch.codex.default_model as string | null) ?? null;
          }
        }
        return makeAgentSnapshotResponse({ agent_providers: state, agent_providers_status: status });
      }
      if (path === "/_api/test_agent_provider") {
        assert.equal(body.provider, "claude");
        status.claude = {
          cli_found: true,
          cli_version: "2.1.330",
          authenticated: true,
          auth_source: "claude_subscription",
          account_hint: "d***@example.com",
          plan_hint: "max",
          runtime_ready: true,
          error: null,
        };
        return Response.json({
          ok: true,
          message: "Ready \u00b7 Claude Code 2.1.330",
          provider: "claude",
          status: status.claude,
        });
      }
      return Response.json({ ok: false, error: `unexpected ${path}` }, { status: 400 });
    });

    const codexCard = settingsPanel.querySelector('[data-agent-provider="codex"]')!;
    const codexSwitch = codexCard.querySelector("#agent-codex-enable-switch")!;
    const ctrlRow = codexCard.querySelector(".agent-ctrl-row")!;
    assert.equal(ctrlRow.hidden, true, "controls stay collapsed while disabled");

    // 1. Toggle Codex ON
    codexSwitch.click();
    await setImmediate();
    assert.equal(ctrlRow.hidden, false);
    assert.equal(codexSwitch.getAttribute("aria-checked"), "true");

    // 2. Switch default mode to Agent
    const agentModeBtn = codexCard.querySelector('button[data-mode="agent"]')!;
    agentModeBtn.click();
    await setImmediate();
    assert.equal(agentModeBtn.getAttribute("aria-pressed"), "true");

    // 3. Save default model override
    const modelInput = codexCard.querySelector("#agent-codex-default-model")!;
    const saveModelBtn = codexCard
      .querySelector(".agent-model-wrap")!
      .querySelector("button")!;
    modelInput.value = "gpt-5.4";
    modelInput.dispatchEvent(new FakeEvent("input"));
    assert.equal(saveModelBtn.disabled, false);
    saveModelBtn.click();
    await setImmediate();
    const saveCalls = calls.filter((c) => c.path === "/_api/save_settings");
    assert.deepEqual(saveCalls.at(-1)?.body.agent_providers, {
      codex: { default_model: "gpt-5.4" },
    });

    // 4. Test Claude Code updates pill and inline feedback
    const claudeCard = settingsPanel.querySelector('[data-agent-provider="claude"]')!;
    assert.ok(claudeCard.textContent.includes("Not signed in"));
    const claudeTestBtn = claudeCard
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Test")!;
    claudeTestBtn.click();
    await setImmediate();
    assert.ok(claudeCard.textContent.includes("Ready \u00b7 Max"));
    assert.ok(claudeCard.textContent.includes("Ready \u00b7 Claude Code 2.1.330"));
  });

  test("Grok Build validates grok_ key, preserves unconfigured typing across polls, wipes C3 drafts, and installs runtime", async (t) => {
    const state: RedactedAgentProvidersConfig = {
      codex: { enabled: false, default_mode: "plan", default_model: null, default_effort: null },
      claude: { enabled: false, default_mode: "plan", default_model: null, default_effort: null },
      grok_build: {
        enabled: false,
        default_mode: "plan",
        default_model: null,
        default_effort: null,
        api_key_configured: false,
        api_key_hint: null,
      },
    };
    const status: AgentProvidersStatus = {
      codex: {
        cli_found: false,
        cli_version: null,
        authenticated: false,
        auth_source: null,
        account_hint: null,
        plan_hint: null,
        runtime_ready: false,
        error: null,
      },
      claude: {
        cli_found: false,
        cli_version: null,
        authenticated: false,
        auth_source: null,
        account_hint: null,
        plan_hint: null,
        runtime_ready: false,
        error: null,
      },
      grok_build: {
        cli_found: true,
        cli_version: "node 24.16.0",
        authenticated: false,
        auth_source: null,
        account_hint: null,
        plan_hint: null,
        runtime_ready: false,
        error: "@cursor/sdk runtime is not installed",
      },
      checked_at_ms: 1_765_000_000_000,
    };

    const { settingsPanel, calls, hostEvents } = await mountAgentProvidersPanel(t, (path, body) => {
      if (path === "/_api/get_settings") {
        return makeAgentSnapshotResponse({ agent_providers: state, agent_providers_status: status });
      }
      if (path === "/_api/save_settings") {
        const gb = (body.agent_providers as Record<string, Record<string, unknown>> | undefined)
          ?.grok_build;
        if (gb?.api_key === "clear") {
          state.grok_build.api_key_configured = false;
          state.grok_build.api_key_hint = null;
          status.grok_build.authenticated = false;
        } else if (gb?.api_key && typeof gb.api_key === "object" && "set" in gb.api_key) {
          state.grok_build.api_key_configured = true;
          state.grok_build.api_key_hint = "grok...3581";
          status.grok_build.authenticated = true;
        }
        return makeAgentSnapshotResponse({ agent_providers: state, agent_providers_status: status });
      }
      if (path === "/_api/setup_grok_build_runtime") {
        status.grok_build.runtime_ready = true;
        status.grok_build.error = null;
        return Response.json({
          ok: true,
          message: "Grok Build runtime ready (node 24.16.0 \u00b7 @cursor/sdk)",
          status: status.grok_build,
        });
      }
      return Response.json({ ok: false, error: `unexpected ${path}` }, { status: 400 });
    });

    const grokCard = settingsPanel.querySelector('[data-agent-provider="grok-build"]')!;
    const keyInput = grokCard.querySelector("#grok-build-api-key")!;
    const saveKeyBtn = grokCard.querySelector(".key-act-row button")!;
    const installBtn = grokCard.querySelector(".agent-runtime-row button")!;

    assert.equal(installBtn.hidden, false, "Install runtime shown when Node present & SDK missing");

    // 1. Rejects xai- key client-side without calling save_settings
    keyInput.value = "xai-not-a-grok-build-key";
    keyInput.dispatchEvent(new FakeEvent("input"));
    saveKeyBtn.click();
    await setImmediate();
    assert.equal(
      calls.filter((c) => c.path === "/_api/save_settings").length,
      0,
      "xai- key must be rejected client-side",
    );
    assert.ok(grokCard.textContent.includes("grok.com/dashboard/api-keys"));

    // 2. Unconfigured draft survives background get_settings poll (companion-refresh)
    keyInput.value = "grok_draft_in_progress_";
    keyInput.dispatchEvent(new FakeEvent("input"));
    hostEvents.dispatchEvent(
      Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }),
    );
    await setImmediate();
    assert.equal(keyInput.value, "grok_draft_in_progress_");

    // 3. Save valid grok_ key clears draft & DOM input and shows masked hint
    keyInput.value = "grok_valid_secret_key_3581";
    keyInput.dispatchEvent(new FakeEvent("input"));
    saveKeyBtn.click();
    await setImmediate();
    assert.equal(keyInput.value, "");
    assert.ok(grokCard.textContent.includes("grok...3581"));

    // 4. One-click Install runtime flips status to Runtime ready and hides Install button
    installBtn.click();
    await setImmediate();
    assert.equal(
      calls.some((c) => c.path === "/_api/setup_grok_build_runtime"),
      true,
    );
    assert.ok(grokCard.textContent.includes("Runtime ready"));
    assert.equal(installBtn.hidden, true);

    // 5. Opening Clear and confirming Clear wipes draft (C3)
    const replaceBtn = grokCard
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Replace")!;
    replaceBtn.click();
    keyInput.value = "grok_unsaved_replace_draft";
    keyInput.dispatchEvent(new FakeEvent("input"));
    const cancelEditBtn = grokCard
      .querySelectorAll(".key-act-row button")
      .find((b) => b.textContent === "Cancel")!;
    cancelEditBtn.click();
    assert.equal(keyInput.value, "");

    const clearBtn = grokCard
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Clear")!;
    clearBtn.click();
    const confirmClearBtn = grokCard.querySelector(".confirm-row button")!;
    confirmClearBtn.click();
    await setImmediate();
    assert.equal(keyInput.value, "");
    assert.equal(state.grok_build.api_key_configured, false);
  });

  test("isWriteInFlight tracks agentProviderBusy while chooseInitialTab & needsSettingsAttention stay Model-Provider-only", () => {
    const busyState = createInitialAppState();
    assert.equal(isWriteInFlight(busyState), false);
    busyState.agentProviderBusy = true;
    assert.equal(isWriteInFlight(busyState), true);
    assert.equal(isWriteInFlight(busyState, true), true);

    const offline = loadOfflineSnapshot();
    const withEnabledAgentsOnly = {
      ...offline,
      config: {
        ...offline.config,
        agent_providers: agentFixture.agent_providers,
      },
    };
    assert.equal(chooseInitialTab(withEnabledAgentsOnly, false), "settings");
    assert.equal(needsSettingsAttention(withEnabledAgentsOnly, false), true);
  });

  test("CLI card shows one-click Sign in when installed but signed out and flips to Ready", async (t) => {
    const state = structuredClone(agentFixture.agent_providers);
    const status = structuredClone(agentFixture.agent_providers_status);
    status.claude = {
      cli_found: true,
      cli_version: "2.1.330",
      authenticated: false,
      auth_source: null,
      account_hint: null,
      plan_hint: null,
      runtime_ready: false,
      error: null,
    };

    const { settingsPanel, calls } = await mountAgentProvidersPanel(t, (path, body) => {
      if (path === "/_api/get_settings") {
        return makeAgentSnapshotResponse({ agent_providers: state, agent_providers_status: status });
      }
      if (path === "/_api/login_agent_provider") {
        assert.equal(body.provider, "claude");
        status.claude = {
          cli_found: true,
          cli_version: "2.1.330",
          authenticated: true,
          auth_source: "claude_subscription",
          account_hint: "j***@example.com",
          plan_hint: "pro",
          runtime_ready: true,
          error: null,
        };
        return Response.json({
          ok: true,
          message: "Signed in \u00b7 Claude Code 2.1.330",
          provider: "claude",
          status: status.claude,
        });
      }
      return Response.json({ error: `unexpected ${path}` }, { status: 404 });
    });

    const claudeCard = settingsPanel.querySelector('[data-agent-provider="claude"]')!;
    const signInBtn = claudeCard
      .querySelectorAll(".prov-actions button")
      .find((b) => b.textContent === "Sign in")!;
    assert.ok(signInBtn, "Sign in button must be rendered on Claude card");
    assert.equal(signInBtn.hidden, false);

    signInBtn.click();
    await setImmediate();
    await setImmediate();

    assert.equal(
      calls.some((c) => c.path === "/_api/login_agent_provider"),
      true,
    );
    assert.equal(signInBtn.hidden, true);
    assert.ok(claudeCard.textContent.includes("Ready \u00b7 Pro"));
  });
});
