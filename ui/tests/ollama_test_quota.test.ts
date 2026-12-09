import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { PLACEHOLDER_API_KEY } from "../src/types.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const base = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

function snapshot(configured: boolean, balanceUsd = 14.25): Response {
  return Response.json({
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        ollama: {
          ...base.config.providers.ollama,
          api_key_configured: configured,
          api_key_hint: configured ? "ol_t...5678" : null,
        },
      },
    },
    ollama_balance: configured
      ? {
          snapshot: {
            included: {
              balance_usd: balanceUsd,
              allowance_usd: 20.0,
              period_until: "2027-01-01T00:00:00Z",
            },
            purchased_balance_usd: 5.5,
            plan_tier: "pro",
          },
          fetched_at_ms: Date.now(),
          next_allowed_poll_at_ms: Date.now() + 120_000,
          last_error: null,
          last_attempt_at_ms: Date.now(),
          refreshing: false,
        }
      : null,
  });
}

async function mountOllamaPanel(
  t: TestContext,
  respond: (path: string, init?: RequestInit) => Response | Promise<Response>,
) {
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
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_opencode_go") return Response.json({ api_key_configured: false, api_key_hint: null, enabled_models: [], supported_models: [] });
    return respond(path, init);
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
  const card = root.querySelector('[data-provider="ollama"]')!;
  const limits = card.querySelector("section[aria-labelledby=ollama-limits-title]")!;
  const button = (label: string) =>
    card.querySelectorAll("button").find((node) => node.textContent === label)!;
  const remainingPct = () =>
    limits.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow");
  const visibleFeedback = () => {
    const inline = card.querySelector(".prov-inline-status");
    if (inline && !inline.hidden) return { kind: "inline", text: inline.textContent };
    const line = card.querySelector(".status-line");
    if (line && !line.hidden) return { kind: "line", text: line.textContent };
    return null;
  };
  return { env, hostEvents, root, card, limits, button, remainingPct, visibleFeedback };
}

test("Ollama key save, client-side validation, model toggles, and 2-click Clear wire end-to-end", async (t) => {
  const calls: Array<{ path: string; body: unknown }> = [];
  const { card, limits, button, visibleFeedback } = await mountOllamaPanel(t, (path, init) => {
    const body = JSON.parse(String(init?.body ?? "{}"));
    calls.push({ path, body });
    if (path === "/_api/get_settings") {
      return snapshot(false);
    }
    if (path === "/_api/save_settings") {
      if (body.providers?.ollama?.api_key?.set) {
        return snapshot(true, 14.25);
      }
      if (body.providers?.ollama?.api_key === "clear") {
        return snapshot(false);
      }
      return Response.json({
        ...base,
        config: {
          ...base.config,
          providers: {
            ...base.config.providers,
            ollama: {
              ...base.config.providers.ollama,
              api_key_configured: true,
              api_key_hint: "ol_t...5678",
              enabled_models: body.providers?.ollama?.enabled_models ?? [],
            },
          },
        },
      });
    }
    throw new Error(`unexpected call ${path}`);
  });

  const input = card.querySelector("#ollama-api-key")!;
  // 1. Placeholder key rejected client-side without calling /_api/save_settings
  input.value = PLACEHOLDER_API_KEY;
  input.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  button("Save").click();
  await setImmediate();
  assert.equal(calls.length, 1);
  assert.deepEqual(visibleFeedback(), {
    kind: "line",
    text: "Placeholder key cannot be saved. Paste a real Ollama API key.",
  });

  // 2. Valid key saves via /_api/save_settings, clears draft & DOM input, shows Key saved
  input.value = "ol_valid_key_5678";
  input.dispatchEvent(new FakeEvent("input", { bubbles: true }));
  button("Save").click();
  await setImmediate();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].body, {
    providers: { ollama: { api_key: { set: "ol_valid_key_5678" } } },
  });
  assert.equal(input.value, "");
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Key saved" });
  assert.equal(limits.hidden, false);

  // 3. Toggle model chip sends providers.ollama.enabled_models
  const chips = card.querySelectorAll(".m-chip");
  chips[0].click();
  await setImmediate();
  assert.deepEqual(calls[2].body, {
    providers: {
      ollama: {
        enabled_models: [
          "deepseek-v4-pro:0813",
          "deepseek-v4.1-flash:1017",
          "gemma4:31b",
          "glm-5.3",
          "kimi-k3.1-pro",
        ],
      },
    },
  });

  // 4. 2-click Clear removes key & hides limits
  button("Clear").click();
  button("Confirm clear").click();
  await setImmediate();
  assert.deepEqual(calls[3].body, { providers: { ollama: { api_key: "clear" } } });
  assert.equal(limits.hidden, true);
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Key cleared" });
});

test("Ollama Test refreshes Usage limits on ok:true and ok:false (429) while discarding overlapping stale polls", async (t) => {
  const testCall = Promise.withResolvers<Response>();
  const preTestPoll = Promise.withResolvers<Response>();
  let settingsReads = 0;
  let testCalls = 0;
  const testReplies = [
    Response.json({ ok: true, message: "Connected \u00b7 Ollama Cloud" }),
    Response.json({ ok: false, message: "Ollama Cloud rate limit exceeded (HTTP 429)" }),
  ];

  const { env, button, remainingPct, visibleFeedback } = await mountOllamaPanel(
    t,
    (path, init) => {
      if (path === "/_api/test_connection") {
        assert.deepEqual(JSON.parse(String(init?.body ?? "{}")), { provider: "ollama" });
        testCalls += 1;
        if (testCalls === 1) return testReplies[0];
        if (testCalls === 2) return testReplies[1];
        return testCall.promise;
      }
      assert.equal(path, "/_api/get_settings");
      settingsReads += 1;
      if (settingsReads === 1) return snapshot(true, 16.0);
      if (settingsReads === 2) return snapshot(true, 10.0);
      if (settingsReads === 3) return snapshot(true, 2.0);
      if (settingsReads === 4) return preTestPoll.promise;
      return snapshot(true, 8.0);
    },
  );

  assert.equal(remainingPct(), "80");

  // 1. Healthy Test refreshes balance & keeps inline ok feedback
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.equal(remainingPct(), "50");
  assert.deepEqual(visibleFeedback(), {
    kind: "inline",
    text: "Connected \u00b7 Ollama Cloud",
  });

  // 2. 429 Test still refreshes balance & preserves error feedback
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.equal(remainingPct(), "10");
  assert.deepEqual(visibleFeedback(), {
    kind: "line",
    text: "Ollama Cloud rate limit exceeded (HTTP 429)",
  });

  // 3. Overlapping pre-test background poll is discarded after Test completes
  button("Test").click();
  env.flushTimers();
  assert.equal(settingsReads, 4);

  testCall.resolve(Response.json({ ok: true, message: "Connected \u00b7 Ollama Cloud" }));
  await setImmediate();
  await setImmediate();
  assert.equal(settingsReads, 5);
  assert.equal(remainingPct(), "40");

  preTestPoll.resolve(snapshot(true, 16.0));
  await setImmediate();
  assert.equal(remainingPct(), "40", "older pre-test poll must not overwrite post-test balance");
});
