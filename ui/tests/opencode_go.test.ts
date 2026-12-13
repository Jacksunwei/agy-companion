import assert from "node:assert/strict";
import fs from "node:fs";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { FakeEvent, installFakeDom, type FakeNode } from "./fake_dom.ts";
import { createTooltipController } from "../src/dom.ts";
import {
  createOpenCodeGoCard,
  formatUsageLine,
  OPENCODE_GO_KEY_PORTAL_URL,
  parseOpenCodeGoStatus,
  parseOpenCodeGoTestPayload,
  type OpenCodeGoStatus,
} from "../src/opencode_go.ts";

function status(configured: boolean, enabled: string[]): OpenCodeGoStatus {
  return {
    api_key_configured: configured,
    api_key_hint: configured ? "sk-o...1234" : null,
    enabled_models: enabled,
    supported_models: [
      { id: "glm-5.4", display_name: "GLM 5.4" },
      { id: "kimi-k3.1-pro", display_name: "Kimi K3.1 Pro" },
    ],
    ls_catalog_refreshed: false,
  };
}

test("parsers accept backend payloads and reject malformed ones", () => {
  assert.deepEqual(parseOpenCodeGoStatus(status(true, ["glm-5.4"])), status(true, ["glm-5.4"]));
  assert.equal(parseOpenCodeGoStatus({ enabled_models: [] }), null);
  const payload = parseOpenCodeGoTestPayload({
    ok: true,
    message: "Connected",
    usage: { rolling: { status: "ok", percent: 12 }, weekly: { status: "ok", percent: 100 } },
  });
  const withCacheWrite = parseOpenCodeGoStatus({
    api_key_configured: true,
    api_key_hint: null,
    enabled_models: [],
    supported_models: [
      { id: "claude-haiku-5-5", display_name: "Claude Haiku 5.5", cache_write_per_m: 0.125 },
    ],
  });
  assert.equal(withCacheWrite?.supported_models[0].cache_write_per_m, 0.125);
  assert.ok(payload);
  assert.equal(formatUsageLine(payload.usage), "Used: 5h 12% · Week 100% (limit reached)");
  assert.equal(parseOpenCodeGoTestPayload({ ok: "yes" }), null);

  const nonFinite = parseOpenCodeGoTestPayload({
    ok: true,
    message: "Connected",
    usage: {
      rolling: { status: "ok", percent: Number.NaN },
      weekly: { status: "ok", percent: Number.POSITIVE_INFINITY },
      monthly: { status: "ok", percent: Number.NEGATIVE_INFINITY },
    },
  });
  assert.ok(nonFinite);
  assert.deepEqual(nonFinite.usage, { rolling: null, weekly: null, monthly: null });

  const statusFixture = JSON.parse(
    fs.readFileSync(new URL("./fixtures/opencode_go_status.json", import.meta.url), "utf8"),
  ) as unknown;
  const parsedFixtureStatus = parseOpenCodeGoStatus(statusFixture);
  assert.ok(parsedFixtureStatus !== null);
  assert.equal(parsedFixtureStatus.api_key_configured, true);
  assert.equal(parsedFixtureStatus.api_key_hint, "sk-o...1234");
  assert.deepEqual(parsedFixtureStatus.enabled_models, ["glm-5.4", "kimi-k3.1-pro"]);
  assert.equal(parsedFixtureStatus.supported_models.length, 2);
  assert.equal(parsedFixtureStatus.supported_models[0].supports_vision, true);
  assert.equal(parsedFixtureStatus.supported_models[0].thinking, true);

  const testFixture = JSON.parse(
    fs.readFileSync(new URL("./fixtures/opencode_go_test.json", import.meta.url), "utf8"),
  ) as unknown;
  const parsedFixtureTest = parseOpenCodeGoTestPayload(testFixture);
  assert.ok(parsedFixtureTest !== null);
  assert.equal(parsedFixtureTest.ok, true);
  assert.equal(parsedFixtureTest.usage?.rolling?.percent, 25);
  assert.equal(parsedFixtureTest.usage?.weekly?.percent, 48);
  assert.equal(parsedFixtureTest.usage?.monthly?.percent, 100);
  assert.equal(
    formatUsageLine(parsedFixtureTest.usage),
    "Used: 5h 25% · Week 48% · Month 100% (limit reached)",
  );
});

test("card saves key, tests usage, toggles models and clears key", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const calls: Array<{ name: string; args: unknown }> = [];
  let current = status(false, ["glm-5.4"]);
  const opened: string[] = [];
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);
  const card = createOpenCodeGoCard({
    callTool: async (name, args, parser) => {
      calls.push({ name, args });
      if (name === "save_opencode_go") {
        const obj = args as { api_key?: { set?: string } | "clear"; enabled_models?: string[] };
        const key = obj.api_key;
        if (typeof key === "object" && key !== null && key.set) {
          current = status(true, current.enabled_models);
        }
        if (key === "clear") current = status(false, current.enabled_models);
        if (Array.isArray(obj.enabled_models)) {
          current = { ...current, enabled_models: obj.enabled_models };
        }
      }
      const raw =
        name === "test_opencode_go"
          ? { ok: true, message: "Connected", usage: { rolling: { status: "ok", percent: 40 } } }
          : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: (url) => opened.push(url),
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const button = (label: string) =>
    root.querySelectorAll("button").find((node) => node.textContent === label)!;
  const feedback = () => root.querySelector(".status-line")!.textContent;

  assert.equal(calls[0]?.name, "get_opencode_go");
  button("Get API key ↗").click();
  assert.deepEqual(opened, [OPENCODE_GO_KEY_PORTAL_URL]);

  const input = root.querySelector("#opencode-go-api-key")! as unknown as HTMLInputElement;
  assert.equal(button("Save").disabled, true);
  input.value = "  sk-opencode-test-1234 ";
  (input as unknown as { dispatchEvent(e: FakeEvent): void }).dispatchEvent(new FakeEvent("input"));
  assert.equal(button("Save").disabled, false);
  button("Save").click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(calls[1], {
    name: "save_opencode_go",
    args: { api_key: { set: "sk-opencode-test-1234" } },
  });
  assert.equal(calls[2]?.name, "test_opencode_go");
  assert.equal(feedback(), "Connected · Used: 5h 40%");
  assert.equal(input.value, "");

  const chips = root.querySelectorAll(".m-chip");
  assert.equal(chips.length, 2);
  assert.equal(chips[1]!.getAttribute("aria-checked"), "false");
  chips[1]!.focus();
  assert.equal(env.document.activeElement, chips[1]);
  chips[1]!.click();
  await setImmediate();
  assert.deepEqual(calls[3], {
    name: "save_opencode_go",
    args: { enabled_models: ["glm-5.4", "kimi-k3.1-pro"] },
  });
  assert.equal(root.querySelectorAll(".m-chip")[1], chips[1], "chip button is reused in place");
  assert.equal(env.document.activeElement, chips[1], "keyboard focus stays on toggled chip");
  assert.equal(chips[1]!.getAttribute("aria-checked"), "true");
  assert.equal(feedback(), "Models updated");

  // Feedback auto-dismisses on ok
  env.flushTimers();
  assert.equal(root.querySelector(".status-line")!.hidden, true, "ok feedback auto-dismisses");

  // Inline Clear confirm row supports Cancel and Confirm clear
  const confirmRow = root.querySelector(".confirm-row")!;
  assert.equal(confirmRow.hidden, true);
  button("Clear").click();
  assert.equal(confirmRow.hidden, false);
  const confirmClearBtn = confirmRow.querySelector(".btn-danger-solid")!;
  assert.equal(confirmClearBtn.textContent, "Confirm clear");
  confirmRow.querySelectorAll("button").find((node) => node.textContent === "Cancel")!.click();
  assert.equal(confirmRow.hidden, true);
  assert.equal(calls.length, 4, "Cancel closes confirm row without saving");

  button("Clear").click();
  assert.equal(confirmRow.hidden, false);
  confirmClearBtn.click();
  await setImmediate();
  assert.deepEqual(calls[4], { name: "save_opencode_go", args: { api_key: "clear" } });
  assert.equal(feedback(), "API key removed");
  assert.equal(confirmRow.hidden, true);
  assert.equal(root.querySelector(".divider")!.hidden, true, "models hidden when unconfigured");
  const countEl = root.querySelector(".sec-right.sec-count.num")!;
  assert.ok(countEl !== null, "count uses sec-right sec-count num");
  assert.equal(countEl.getAttribute("role"), "status");
});

test("card shows usage limit tiles like Codex and refreshes them quietly", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const calls: string[] = [];
  let current = status(true, ["glm-5.4"]);
  let usedRolling = 21;
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);
  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      calls.push(name);
      if (name === "save_opencode_go") current = status(false, current.enabled_models);
      const raw =
        name === "test_opencode_go"
          ? {
              ok: true,
              message: "Connected · OpenCode Go",
              usage: {
                rolling: { status: "ok", percent: usedRolling, resets_at: "2099-01-01T05:00:00Z" },
                weekly: { status: "ok", percent: 48 },
                monthly: { status: "rate-limited", percent: 100 },
              },
            }
          : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const section = () => root.querySelector(".codex-limits")!;
  const tiles = () => root.querySelectorAll(".codex-limit");
  assert.deepEqual(calls, ["get_opencode_go", "test_opencode_go"]);
  assert.equal(section().hidden, false);
  assert.equal(root.querySelector(".status-line")!.hidden, true, "usage loads silently");
  assert.deepEqual(
    tiles().map((tile) => tile.getAttribute("aria-valuenow")),
    ["79", "52", "0"],
  );
  assert.deepEqual(
    tiles().map((tile) => tile.getAttribute("aria-label")),
    ["5-hour limit remaining", "Weekly limit remaining", "Monthly limit remaining"],
  );
  assert.ok(root.querySelector(".quota-grid.cols-3") !== null, "3-tile grid uses cols-3");
  assert.ok(tiles()[2]!.className.includes("is-danger"));

  // A refresh right after the last load is throttled; Test always reloads.
  await card.refreshUsage();
  assert.equal(calls.length, 2);
  usedRolling = 60;
  root.querySelectorAll("button").find((node) => node.textContent === "Test")!.click();
  await setImmediate();
  assert.equal(tiles()[0]!.getAttribute("aria-valuenow"), "40");

  root.querySelectorAll("button").find((node) => node.textContent === "Clear")!.click();
  root.querySelectorAll("button").find((node) => node.textContent === "Confirm clear")!.click();
  await setImmediate();
  assert.equal(section().hidden, true, "no key, no limits");
});

test("refreshUsage retries initial status fetch after offline startup", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  let online = false;
  const calls: string[] = [];
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);
  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      calls.push(name);
      if (!online) return { ok: false, error: "offline" };
      const raw =
        name === "test_opencode_go"
          ? { ok: true, message: "Connected", usage: { rolling: { status: "ok", percent: 10 } } }
          : {
              api_key_configured: true,
              api_key_hint: "sk...9999",
              enabled_models: ["glm-5.4"],
              supported_models: [{ id: "glm-5.4", display_name: "GLM-5.4" }],
            };
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();
  assert.deepEqual(calls, ["get_opencode_go"]);

  online = true;
  await card.refreshUsage();
  assert.deepEqual(calls, ["get_opencode_go", "get_opencode_go", "test_opencode_go"]);
});

test("card collapses large 21+ model catalogs and preserves selected models", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const models = Array.from({ length: 21 }, (_, idx) => ({
    id: `model-${idx + 1}`,
    display_name: `Model ${idx + 1}`,
  }));
  let current: OpenCodeGoStatus = {
    api_key_configured: true,
    api_key_hint: "sk...1234",
    enabled_models: ["model-1", "model-19"],
    supported_models: models,
    ls_catalog_refreshed: false,
  };
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);
  const card = createOpenCodeGoCard({
    callTool: async (name, args, parser) => {
      const obj = args as { enabled_models?: string[] };
      if (name === "save_opencode_go" && Array.isArray(obj.enabled_models)) {
        current = { ...current, enabled_models: obj.enabled_models };
      }
      const raw = name === "test_opencode_go" ? { ok: true, message: "Connected", usage: null } : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  // Primary 8 + 1 enabled model outside the primary subset = 9 visible chips
  assert.equal(root.querySelectorAll(".m-chip").length, 9);
  const toggleBtn = root
    .querySelectorAll("button")
    .find((node) => node.textContent === "Show all 21 models")!;
  assert.ok(toggleBtn);
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "false");

  toggleBtn.click();
  assert.equal(root.querySelectorAll(".m-chip").length, 21);
  assert.equal(toggleBtn.textContent, "Show fewer");
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "true");

  toggleBtn.click();
  assert.equal(root.querySelectorAll(".m-chip").length, 9);
  assert.equal(toggleBtn.textContent, "Show all 21 models");
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "false");

  // Disabling all models shows .zero-models-note
  const activeChips = root
    .querySelectorAll(".m-chip")
    .filter((chip) => chip.getAttribute("aria-checked") === "true");
  for (const chip of activeChips) {
    chip.click();
    await setImmediate();
  }
  assert.equal(root.querySelector(".zero-models-note")!.hidden, false);
});

test("card respects canCall guard on refresh, refreshUsage, and keyInput.disabled", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  let allowed = false;
  const calls: string[] = [];
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);
  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      calls.push(name);
      const raw =
        name === "test_opencode_go"
          ? { ok: false, message: "Invalid key" }
          : status(false, []);
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
    canCall: () => allowed,
  });
  env.document.body.append(card.root as unknown as FakeNode);

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const input = root.querySelector("#opencode-go-api-key")! as unknown as HTMLInputElement;
  assert.equal(input.disabled, true);

  await card.refresh();
  await card.refreshUsage();
  assert.deepEqual(calls, [], "canCall=false blocks refresh and refreshUsage");

  allowed = true;
  card.update();
  assert.equal(input.disabled, false);
  await card.refresh();
  assert.deepEqual(calls, ["get_opencode_go"]);
});

test("model chips render unified tooltips on hover/focus and clean up via hideIfInside on re-render", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);

  let current: OpenCodeGoStatus = {
    api_key_configured: true,
    api_key_hint: "sk...1234",
    enabled_models: ["kimi-k3.1-pro", "beam-contributor"],
    supported_models: [
      {
        id: "kimi-k3.1-pro",
        display_name: "Kimi K3.1 Pro",
        publisher: "Moonshot AI",
        description: "Flagship agentic coding and long-horizon reasoning model.",
        supports_vision: true,
        thinking: true,
        context_window: 1_048_576,
      },
      {
        id: "beam-contributor",
        display_name: "Beam Contributor",
        publisher: "Reflection",
        training: true,
        context_window: 1_048_576,
      },
      {
        id: "unknown-model",
        display_name: "Unknown Model",
      },
    ],
    ls_catalog_refreshed: false,
  };

  const parsed = parseOpenCodeGoStatus(current);
  assert.deepEqual(parsed, current);

  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      if (name === "save_opencode_go") {
        current = { ...current, api_key_configured: false };
      }
      const raw =
        name === "test_opencode_go" ? { ok: true, message: "Connected", usage: null } : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const chips = root.querySelectorAll(".m-chip");
  assert.equal(chips.length, 3);
  for (const chip of chips) {
    assert.equal(chip.title, "", "plain browser title tooltip must be removed");
  }

  const tipEl = env.document.getElementById("model-tooltip")!;

  // 1. Full metadata chip on mouseenter
  chips[0]!.dispatchEvent(new FakeEvent("mouseenter"));
  assert.equal(tipEl.classList.contains("visible"), true);
  assert.equal(chips[0]!.getAttribute("aria-describedby"), "model-tooltip");
  assert.deepEqual(
    tipEl.children.map((c) => c.className),
    ["tip-title", "tip-sub", "tip-desc", "tip-meta num", "tip-price"],
  );
  assert.equal(tipEl.querySelector(".tip-title span")?.textContent, "Kimi K3.1 Pro");
  assert.equal(tipEl.querySelector(".tip-id")?.textContent, "kimi-k3.1-pro");
  assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Moonshot AI");
  assert.equal(
    tipEl.querySelector(".tip-desc")?.textContent,
    "Flagship agentic coding and long-horizon reasoning model.",
  );
  assert.equal(
    tipEl.querySelector(".tip-meta")?.textContent,
    "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenCode Go",
  );
  assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$2.00"));
  assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$10.00"));

  // mouseleave schedules hide
  chips[0]!.dispatchEvent(new FakeEvent("mouseleave"));
  env.flushTimers();
  assert.equal(tipEl.classList.contains("visible"), false);

  // 2. Training opt-in chip on focus + fallback description
  chips[1]!.dispatchEvent(new FakeEvent("focus"));
  assert.equal(tipEl.classList.contains("visible"), true);
  assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Reflection");
  assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Served via OpenCode Go.");
  assert.equal(
    tipEl.querySelector(".tip-meta")?.textContent,
    "1.05M context \u00b7 OpenCode Go \u00b7 Training opt-in",
  );
  // $0/$0 list price renders via formatListRatePerM as "$0.00" (no literal "Free" in tooltip price block).
  assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$0.00"));
  chips[1]!.dispatchEvent(new FakeEvent("blur"));
  assert.equal(tipEl.classList.contains("visible"), false);

  // 3. Minimal model omits .tip-sub and .tip-price when unavailable
  chips[2]!.dispatchEvent(new FakeEvent("mouseenter"));
  assert.equal(tipEl.classList.contains("visible"), true);
  assert.equal(tipEl.querySelector(".tip-sub"), null);
  assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Served via OpenCode Go.");
  assert.equal(tipEl.querySelector(".tip-meta")?.textContent, "1M context \u00b7 OpenCode Go");
  assert.equal(tipEl.querySelector(".tip-price"), null);

  // 4. Re-rendering with fewer models hides open tooltip via hideIfInside(chipStrip)
  current = {
    ...current,
    supported_models: current.supported_models.slice(0, 1),
    enabled_models: ["kimi-k3.1-pro"],
  };
  await card.refresh();
  assert.equal(tipEl.classList.contains("visible"), false);
});

test("card propagates busy via onBusyChange, bumps snapshotEpoch on mutations, and honors isExternalWriteBusy", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);

  let current = status(true, ["glm-5.4"]);
  let externalBusy = false;
  const busyEvents: boolean[] = [];
  let epochBumps = 0;
  const saveCall = Promise.withResolvers<void>();

  const card = createOpenCodeGoCard({
    callTool: async (name, args, parser) => {
      if (name === "save_opencode_go") {
        await saveCall.promise;
        if ("enabled_models" in args && Array.isArray(args.enabled_models)) {
          current = {
            ...current,
            enabled_models: args.enabled_models,
          };
        }
      }
      const raw =
        name === "test_opencode_go" ? { ok: true, message: "Connected", usage: null } : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
    isExternalWriteBusy: () => externalBusy,
    onBusyChange: (busy: boolean) => {
      busyEvents.push(busy);
    },
    bumpSnapshotEpoch: () => {
      epochBumps += 1;
    },
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const button = (label: string) =>
    root.querySelectorAll("button").find((node) => node.textContent === label)!;

  // External write lockout disables OpenCode Go mutation controls and re-enables when cleared
  externalBusy = true;
  card.update();
  assert.equal(button("Test").disabled, true);
  assert.equal(button("Replace").disabled, true);
  assert.equal(button("Clear").disabled, true);
  assert.equal(root.querySelectorAll(".m-chip")[0]!.disabled, true);

  externalBusy = false;
  card.update();
  assert.equal(button("Test").disabled, false);
  assert.equal(button("Replace").disabled, false);
  assert.equal(button("Clear").disabled, false);
  assert.equal(root.querySelectorAll(".m-chip")[0]!.disabled, false);

  // Toggling a model fires onBusyChange(true) + bumpSnapshotEpoch on start and onBusyChange(false) + bumpSnapshotEpoch on success
  const bumpsBeforeSave = epochBumps;
  root.querySelectorAll(".m-chip")[1]!.click();
  assert.deepEqual(busyEvents, [true]);
  assert.equal(epochBumps, bumpsBeforeSave + 1);

  saveCall.resolve();
  await setImmediate();
  assert.deepEqual(busyEvents, [true, false]);
  assert.equal(epochBumps, bumpsBeforeSave + 2);
});

test("resets busy, calls onBusyChange(false), and re-enables buttons if callTool rejects during save or test", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);

  const current = status(true, ["glm-5.4"]);
  const busyEvents: boolean[] = [];
  let rejectOp: "none" | "save" | "test" = "none";

  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      if (name === "save_opencode_go" && rejectOp === "save") {
        throw new Error("save transport failure");
      }
      if (name === "test_opencode_go" && rejectOp === "test") {
        throw new Error("test transport failure");
      }
      const raw =
        name === "test_opencode_go" ? { ok: true, message: "Connected", usage: null } : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
    onBusyChange: (busy: boolean) => {
      busyEvents.push(busy);
    },
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const button = (label: string) =>
    root.querySelectorAll("button").find((node) => node.textContent === label)!;

  // 1) save_opencode_go rejects -> busy resets, onBusyChange(false) fires, buttons re-enable, no unhandled rejection
  rejectOp = "save";
  root.querySelectorAll(".m-chip")[1]!.click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(busyEvents, [true, false]);
  assert.equal(button("Test").disabled, false);
  assert.equal(button("Replace").disabled, false);
  assert.equal(button("Clear").disabled, false);
  assert.equal(root.querySelectorAll(".m-chip")[1]!.disabled, false);

  // 2) test_opencode_go rejects -> busy resets, onBusyChange(false) fires, buttons re-enable
  rejectOp = "test";
  button("Test").click();
  await setImmediate();
  await setImmediate();
  assert.deepEqual(busyEvents, [true, false, true, false]);
  assert.equal(button("Test").disabled, false);
  assert.equal(button("Replace").disabled, false);
  assert.equal(button("Clear").disabled, false);
  assert.equal(root.querySelectorAll(".m-chip")[1]!.disabled, false);
});

test("Clear while editing hides keyRow, clears keyInput.value, and destroy() cancels feedback timer and hides tooltip/popover", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  t.after(tooltip.destroy);

  let current = status(true, ["glm-5.4"]);
  const card = createOpenCodeGoCard({
    callTool: async (name, args, parser) => {
      if (name === "save_opencode_go" && "api_key" in args && args.api_key === "clear") {
        current = status(false, current.enabled_models);
      }
      const raw =
        name === "test_opencode_go"
          ? {
              ok: true,
              message: "Connected",
              usage: { rolling: { status: "ok", percent: 25, resets_at: "2099-01-01T05:00:00Z" } },
            }
          : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const button = (label: string) =>
    root.querySelectorAll("button").find((node) => node.textContent === label)!;
  const keyRow = root.querySelector(".key-row")!;
  const confirmRow = root.querySelector(".confirm-row")!;
  const keyInput = root.querySelector("#opencode-go-api-key")! as unknown as HTMLInputElement;

  // Open Replace, type secret draft, then click Clear -> keyRow hides & keyInput clears cleanly
  button("Replace").click();
  assert.equal(keyRow.hidden, false);
  keyInput.value = "sk-opencode-unsubmitted-draft";
  (keyInput as unknown as { dispatchEvent(e: FakeEvent): void }).dispatchEvent(new FakeEvent("input"));

  button("Clear").click();
  assert.equal(confirmRow.hidden, false);
  assert.equal(keyRow.hidden, true, "Clear while editing must hide keyRow so both rows are never visible");
  assert.equal(keyInput.value, "", "Clear while editing must wipe keyInput.value");

  // Confirm clear -> unconfigured keyRow reappears with empty input
  confirmRow.querySelector(".btn-danger-solid")!.click();
  await setImmediate();
  assert.equal(keyRow.hidden, false);
  assert.equal(keyInput.value, "");
  assert.equal(root.querySelector(".status-line")!.hidden, false, "ok feedback is visible before destroy()");

  // Re-open configured card state to test tooltip/popover cleanup + pending timer cancellation on destroy()
  current = status(true, ["glm-5.4"]);
  await card.refresh();
  root.querySelectorAll(".m-chip")[1]!.click();
  await setImmediate();
  assert.equal(root.querySelector(".status-line")!.textContent, "Models updated");
  assert.ok(env.pendingTimerCount() >= 1, "ok feedback armed auto-dismiss timer");

  const chip = root.querySelectorAll(".m-chip")[0]!;
  chip.dispatchEvent(new FakeEvent("mouseenter"));
  const tipEl = env.document.getElementById("model-tooltip")!;
  assert.equal(tipEl.classList.contains("visible"), true);

  const tile = root.querySelector(".codex-limit")!;
  tile.dispatchEvent(new FakeEvent("mouseenter"));
  const quotaPop = env.document.getElementById("quota-popover")!;
  assert.equal(quotaPop.classList.contains("visible"), true);

  card.destroy();
  assert.equal(tipEl.classList.contains("visible"), false, "destroy() must hide model tooltip");
  assert.equal(quotaPop.classList.contains("visible"), false, "destroy() must hide quota popover");
  env.flushTimers();
  assert.equal(
    root.querySelector(".status-line")!.textContent,
    "Models updated",
    "destroy() must cancel pending feedbackTimer",
  );
});

test("destroy() while save or runTest is pending suppresses onBusyChange(false) and DOM mutations on late resolution", async (t) => {
  for (const op of ["save", "test"] as const) {
    const env = installFakeDom();
    t.after(env.teardown);
    const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
    t.after(tooltip.destroy);

    const busyEvents: boolean[] = [];
    let holdCall = false;
    const pendingCall = Promise.withResolvers<void>();
    const initial = status(true, ["glm-5.4"]);

    const card = createOpenCodeGoCard({
      callTool: async (name, _args, parser) => {
        if (
          holdCall &&
          ((op === "save" && name === "save_opencode_go") ||
            (op === "test" && name === "test_opencode_go"))
        ) {
          await pendingCall.promise;
        }
        const raw =
          name === "test_opencode_go"
            ? { ok: true, message: "Connected", usage: null }
            : op === "save" && holdCall
              ? status(true, ["glm-5.4", "kimi-k3.1-pro"])
              : initial;
        const data = parser(raw);
        return data === null ? { ok: false, error: "bad" } : { ok: true, data };
      },
      onOpenExternalUrl: () => {},
      tooltip,
      onBusyChange: (busy: boolean) => {
        busyEvents.push(busy);
      },
    });
    env.document.body.append(card.root as unknown as FakeNode);
    await card.refresh();

    const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
    const testBtn = root.querySelectorAll("button").find((node) => node.textContent === "Test")!;
    holdCall = true;
    busyEvents.length = 0;

    if (op === "save") {
      root.querySelectorAll(".m-chip")[1]!.click();
    } else {
      testBtn.click();
    }
    assert.deepEqual(busyEvents, [true]);
    const statusTextBeforeDestroy = root.querySelector(".status-line")!.textContent;
    const countBeforeDestroy = root.querySelector(".sec-count")!.textContent;

    card.destroy();
    pendingCall.resolve();
    await setImmediate();
    await setImmediate();

    assert.deepEqual(
      busyEvents,
      [true],
      `${op}: onBusyChange(false) must not fire after card.destroy()`,
    );
    assert.equal(root.querySelector(".status-line")!.textContent, statusTextBeforeDestroy);
    assert.equal(root.querySelector(".sec-count")!.textContent, countBeforeDestroy);
  }
});

test("quota tiles preserve #quota-popover and focused tile across identical polls and defer changed updates until hide/blur", async (t) => {
  let nowMs = Date.UTC(2026, 4, 15, 12, 0, 0);
  t.mock.method(Date, "now", () => nowMs);
  const env = installFakeDom();
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  let card: ReturnType<typeof createOpenCodeGoCard> | null = null;
  t.after(() => {
    card?.destroy();
    tooltip.destroy();
    env.teardown();
  });

  let usedPct = 25;
  const current = status(true, ["glm-5.4"]);
  card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      const raw =
        name === "test_opencode_go"
          ? {
              ok: true,
              message: "Connected",
              usage: {
                rolling: { status: "ok", percent: usedPct, resets_at: "2099-01-01T05:00:00Z" },
                weekly: { status: "ok", percent: 30, resets_at: "2099-01-08T05:00:00Z" },
              },
            }
          : current;
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  env.document.body.append(card.root as unknown as FakeNode);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const tile1 = root.querySelector(".codex-limit")!;
  assert.equal(tile1.getAttribute("aria-valuenow"), "75");

  tile1.dispatchEvent(new FakeEvent("mouseenter"));
  tile1.focus();
  const pop = env.document.getElementById("quota-popover")!;
  assert.equal(pop.classList.contains("visible"), true);
  assert.equal(env.document.activeElement, tile1);

  // Capture-phase scroll on parent container dismisses open #quota-popover
  const scroller = env.document.createElement("main");
  scroller.className = "pane-scroll";
  env.document.body.append(scroller);
  scroller.append(root as unknown as FakeNode);
  scroller.dispatchEvent(new FakeEvent("scroll"));
  assert.equal(pop.classList.contains("visible"), false);

  tile1.dispatchEvent(new FakeEvent("mouseenter"));
  tile1.focus();
  assert.equal(pop.classList.contains("visible"), true);

  // 1) Identical refreshUsage preserves DOM node, popover, and focus
  nowMs += 60_000;
  await card.refreshUsage();
  assert.equal(root.querySelector(".codex-limit"), tile1);
  assert.equal(pop.classList.contains("visible"), true);
  assert.equal(env.document.activeElement, tile1);

  // 2) Blur and re-open hover-only popover, then changed usage defers until mouseleave
  tile1.blur();
  tile1.dispatchEvent(new FakeEvent("mouseenter"));
  assert.equal(pop.classList.contains("visible"), true);
  usedPct = 60;
  nowMs += 60_000;
  await card.refreshUsage();
  assert.equal(root.querySelector(".codex-limit"), tile1);
  assert.equal(tile1.getAttribute("aria-valuenow"), "75");

  tile1.dispatchEvent(new FakeEvent("mouseleave"));
  const tile2 = root.querySelector(".codex-limit")!;
  assert.equal(tile2.getAttribute("aria-valuenow"), "40");

  // 3) Focus tile2 (which also opens #quota-popover), move focus to sibling tile inside body, then blur out of body
  tile2.focus();
  assert.equal(env.document.activeElement, tile2);
  usedPct = 80;
  nowMs += 60_000;
  await card.refreshUsage();
  assert.equal(root.querySelector(".codex-limit"), tile2);
  assert.equal(tile2.getAttribute("aria-valuenow"), "40");
  assert.equal(env.document.activeElement, tile2);

  const weeklyTile = root.querySelectorAll(".codex-limit")[1]!;
  tile2.blur(weeklyTile);
  weeklyTile.focus();
  assert.equal(root.querySelectorAll(".codex-limit")[0], tile2);
  assert.equal(root.querySelectorAll(".codex-limit")[1], weeklyTile);
  assert.equal(tile2.getAttribute("aria-valuenow"), "40");
  assert.equal(env.document.activeElement, weeklyTile);

  weeklyTile.blur(null);
  const tile3 = root.querySelector(".codex-limit")!;
  assert.equal(tile3.getAttribute("aria-valuenow"), "20");

  // 4) destroy() detaches focusout / popover listeners and prevents post-destroy DOM mutations
  tile3.dispatchEvent(new FakeEvent("mouseenter"));
  tile3.focus();
  usedPct = 95;
  nowMs += 60_000;
  await card.refreshUsage();
  assert.equal(tile3.getAttribute("aria-valuenow"), "20");
  card.destroy();
  tile3.blur(null);
  tile3.dispatchEvent(new FakeEvent("mouseleave"));
  usedPct = 10;
  nowMs += 60_000;
  await card.refreshUsage();
  assert.equal(root.querySelector(".codex-limit"), tile3);
  assert.equal(tile3.getAttribute("aria-valuenow"), "20");
});

test("OpenCode Go disabled Save button ignores focus() until key input enables it", async (t) => {
  const env = installFakeDom();
  const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
  const scrollWrap = env.document.createElement("div");
  const card = createOpenCodeGoCard({
    callTool: async (name, _args, parser) => {
      const raw =
        name === "test_opencode_go"
          ? { ok: true, message: "Connected", usage: { rolling: { status: "ok", percent: 30 } } }
          : status(false, ["glm-5.4"]);
      const data = parser(raw);
      return data === null ? { ok: false, error: "bad" } : { ok: true, data };
    },
    onOpenExternalUrl: () => {},
    tooltip,
  });
  t.after(() => {
    card.destroy();
    tooltip.destroy();
    env.teardown();
  });

  scrollWrap.append(card.root as unknown as FakeNode);
  env.document.body.append(scrollWrap);
  await card.refresh();

  const root = card.root as unknown as ReturnType<typeof env.document.createElement>;
  const saveBtn = root.querySelectorAll("button").find((node) => node.textContent === "Save")!;
  assert.equal(saveBtn.disabled, true);
  assert.equal(root.querySelectorAll("[disabled]").includes(saveBtn), true);
  saveBtn.focus();
  assert.equal(env.document.activeElement, null, "disabled Save button must not accept focus()");

  const input = root.querySelector("#opencode-go-api-key")! as unknown as HTMLInputElement;
  input.value = "sk-opencode-valid";
  (input as unknown as { dispatchEvent(e: FakeEvent): void }).dispatchEvent(new FakeEvent("input"));
  assert.equal(saveBtn.disabled, false);
  saveBtn.focus();
  assert.equal(env.document.activeElement, saveBtn);
});
