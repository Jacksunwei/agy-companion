import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const base = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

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

async function mountCodexPanel(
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
  const card = root.querySelector('[data-provider="codex"]')!;
  const limits = card.querySelector("section[aria-labelledby=codex-limits-title]")!;
  const button = (label: string) =>
    card.querySelectorAll("button").find((node) => node.textContent === label)!;
  const remaining = () => limits.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow");
  const visibleFeedback = () => {
    const inline = card.querySelector(".prov-inline-status");
    if (inline && !inline.hidden) return { kind: "inline", text: inline.textContent };
    const line = card.querySelector(".status-line");
    if (line && !line.hidden) return { kind: "line", text: line.textContent };
    return null;
  };
  return { env, hostEvents, card, limits, button, remaining, visibleFeedback };
}

test("Codex Test refreshes Usage limits on ok:true and ok:false (429) while preserving feedback", async (t) => {
  const calls: string[] = [];
  const settingsReplies = [
    snapshot(true, 26),
    snapshot(true, 42),
    snapshot(true, 100),
  ];
  const testReplies = [
    Response.json({ ok: true, message: "Connected to OpenAI Codex" }),
    Response.json({ ok: false, message: "Rate limit exceeded (429)" }),
    Response.json({ error: "Sidecar unavailable" }, { status: 500 }),
  ];

  const { button, remaining, visibleFeedback } = await mountCodexPanel(t, (path, init) => {
    calls.push(path);
    if (path === "/_api/test_connection") {
      assert.deepEqual(JSON.parse(String(init?.body ?? "{}")), { provider: "codex" });
      const reply = testReplies.shift();
      assert.ok(reply, "unexpected test_connection request");
      return reply;
    }
    assert.equal(path, "/_api/get_settings");
    const reply = settingsReplies.shift();
    assert.ok(reply, "unexpected get_settings request");
    return reply;
  });

  assert.equal(remaining(), "74");

  // 1) Healthy test (ok: true) refreshes limits and keeps inline ok feedback intact.
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(calls, ["/_api/get_settings", "/_api/test_connection", "/_api/get_settings"]);
  assert.equal(remaining(), "58");
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Connected to OpenAI Codex" });

  // 2) Quota-exhausted test (ok: false, e.g. 429) still refreshes limits and keeps error feedback intact.
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(calls, [
    "/_api/get_settings",
    "/_api/test_connection",
    "/_api/get_settings",
    "/_api/test_connection",
    "/_api/get_settings",
  ]);
  assert.equal(remaining(), "0");
  assert.deepEqual(visibleFeedback(), { kind: "line", text: "Rate limit exceeded (429)" });

  // 3) Sidecar transport/HTTP failure on test_connection does NOT trigger get_settings.
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(calls, [
    "/_api/get_settings",
    "/_api/test_connection",
    "/_api/get_settings",
    "/_api/test_connection",
    "/_api/get_settings",
    "/_api/test_connection",
  ]);
  assert.equal(remaining(), "0");
  assert.deepEqual(visibleFeedback(), { kind: "line", text: "Sidecar unavailable" });
});

test("Codex Test does not clobber concurrent sign-out during test_connection or follow-up refresh", async (t) => {
  // Part A: Sign-out happens while follow-up get_settings is in flight.
  const followUpRefresh = Promise.withResolvers<Response>();
  const disconnect = Promise.withResolvers<Response>();
  let settingsReads = 0;
  const calls: string[] = [];

  const { button, limits, remaining, visibleFeedback } = await mountCodexPanel(t, (path) => {
    calls.push(path);
    if (path === "/_api/test_connection") {
      return Response.json({ ok: true, message: "Connected" });
    }
    if (path === "/_api/disconnect_codex") {
      return disconnect.promise;
    }
    assert.equal(path, "/_api/get_settings");
    settingsReads += 1;
    if (settingsReads === 1) return snapshot(true, 26);
    return followUpRefresh.promise;
  });

  assert.equal(remaining(), "74");
  button("Test").click();
  await setImmediate();
  assert.deepEqual(calls, ["/_api/get_settings", "/_api/test_connection", "/_api/get_settings"]);

  // User signs out while follow-up get_settings is still in flight.
  button("Sign out").click();
  button("Confirm sign out").click();
  assert.equal(remaining(), undefined);

  // Stale post-test get_settings resolves with authenticated: true & quota.
  followUpRefresh.resolve(snapshot(true, 10));
  await setImmediate();
  assert.equal(remaining(), undefined, "stale post-test refresh must not restore quota during sign-out");

  disconnect.resolve(snapshot(false));
  await setImmediate();
  assert.equal(limits.hidden, true);
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Signed out" });
});

test("Codex Test skips stale feedback and refresh when sign-out occurs while test_connection is in flight", async (t) => {
  const testCall = Promise.withResolvers<Response>();
  const calls: string[] = [];

  const { button, limits, remaining, visibleFeedback } = await mountCodexPanel(t, (path) => {
    calls.push(path);
    if (path === "/_api/test_connection") return testCall.promise;
    if (path === "/_api/disconnect_codex") return snapshot(false);
    assert.equal(path, "/_api/get_settings");
    return snapshot(true, 26);
  });

  button("Test").click();
  assert.deepEqual(calls, ["/_api/get_settings", "/_api/test_connection"]);

  // User signs out while test_connection is still pending.
  button("Sign out").click();
  button("Confirm sign out").click();
  await setImmediate();
  assert.equal(limits.hidden, true);
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Signed out" });

  // Stale test_connection resolves afterwards.
  testCall.resolve(Response.json({ ok: true, message: "Connected" }));
  await setImmediate();
  await setImmediate();
  assert.deepEqual(
    calls,
    ["/_api/get_settings", "/_api/test_connection", "/_api/disconnect_codex"],
    "stale test_connection must not trigger a post-sign-out get_settings",
  );
  assert.equal(remaining(), undefined);
  assert.equal(limits.hidden, true);
  assert.deepEqual(visibleFeedback(), { kind: "inline", text: "Signed out" });
});

test("Codex Test refreshes past an overlapping pre-test background poll and discards the stale poll", async (t) => {
  const testCall = Promise.withResolvers<Response>();
  const preTestPoll = Promise.withResolvers<Response>();
  let settingsReads = 0;

  const { env, button, remaining } = await mountCodexPanel(t, (path) => {
    if (path === "/_api/test_connection") return testCall.promise;
    assert.equal(path, "/_api/get_settings");
    settingsReads += 1;
    if (settingsReads === 1) return snapshot(true, 26);
    if (settingsReads === 2) return preTestPoll.promise;
    return snapshot(true, 55);
  });

  assert.equal(remaining(), "74");
  button("Test").click();

  // Background poll fires while test_connection is in flight.
  env.flushTimers();
  assert.equal(settingsReads, 2);

  // test_connection finishes and persists new quota (55% used -> 45% left).
  testCall.resolve(Response.json({ ok: true, message: "Connected" }));
  await setImmediate();
  await setImmediate();
  assert.equal(settingsReads, 3, "post-test refresh must not be skipped while a pre-test poll is in flight");
  assert.equal(remaining(), "45");

  // Older pre-test poll resolves later with stale quota (26% used -> 74% left).
  preTestPoll.resolve(snapshot(true, 26));
  await setImmediate();
  assert.equal(remaining(), "45", "older pre-test poll must not overwrite newer post-test quota");
});

test("Codex Test skips follow-up refresh if panel unmounts while test_connection is in flight", async (t) => {
  const testCall = Promise.withResolvers<Response>();
  const calls: string[] = [];

  const { hostEvents, button } = await mountCodexPanel(t, (path) => {
    calls.push(path);
    if (path === "/_api/test_connection") return testCall.promise;
    assert.equal(path, "/_api/get_settings");
    return snapshot(true, 26);
  });

  button("Test").click();
  assert.deepEqual(calls, ["/_api/get_settings", "/_api/test_connection"]);

  hostEvents.dispatchEvent(Object.assign(new FakeEvent("pagehide"), { persisted: false }));
  testCall.resolve(Response.json({ ok: true, message: "Connected" }));
  await setImmediate();
  await setImmediate();

  assert.deepEqual(calls, ["/_api/get_settings", "/_api/test_connection"]);
});
