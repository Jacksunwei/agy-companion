import assert from "node:assert/strict";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { FakeEvent, installFakeDom } from "./fake_dom.ts";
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
  assert.ok(payload);
  assert.equal(formatUsageLine(payload.usage), "Used: 5h 12% · Week 100% (limit reached)");
  assert.equal(parseOpenCodeGoTestPayload({ ok: "yes" }), null);
});

test("card saves key, tests usage, toggles models and clears key", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const calls: Array<{ name: string; args: Record<string, unknown> }> = [];
  let current = status(false, ["glm-5.4"]);
  const opened: string[] = [];
  const card = createOpenCodeGoCard({
    callTool: async (name, args, parser) => {
      calls.push({ name, args });
      if (name === "save_opencode_go") {
        const key = args.api_key as { set?: string } | string | undefined;
        if (typeof key === "object" && key?.set) current = status(true, current.enabled_models);
        if (key === "clear") current = status(false, current.enabled_models);
        if (Array.isArray(args.enabled_models)) {
          current = { ...current, enabled_models: args.enabled_models as string[] };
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
  });
  env.document.body.append(card.root);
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
  chips[1]!.click();
  await setImmediate();
  assert.deepEqual(calls[3], {
    name: "save_opencode_go",
    args: { enabled_models: ["glm-5.4", "kimi-k3.1-pro"] },
  });
  assert.equal(root.querySelectorAll(".m-chip")[1]!.getAttribute("aria-checked"), "true");

  button("Clear").click();
  button("Confirm clear").click();
  await setImmediate();
  assert.deepEqual(calls[4], { name: "save_opencode_go", args: { api_key: "clear" } });
  assert.equal(feedback(), "API key removed");
  assert.equal(root.querySelector(".divider")!.hidden, true, "models hidden when unconfigured");
  assert.ok(
    root.querySelector(".sec-right.sec-count.num") !== null,
    "count uses sec-right sec-count num",
  );
});

test("card shows usage limit tiles like Codex and refreshes them quietly", async (t) => {
  const env = installFakeDom();
  t.after(env.teardown);
  const calls: string[] = [];
  let current = status(true, ["glm-5.4"]);
  let usedRolling = 21;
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
  });
  env.document.body.append(card.root);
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
  });
  env.document.body.append(card.root);
  await card.refresh();
  assert.deepEqual(calls, ["get_opencode_go"]);

  online = true;
  await card.refreshUsage();
  assert.deepEqual(calls, ["get_opencode_go", "get_opencode_go", "test_opencode_go"]);
});
