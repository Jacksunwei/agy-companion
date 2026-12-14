import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, test, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import * as releaseBridge from "../src/dev_debug/bridge.release.ts";
import { parseDebugConfigStatus } from "../src/dev_debug/decoders.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";

const activeSnapshot = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

interface RecordedRequest {
  url: string;
  headers: Record<string, string>;
  body: Record<string, unknown>;
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function setupAppEnv(
  t: TestContext,
  opts: { search: string; protocol?: string },
  responder: (url: string, body: Record<string, unknown>, req: RecordedRequest) => Response | Promise<Response>,
) {
  const env = installFakeDom();
  let mounted: ReturnType<typeof mountApp> = null;
  t.after(() => {
    mounted?.destroy();
    env.teardown();
  });

  const hostEvents = env.document.createElement("div");
  const url = `${opts.protocol ?? "https:"}//example.test/${opts.search}`;
  Object.assign(env.window, {
    location: new URL(url),
    addEventListener: hostEvents.addEventListener.bind(hostEvents),
    removeEventListener: hostEvents.removeEventListener.bind(hostEvents),
  });

  const root = env.document.createElement("div");
  root.id = "app";
  env.document.body.append(root);

  const requests: RecordedRequest[] = [];
  t.mock.method(globalThis, "fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const reqUrl = typeof input === "string" ? input : input.toString();
    const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
    const req: RecordedRequest = {
      url: reqUrl,
      headers: (init?.headers ?? {}) as Record<string, string>,
      body,
    };
    requests.push(req);
    if (reqUrl === "/_api/get_settings") {
      return Response.json(activeSnapshot);
    }
    if (reqUrl === "/_api/get_opencode_go") {
      return Response.json({
        api_key_configured: false,
        api_key_hint: null,
        enabled_models: [],
        supported_models: [],
      });
    }
    return responder(reqUrl, body, req);
  });

  return {
    env,
    root,
    requests,
    mount: (devDebug?: boolean) => {
      mounted = mountApp(devDebug === undefined ? undefined : { devDebug });
      assert.ok(mounted);
      return mounted;
    },
  };
}

describe("parseDebugConfigStatus decoder boundaries", () => {
  test("parses valid payloads and rejects invalid boundaries", () => {
    assert.deepEqual(
      parseDebugConfigStatus({
        enabled: true,
        ttl_secs: 86_400,
        config_path: "/tmp/cfg/debug.json",
        cache_dir: "/tmp/data/debug",
      }),
      {
        enabled: true,
        ttl_secs: 86_400,
        config_path: "/tmp/cfg/debug.json",
        cache_dir: "/tmp/data/debug",
      },
    );

    for (const invalid of [
      null,
      [],
      "bad",
      { enabled: "true", ttl_secs: 60, config_path: "/a", cache_dir: "/b" },
      { enabled: true, ttl_secs: 0, config_path: "/a", cache_dir: "/b" },
      { enabled: true, ttl_secs: -10, config_path: "/a", cache_dir: "/b" },
      { enabled: true, ttl_secs: 1.5, config_path: "/a", cache_dir: "/b" },
      { enabled: true, ttl_secs: 60, config_path: "", cache_dir: "/b" },
      { enabled: true, ttl_secs: 60, config_path: "/a", cache_dir: "   " },
    ]) {
      assert.equal(parseDebugConfigStatus(invalid), null);
    }
  });
});

describe("dev-debug footer toggle", () => {
  test("renders Debug switch before .footer-ram, toggles state with busy lockout, updates tooltip, and cleans up", async (t) => {
    let currentEnabled = false;
    let deferredSet: ReturnType<typeof createDeferred<Response>> | null = null;
    const cacheDir = "/tmp/isolated-runtime/debug";

    const ctx = setupAppEnv(t, { search: "?token=tok-dev-debug" }, async (url, body) => {
      if (url === "/_api/get_debug_config") {
        return Response.json({
          enabled: currentEnabled,
          ttl_secs: 86_400,
          config_path: "/tmp/isolated-cfg/debug.json",
          cache_dir: cacheDir,
        });
      }
      if (url === "/_api/set_debug_config") {
        if (deferredSet) {
          return deferredSet.promise;
        }
        currentEnabled = Boolean(body.enabled);
        return Response.json({
          enabled: currentEnabled,
          ttl_secs: 86_400,
          config_path: "/tmp/isolated-cfg/debug.json",
          cache_dir: cacheDir,
        });
      }
      return Response.json({ error: `unexpected ${url}` }, { status: 404 });
    });

    const mounted = ctx.mount(true);
    await setImmediate();

    const footer = ctx.root.querySelector("footer.status-bar")!;
    const toggle = footer.querySelector("button.dev-debug-toggle")!;
    assert.ok(toggle);
    assert.equal(toggle.getAttribute("role"), "switch");
    assert.equal(toggle.getAttribute("aria-checked"), "false");
    assert.equal(toggle.classList.contains("is-on"), false);
    assert.equal(toggle.disabled, false);
    assert.equal(toggle.title, "");

    // Hovering opens the custom concise tooltip without the raw cache path.
    toggle.dispatchEvent(new FakeEvent("mouseenter"));
    const tooltip = ctx.root.querySelector("#model-tooltip")!;
    assert.ok(tooltip);
    assert.equal(tooltip.classList.contains("visible"), true);
    assert.equal(tooltip.querySelector(".tip-title span")?.textContent, "LLM Debug Cache");
    assert.equal(tooltip.querySelector(".tip-id")?.textContent, "OFF");
    assert.equal(
      tooltip.querySelector(".tip-desc")?.textContent,
      "Save redacted LLM requests & responses locally (auto-deleted after 24h).",
    );
    assert.equal(tooltip.textContent?.includes(cacheDir), false);

    const childClasses = footer.children.map((c) => c.className);
    assert.equal(childClasses[0], "status-trigger");
    assert.ok(childClasses[1].includes("dev-debug-toggle"));
    assert.ok(childClasses[2].includes("footer-ram"));
    assert.equal(childClasses[3], "footer-repo");

    const getReqs = ctx.requests.filter((r) => r.url === "/_api/get_debug_config");
    assert.equal(getReqs.length, 1);
    assert.equal(getReqs[0].headers["X-Sidecar-Token"], "tok-dev-debug");

    // Hold set_debug_config in flight to verify busy lockout against double-clicks.
    deferredSet = createDeferred<Response>();
    toggle.click();
    assert.equal(toggle.disabled, true);
    assert.equal(toggle.classList.contains("is-busy"), true);
    toggle.click();

    let setReqs = ctx.requests.filter((r) => r.url === "/_api/set_debug_config");
    assert.equal(setReqs.length, 1);
    assert.deepEqual(setReqs[0].body, { enabled: true });

    currentEnabled = true;
    deferredSet.resolve(
      Response.json({
        enabled: true,
        ttl_secs: 86_400,
        config_path: "/tmp/isolated-cfg/debug.json",
        cache_dir: cacheDir,
      }),
    );
    deferredSet = null;
    await setImmediate();

    assert.equal(toggle.disabled, false);
    assert.equal(toggle.classList.contains("is-busy"), false);
    assert.equal(toggle.classList.contains("is-on"), true);
    assert.equal(toggle.getAttribute("aria-checked"), "true");
    assert.equal(tooltip.classList.contains("visible"), true);
    assert.equal(tooltip.querySelector(".tip-id")?.textContent, "ON");
    assert.equal(
      tooltip.querySelector(".tip-desc")?.textContent,
      "Saving redacted LLM requests & responses locally (auto-deleted after 24h).",
    );

    toggle.dispatchEvent(new FakeEvent("blur"));
    assert.equal(tooltip.classList.contains("visible"), false);

    // Toggle back off.
    toggle.click();
    await setImmediate();
    setReqs = ctx.requests.filter((r) => r.url === "/_api/set_debug_config");
    assert.equal(setReqs.length, 2);
    assert.deepEqual(setReqs[1].body, { enabled: false });
    assert.equal(toggle.classList.contains("is-on"), false);
    assert.equal(toggle.getAttribute("aria-checked"), "false");

    mounted.destroy();
    assert.equal(ctx.root.querySelector("button.dev-debug-toggle"), null);
  });

  test("shows toast on network error and disables switch on 401 session expiration", async (t) => {
    let mode: "network" | "401" = "network";
    const ctx = setupAppEnv(t, { search: "?token=tok-err" }, async (url) => {
      if (url === "/_api/get_debug_config") {
        return Response.json({
          enabled: false,
          ttl_secs: 86_400,
          config_path: "/tmp/cfg/debug.json",
          cache_dir: "/tmp/data/debug",
        });
      }
      if (url === "/_api/set_debug_config") {
        if (mode === "network") {
          throw new TypeError("Failed to fetch");
        }
        return Response.json({ ok: false, error: "unauthorized" }, { status: 401 });
      }
      return Response.json({ error: "unexpected" }, { status: 404 });
    });

    ctx.mount(true);
    await setImmediate();

    const toggle = ctx.root.querySelector("button.dev-debug-toggle")!;
    const toast = ctx.root.querySelector(".host-toast")!;

    toggle.click();
    await setImmediate();
    assert.equal(toast.textContent, "Failed to fetch");
    assert.equal(toggle.disabled, false);
    assert.equal(toggle.getAttribute("aria-checked"), "false");

    mode = "401";
    toggle.click();
    await setImmediate();
    assert.equal(toast.textContent, "unauthorized");
    assert.equal(toggle.disabled, true);
    assert.equal(ctx.root.querySelector(".status-trigger")?.textContent, "Session expired");
  });

  test("disables switch and emits zero debug requests in standalone mode", async (t) => {
    const ctx = setupAppEnv(t, { search: "", protocol: "file:" }, () => {
      assert.fail("standalone mode must not issue fetch calls");
    });

    ctx.mount(true);
    await setImmediate();

    const toggle = ctx.root.querySelector("button.dev-debug-toggle")!;
    assert.ok(toggle);
    assert.equal(toggle.disabled, true);
    assert.equal(toggle.getAttribute("aria-checked"), "false");
    toggle.click();
    await setImmediate();
    assert.equal(ctx.requests.length, 0);
  });

  test("default mountApp() and bridge.release.ts emit zero debug calls or DOM", async (t) => {
    const ctx = setupAppEnv(t, { search: "?token=tok-release" }, (url) => {
      assert.fail(`unexpected debug call in default release mode: ${url}`);
    });

    ctx.mount();
    await setImmediate();

    assert.equal(ctx.root.querySelector("button.dev-debug-toggle"), null);
    assert.equal(
      ctx.requests.some((r) => r.url.includes("debug_config")),
      false,
    );

    assert.deepEqual(releaseBridge.DEV_DEBUG_TOOLS, []);
    const footer = ctx.root.querySelector("footer.status-bar")!;
    const none = releaseBridge.mountDevDebugFooterControl({
      footer: footer as unknown as HTMLElement,
      callTool: async () => ({ ok: false, error: "unused" }),
      isSidecarInteractive: () => true,
      onToast: () => {},
    });
    assert.equal(none, null);
  });
});
