import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { installFakeDom } from "./fake_dom.ts";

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
  t.after(env.teardown);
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

  const mainUrl = new URL("../src/main.ts", import.meta.url);
  mainUrl.searchParams.set("case", t.name);
  const hooks = registerHooks({
    resolve(specifier, context, nextResolve) {
      if (context.parentURL === mainUrl.href && specifier === "./style.css") {
        return { url: "data:text/javascript,", shortCircuit: true };
      }
      return nextResolve(specifier, context);
    },
  });
  try {
    await import(mainUrl.href);
  } finally {
    hooks.deregister();
  }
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
