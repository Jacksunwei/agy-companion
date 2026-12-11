import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const base = JSON.parse(readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"));

function snapshot(signedIn: boolean, usedPercent = 26): Response {
  return Response.json({
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        codex: { ...base.config.providers.codex, authenticated: signedIn },
      },
    },
    codex_usage_limits: signedIn
      ? { five_hour: { used_percent: usedPercent, observed_at_ms: Date.now() } }
      : null,
  });
}

async function mountCodexPanel(t: TestContext, respond: (path: string) => Response | Promise<Response>) {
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
  t.mock.method(globalThis, "fetch", async (path: string) => {
    if (path === "/_api/get_opencode_go") return Response.json({ api_key_configured: false, api_key_hint: null, enabled_models: [], supported_models: [] });
    return respond(path);
  });

  // The production entry point mounts a fresh panel; Node does not render its stylesheet.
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
  const card = root.querySelector('[data-provider="codex"]')!;
  const limits = card.querySelector("section[aria-labelledby=codex-limits-title]")!;
  const button = (label: string) => card.querySelectorAll("button").find((node) => node.textContent === label)!;
  const remaining = () => limits.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow");
  return { env, hostEvents, limits, button, remaining };
}

test("keeps last-known Codex quota on a transient Settings poll failure and updates it on recovery", async (t) => {
  const replies = [
    snapshot(true),
    Response.json({ error: "Settings temporarily unavailable" }, { status: 500 }),
    snapshot(true, 31),
    Response.json({ error: "Session expired" }, { status: 401 }),
  ];
  const { env, limits, remaining } = await mountCodexPanel(t, (path) => {
    assert.equal(path, "/_api/get_settings");
    const reply = replies.shift();
    assert.ok(reply, "unexpected Settings request");
    return reply;
  });
  assert.equal(remaining(), "74");

  env.flushTimers();
  await setImmediate();
  assert.equal(replies.length, 2, "the failed poll completed");
  assert.equal(limits.hidden, false);
  assert.equal(remaining(), "74", "the last known quota survives a transient failure");

  env.flushTimers();
  await setImmediate();
  assert.equal(remaining(), "69", "the next successful poll replaces the cached quota");

  env.flushTimers();
  await setImmediate();
  assert.equal(replies.length, 0);
  assert.equal(limits.hidden, true, "session expiry still hides quota");
});

test("confirmed Codex sign-out removes cached quota even when the response is lost", async (t) => {
  const disconnect = Promise.withResolvers<Response>();
  const staleRefresh = Promise.withResolvers<Response>();
  let authenticated = true;
  let settingsReads = 0;
  const calls: string[] = [];
  const { env, hostEvents, limits, button, remaining } = await mountCodexPanel(t, (path) => {
    calls.push(path);
    if (path === "/_api/disconnect_codex") return disconnect.promise;
    assert.equal(path, "/_api/get_settings");
    settingsReads += 1;
    if (settingsReads === 2) return staleRefresh.promise;
    return snapshot(authenticated);
  });
  assert.equal(remaining(), "74");

  button("Sign out").click();
  assert.equal(remaining(), "74", "opening the confirmation does not sign out");
  button("Confirm sign out").click();
  assert.equal(remaining(), undefined, "quota clears before awaiting the mutation");
  env.flushTimers(); // A scheduled background poll cannot start during the write.
  assert.deepEqual(calls, ["/_api/get_settings", "/_api/disconnect_codex"]);
  hostEvents.dispatchEvent(Object.assign(new FakeEvent("message"), { data: { type: "companion-refresh" } }));
  assert.equal(calls.at(-1), "/_api/get_settings");

  authenticated = false;
  disconnect.resolve(Response.json({ error: "Snapshot unavailable" }, { status: 500 }));
  await setImmediate();
  assert.equal(remaining(), undefined, "the failed response cannot restore prior quota");

  staleRefresh.resolve(snapshot(true)); // A read started before the sign-out committed.
  await setImmediate();
  assert.equal(remaining(), undefined, "an overlapping read cannot restore prior quota");

  env.flushTimers();
  await setImmediate();
  assert.deepEqual(calls, [
    "/_api/get_settings", "/_api/disconnect_codex", "/_api/get_settings", "/_api/get_settings",
  ]);
  assert.equal(limits.hidden, true);
  assert.equal(button("Sign out").hidden, true, "normal polling reconciles the signed-out state");
});
