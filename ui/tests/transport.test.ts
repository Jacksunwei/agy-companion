import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  callSidecarApi,
  detectSidecarContext,
  inferThemeFromCssVars,
  isPluginHostProtocol,
  parseCssColorLuminance,
  sanitizeConversationId,
} from "../src/transport.ts";

describe("sidecar transport helpers", () => {
  it("sanitizes valid conversation IDs and rejects invalid ones", () => {
    assert.equal(
      sanitizeConversationId(" a25ce165-c93a-42be-a648-ac6144c7acba "),
      "a25ce165-c93a-42be-a648-ac6144c7acba",
    );
    assert.equal(sanitizeConversationId("short"), null);
    assert.equal(sanitizeConversationId("../etc/passwd"), null);
    assert.equal(sanitizeConversationId("conv?x=1"), null);
    assert.equal(sanitizeConversationId(""), null);
    assert.equal(sanitizeConversationId(null), null);
  });

  it("detects sidecar mode strictly from token or conversationId query params", () => {
    assert.equal(detectSidecarContext(""), null);
    assert.equal(detectSidecarContext("?theme=dark"), null);

    assert.deepEqual(
      detectSidecarContext("?token=tok-123&conversationId=a25ce165-c93a-42be-a648-ac6144c7acba"),
      {
        token: "tok-123",
        conversationId: "a25ce165-c93a-42be-a648-ac6144c7acba",
      },
    );

    assert.deepEqual(detectSidecarContext("?token=tok-only&conversationId=bad/id"), {
      token: "tok-only",
      conversationId: null,
    });

    // Antigravity Electron hosts Sidecar Web UIs on privileged `plugin://` origins.
    assert.deepEqual(
      detectSidecarContext(
        "?token=tok-plugin&conversationId=a25ce165-c93a-42be-a648-ac6144c7acba",
        "plugin:",
      ),
      {
        token: "tok-plugin",
        conversationId: "a25ce165-c93a-42be-a648-ac6144c7acba",
      },
    );
    assert.deepEqual(detectSidecarContext("", "plugin:"), {
      token: "",
      conversationId: null,
    });
    assert.deepEqual(detectSidecarContext("", "http:"), {
      token: "",
      conversationId: null,
    });
    assert.equal(detectSidecarContext("?token=tok-file", "file:"), null);
    assert.equal(detectSidecarContext("", "about:"), null);

    assert.equal(isPluginHostProtocol("plugin:"), true);
    assert.equal(isPluginHostProtocol("PLUGIN:"), true);
    assert.equal(isPluginHostProtocol("http:"), false);
    assert.equal(isPluginHostProtocol("https:"), false);
    assert.equal(isPluginHostProtocol("file:"), false);
    assert.equal(isPluginHostProtocol(""), false);
  });

  it("infers dark and light theme from host CSS background variables", () => {
    assert.ok((parseCssColorLuminance("#1e1e1e") ?? 1) < 0.2);
    assert.ok((parseCssColorLuminance("#ffffff") ?? 0) > 0.9);
    assert.equal(inferThemeFromCssVars({ "--background": "#121316" }), "dark");
    assert.equal(inferThemeFromCssVars({ "--background": "rgb(250, 250, 250)" }), "light");
    assert.equal(inferThemeFromCssVars({}), null);
  });

  it("allows all Codex OAuth sidecar endpoints, forwards conversation_id on snapshot mutations, and rejects unknown actions", async () => {
    const requests: Array<{ url: string; headers: Record<string, string>; body: Record<string, unknown> }> = [];
    const origFetch = globalThis.fetch;
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      requests.push({
        url,
        headers: (init?.headers ?? {}) as Record<string, string>,
        body,
      });
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }) as typeof fetch;

    try {
      const ctx = { token: "tok-codex", conversationId: "conv-codex-123456" };
      const pass = (raw: unknown) => raw;

      const rejected = await callSidecarApi(
        ctx,
        "not_allowed_tool" as unknown as "get_settings",
        {},
        pass,
      );
      assert.equal(rejected.ok, false);
      assert.equal(requests.length, 0);

      for (const tool of [
        "start_codex_login",
        "cancel_codex_login",
        "complete_codex_login",
        "disconnect_codex",
        "test_connection",
        "reopen_with_companion",
        "cancel_reopen_with_companion",
        "get_openrouter_models",
        "get_openrouter_key",
      ] as const) {
        const res =
          tool === "complete_codex_login"
            ? await callSidecarApi(ctx, tool, { callback_input: "code#state" }, pass)
            : await callSidecarApi(ctx, tool, {}, pass);
        assert.equal(res.ok, true, `${tool} should be allowed`);
      }

      assert.deepEqual(
        requests.map((r) => r.url),
        [
          "/_api/start_codex_login",
          "/_api/cancel_codex_login",
          "/_api/complete_codex_login",
          "/_api/disconnect_codex",
          "/_api/test_connection",
          "/_api/reopen_with_companion",
          "/_api/cancel_reopen_with_companion",
          "/_api/get_openrouter_models",
          "/_api/get_openrouter_key",
        ],
      );
      assert.equal(requests[0].headers["X-Sidecar-Token"], "tok-codex");
      assert.equal("conversation_id" in requests[0].body, false);
      assert.equal(requests[1].body.conversation_id, "conv-codex-123456");
      assert.equal(requests[2].body.conversation_id, "conv-codex-123456");
      assert.equal(requests[2].body.callback_input, "code#state");
      assert.equal(requests[3].body.conversation_id, "conv-codex-123456");
      assert.equal("conversation_id" in requests[4].body, false);
      assert.equal(requests[5].headers["X-Sidecar-Token"], "tok-codex");
      assert.equal(requests[5].body.conversation_id, "conv-codex-123456");
      assert.equal(requests[6].body.conversation_id, "conv-codex-123456");
      assert.equal("conversation_id" in requests[7].body, false);
      assert.equal("conversation_id" in requests[8].body, false);
    } finally {
      globalThis.fetch = origFetch;
    }
  });

  it("propagates HTTP status codes (401, 503) and networkError on failed sidecar calls", async () => {
    const origFetch = globalThis.fetch;
    const ctx = { token: "tok-status", conversationId: null };
    const pass = (raw: unknown) => raw;

    try {
      globalThis.fetch = (async () =>
        new Response(JSON.stringify({ ok: false, error: "unauthorized" }), {
          status: 401,
          headers: { "Content-Type": "application/json" },
        })) as typeof fetch;
      const r401 = await callSidecarApi(ctx, "get_settings", {}, pass);
      assert.equal(r401.ok, false);
      if (r401.ok) assert.fail("expected 401 outcome to be error");
      assert.equal(r401.status, 401);
      assert.equal(r401.networkError, undefined);
      assert.equal(r401.error, "unauthorized");

      globalThis.fetch = (async () =>
        new Response("bad gateway", { status: 503 })) as typeof fetch;
      const r503 = await callSidecarApi(ctx, "get_settings", {}, pass);
      assert.equal(r503.ok, false);
      if (r503.ok) assert.fail("expected 503 outcome to be error");
      assert.equal(r503.status, 503);
      assert.match(r503.error, /503/);

      globalThis.fetch = (async () => {
        throw new TypeError("Failed to fetch");
      }) as typeof fetch;
      const rNet = await callSidecarApi(ctx, "get_settings", {}, pass);
      assert.equal(rNet.ok, false);
      if (rNet.ok) assert.fail("expected network outcome to be error");
      assert.equal(rNet.status, undefined);
      assert.equal(rNet.networkError, true);
      assert.match(rNet.error, /Failed to fetch/);
    } finally {
      globalThis.fetch = origFetch;
    }
  });
});
