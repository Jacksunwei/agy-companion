import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const mainUrl = new URL("../src/main.ts", import.meta.url).href;

test("confirmed Codex sign-out removes cached quota even when the response is lost", async (t) => {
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

  const base = JSON.parse(readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"));
  const disconnect = Promise.withResolvers<Response>();
  const staleRefresh = Promise.withResolvers<Response>();
  let authenticated = true;
  let settingsReads = 0;
  const calls: string[] = [];
  const snapshot = (signedIn: boolean) => Response.json({
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        codex: { ...base.config.providers.codex, authenticated: signedIn },
      },
    },
    codex_usage_limits: signedIn
      ? { five_hour: { used_percent: 26, observed_at_ms: Date.now() } }
      : null,
  });
  t.mock.method(globalThis, "fetch", async (path: string) => {
    calls.push(path);
    if (path === "/_api/disconnect_codex") return disconnect.promise;
    assert.equal(path, "/_api/get_settings");
    settingsReads += 1;
    if (settingsReads === 2) return staleRefresh.promise;
    return snapshot(authenticated);
  });

  // The production entry point mounts the real UI; Node does not render its stylesheet.
  const hooks = registerHooks({
    resolve(specifier, context, nextResolve) {
      if (context.parentURL === mainUrl && specifier === "./style.css") {
        return { url: "data:text/javascript,", shortCircuit: true };
      }
      return nextResolve(specifier, context);
    },
  });
  try {
    await import(mainUrl);
  } finally {
    hooks.deregister();
  }
  await setImmediate();
  root.querySelector("#tab-settings")!.click();
  const card = root.querySelector('[data-provider="codex"]')!;
  const limits = card.querySelector("section[aria-labelledby=codex-limits-title]")!;
  const button = (label: string) => card.querySelectorAll("button").find((node) => node.textContent === label)!;
  const remaining = () => limits.querySelector("progress")?.getAttribute("value");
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
