import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, it, type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { DEFAULT_CODEX_CONFIG } from "../src/catalogs.ts";
import { parseRedactedCodexConfig } from "../src/codex_decoders.ts";
import type { SettingsSnapshot } from "../src/types.ts";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";
import { createSettingsHarness, loadActiveSnapshot, makeState } from "./helpers/fixtures.ts";

const activeFixture = JSON.parse(
  readFileSync(new URL("./fixtures/settings_snapshot_active.json", import.meta.url), "utf8"),
);

function codexSnapshot(opts: {
  authenticated?: boolean;
  pending?: boolean;
  compactionWindow?: number | null;
  lsCatalogRefreshed?: boolean;
} = {}): Record<string, unknown> {
  const {
    authenticated = true,
    pending = false,
    compactionWindow = null,
    lsCatalogRefreshed = false,
  } = opts;
  const codex: Record<string, unknown> = {
    ...activeFixture.config.providers.codex,
    authenticated,
  };
  if (compactionWindow !== null) {
    codex.compaction_window = compactionWindow;
  }
  return {
    ...activeFixture,
    codex_login_pending: pending,
    ls_catalog_refreshed: lsCatalogRefreshed,
    config: {
      ...activeFixture.config,
      providers: {
        ...activeFixture.config.providers,
        codex,
      },
    },
  };
}

async function mountCodexCompactionPanel(
  t: TestContext,
  handler: (path: string, init?: RequestInit) => Response | Promise<Response>,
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
  t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
    if (path === "/_api/get_opencode_go") {
      return Response.json({
        api_key_configured: false,
        api_key_hint: null,
        enabled_models: [],
        supported_models: [],
      });
    }
    return handler(path, init);
  });

  mounted = mountApp();
  assert.ok(mounted);
  await setImmediate();
  await setImmediate();
  root.querySelector("#tab-settings")!.click();
  const card = root.querySelector('[data-provider="codex"]')!;
  const ctxSec = card.querySelector(".codex-ctx-sec")!;
  const ctxBtns = () => ctxSec.querySelectorAll(".codex-ctx-opt");
  const ctxStatus = () => ctxSec.querySelector(".sec-count")!;
  return { env, root, card, ctxSec, ctxBtns, ctxStatus };
}

describe("Codex compaction window decoder & view", () => {
  it("parseRedactedCodexConfig omits absent/null compaction_window, preserves valid integers, and fails closed on invalid values", () => {
    const base = { ...DEFAULT_CODEX_CONFIG };

    const omitted = parseRedactedCodexConfig(base);
    assert.deepEqual(omitted, DEFAULT_CODEX_CONFIG);
    assert.equal("compaction_window" in (omitted as object), false);

    const nulled = parseRedactedCodexConfig({ ...base, compaction_window: null });
    assert.deepEqual(nulled, DEFAULT_CODEX_CONFIG);
    assert.equal("compaction_window" in (nulled as object), false);

    for (const valid of [258_000, 300_000, 500_000, 783_700, Number.MAX_SAFE_INTEGER]) {
      const parsed = parseRedactedCodexConfig({ ...base, compaction_window: valid });
      assert.ok(parsed);
      assert.equal(parsed.compaction_window, valid);
    }

    for (const invalid of [
      "500000",
      0,
      -1,
      258_000.5,
      500_000.5,
      Number.MAX_SAFE_INTEGER + 1,
      Number.NaN,
      Number.POSITIVE_INFINITY,
      true,
      {},
    ]) {
      assert.equal(
        parseRedactedCodexConfig({ ...base, compaction_window: invalid }),
        null,
        `expected null for invalid compaction_window ${String(invalid)}`,
      );
    }
  });

  it("renders 3 compaction options only when signed in & not pending, and shows (i) tooltip on hover/focus", (t) => {
    const env = installFakeDom();
    t.after(() => env.teardown());
    const { root, view, calls, tooltip } = createSettingsHarness(env);
    t.after(() => tooltip.destroy());

    const active = loadActiveSnapshot();
    const signedInSnap: SettingsSnapshot = {
      ...active,
      codex_login_pending: false,
      config: {
        ...active.config,
        providers: {
          ...active.config.providers,
          codex: { ...active.config.providers.codex, authenticated: true },
        },
      },
    };

    // Signed out -> hidden
    view.update(makeState({ snapshot: active }));
    const card = root.querySelector('[data-provider="codex"]')!;
    const ctxSec = card.querySelector(".codex-ctx-sec")!;
    assert.equal(ctxSec.hidden, true);

    // Pending sign-in -> hidden
    view.update(
      makeState({
        snapshot: { ...signedInSnap, codex_login_pending: true },
      }),
    );
    assert.equal(ctxSec.hidden, true);

    // Signed in & not pending -> visible with 3 presets (258k Recommended, 500k Medium, 784k Max)
    view.update(makeState({ snapshot: signedInSnap }));
    assert.equal(ctxSec.hidden, false);
    const radiogroup = ctxSec.querySelector('[role="radiogroup"]')!;
    assert.equal(radiogroup.getAttribute("aria-labelledby"), "codex-ctx-label");
    assert.equal(ctxSec.querySelector("#codex-ctx-label")?.textContent, "Context window");
    assert.equal(ctxSec.querySelector(".sec-count")?.textContent, "Compacts at 258k");

    const opts = ctxSec.querySelectorAll(".codex-ctx-opt");
    assert.deepEqual(
      opts.map((btn) => [
        btn.getAttribute("role"),
        btn.dataset.codexCtx,
        btn.querySelector(".codex-ctx-val")?.textContent,
        btn.querySelector(".tag-brand, .codex-ctx-sub")?.textContent,
        btn.getAttribute("aria-checked"),
      ]),
      [
        ["radio", "258000", "258k", "Recommended", "true"],
        ["radio", "500000", "500k", "Medium", "false"],
        ["radio", "783700", "784k", "Max", "false"],
      ],
    );

    // (i) info button tooltip appears on hover/focus and explains 258k default
    const infoBtn = ctxSec.querySelector(".codex-ctx-info-btn")!;
    assert.equal(infoBtn.getAttribute("aria-label"), "Codex context window details");
    infoBtn.dispatchEvent(new FakeEvent("mouseenter"));
    const tipNode = env.document.getElementById("model-tooltip")!;
    assert.equal(tipNode.classList.contains("visible"), true);
    assert.match(tipNode.textContent, /258k/);
    infoBtn.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tipNode.classList.contains("visible"), false);

    infoBtn.dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipNode.classList.contains("visible"), true);
    assert.match(tipNode.textContent, /258k/);
    infoBtn.dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipNode.classList.contains("visible"), false);

    // Clicking options and arrow keys forward token selection
    opts[1].click();
    assert.equal(calls.at(-1), "codexCompaction:500000");

    opts[1].focus();
    radiogroup.dispatchEvent(new FakeEvent("keydown", { key: "ArrowRight" }));
    assert.equal(env.document.activeElement, opts[2]);
    assert.equal(calls.at(-1), "codexCompaction:783700");
  });

  it("saves 500k/784k via save_settings, locks during writeBusy, shows Saved/Compacts at, sets catalogRefreshReminder, and clears feedback on disconnect/auth drop", async (t) => {
    let currentWindow: number | null = null;
    let authenticated = true;
    let saveGate: ReturnType<typeof Promise.withResolvers<Response>> | null = null;
    const savedBodies: Array<Record<string, unknown>> = [];

    const { env, root, card, ctxBtns, ctxStatus } = await mountCodexCompactionPanel(t, (path, init) => {
      if (path === "/_api/get_settings") {
        return Response.json(codexSnapshot({ authenticated, compactionWindow: currentWindow }));
      }
      if (path === "/_api/save_settings") {
        const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        savedBodies.push(body);
        if (saveGate) return saveGate.promise;
        const win = (body.providers as { codex?: { compaction_window?: number } })?.codex?.compaction_window ?? null;
        currentWindow = win;
        return Response.json(
          codexSnapshot({ authenticated: true, compactionWindow: win, lsCatalogRefreshed: true }),
        );
      }
      if (path === "/_api/disconnect_codex") {
        authenticated = false;
        return Response.json(codexSnapshot({ authenticated: false, compactionWindow: currentWindow }));
      }
      throw new Error(`unexpected path: ${path}`);
    });

    assert.equal(ctxStatus().textContent, "Compacts at 258k");

    // Clicking the already-selected 258k preset is a no-op.
    ctxBtns()[0].click();
    await setImmediate();
    assert.equal(savedBodies.length, 0);

    // Click 500k while gating the response to verify writeBusy disables all radio buttons.
    saveGate = Promise.withResolvers<Response>();
    ctxBtns()[1].click();
    assert.ok(ctxBtns().every((btn) => btn.disabled), "compaction buttons must disable during writeBusy");
    assert.equal(savedBodies.length, 1);
    assert.deepEqual(savedBodies[0], { providers: { codex: { compaction_window: 500_000 } } });

    currentWindow = 500_000;
    saveGate.resolve(
      Response.json(
        codexSnapshot({ authenticated: true, compactionWindow: 500_000, lsCatalogRefreshed: true }),
      ),
    );
    saveGate = null;
    await setImmediate();
    await setImmediate();

    assert.ok(ctxBtns().every((btn) => !btn.disabled));
    assert.equal(ctxBtns()[1].getAttribute("aria-checked"), "true");
    assert.equal(ctxStatus().textContent, "Saved · 500k");
    assert.equal(ctxStatus().classList.contains("ok"), true);
    assert.match(root.querySelector(".banner-slot")?.textContent ?? "", /Reload Antigravity/);

    // Auto-dismiss timer restores steady-state lowercase `k` label.
    env.flushTimers();
    await setImmediate();
    assert.equal(ctxStatus().textContent, "Compacts at 500k");
    assert.equal(ctxStatus().classList.contains("ok"), false);

    // Click 784k (783_700) -> saves, shows Saved · 784k, then disconnect clears codexCompactionFeedback.
    ctxBtns()[2].click();
    await setImmediate();
    await setImmediate();
    assert.deepEqual(savedBodies[1], { providers: { codex: { compaction_window: 783_700 } } });
    assert.equal(ctxBtns()[2].getAttribute("aria-checked"), "true");
    assert.equal(ctxStatus().textContent, "Saved · 784k");

    const btns = card.querySelectorAll("button");
    btns.find((b) => b.textContent === "Sign out")!.click();
    btns.find((b) => b.textContent === "Confirm sign out")!.click();
    await setImmediate();
    await setImmediate();

    // Sign back in via polled snapshot -> stale "Saved · 784k" feedback must be cleared.
    authenticated = true;
    env.flushTimers();
    await setImmediate();
    assert.equal(ctxStatus().textContent, "Compacts at 784k");
    assert.equal(ctxStatus().classList.contains("ok"), false);

    // Also verify external `authenticated -> false` poll clears any active compaction feedback.
    ctxBtns()[1].click();
    await setImmediate();
    await setImmediate();
    assert.equal(ctxStatus().textContent, "Saved · 500k");
    authenticated = false;
    env.flushTimers();
    await setImmediate();
    authenticated = true;
    env.flushTimers();
    await setImmediate();
    assert.equal(ctxStatus().textContent, "Compacts at 500k");
    assert.equal(ctxStatus().classList.contains("ok"), false);
  });

  it("displays custom non-preset compaction_window cleanly, ignores rapid in-flight clicks, and recovers from save errors", async (t) => {
    let currentWindow: number | null = 300_000;
    let saveGate: ReturnType<typeof Promise.withResolvers<Response>> | null = null;
    let failNextSave = false;
    const savedBodies: Array<Record<string, unknown>> = [];

    const { ctxSec, ctxBtns, ctxStatus } = await mountCodexCompactionPanel(t, (path, init) => {
      if (path === "/_api/get_settings") {
        return Response.json(codexSnapshot({ authenticated: true, compactionWindow: currentWindow }));
      }
      if (path === "/_api/save_settings") {
        const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        savedBodies.push(body);
        if (saveGate) return saveGate.promise;
        if (failNextSave) {
          failNextSave = false;
          return Response.json({ error: "codex.compaction_window invalid" }, { status: 400 });
        }
        const win = (body.providers as { codex?: { compaction_window?: number } })?.codex?.compaction_window ?? null;
        currentWindow = win;
        return Response.json(
          codexSnapshot({ authenticated: true, compactionWindow: win, lsCatalogRefreshed: true }),
        );
      }
      throw new Error(`unexpected path: ${path}`);
    });

    // Non-preset custom value (300_000) renders "Compacts at 300k" with all 3 radios unchecked.
    assert.equal(ctxStatus().textContent, "Compacts at 300k");
    assert.deepEqual(
      ctxBtns().map((btn) => btn.getAttribute("aria-checked")),
      ["false", "false", "false"],
    );

    // Rapid in-flight invocation: second dispatch while save is pending must be ignored.
    saveGate = Promise.withResolvers<Response>();
    ctxBtns()[0].click();
    assert.equal(savedBodies.length, 1);
    ctxBtns()[2].dispatchEvent(new FakeEvent("click"));
    await setImmediate();
    assert.equal(savedBodies.length, 1, "in-flight save must ignore concurrent compaction selection");

    currentWindow = 258_000;
    saveGate.resolve(
      Response.json(
        codexSnapshot({ authenticated: true, compactionWindow: 258_000, lsCatalogRefreshed: true }),
      ),
    );
    saveGate = null;
    await setImmediate();
    await setImmediate();
    assert.deepEqual(savedBodies[0], { providers: { codex: { compaction_window: 258_000 } } });
    assert.equal(ctxBtns()[0].getAttribute("aria-checked"), "true");
    assert.equal(ctxStatus().textContent, "Saved · 258k");

    // Failed save surfaces inline error inside codex-ctx-sec and recovers on next valid click.
    failNextSave = true;
    ctxBtns()[1].click();
    await setImmediate();
    await setImmediate();
    const errEl = ctxSec.querySelector(".status-line.err")!;
    assert.equal(errEl.hidden, false);
    assert.match(errEl.textContent, /codex\.compaction_window invalid/);
    assert.equal(ctxStatus().textContent, "Compacts at 258k");
    assert.equal(ctxStatus().classList.contains("ok"), false);

    ctxBtns()[2].click();
    await setImmediate();
    await setImmediate();
    assert.equal(errEl.hidden, true);
    assert.equal(ctxBtns()[2].getAttribute("aria-checked"), "true");
    assert.equal(ctxStatus().textContent, "Saved · 784k");
  });
});
