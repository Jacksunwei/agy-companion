import { pathToFileURL } from "node:url";

const MAX_STDIN_BYTES = 8 * 1024 * 1024;
const DEFAULT_MODEL = "grok-4.7";
const DEFAULT_EFFORT = "high";
const PROGRESS_MAX_CHARS = 300;

function writeEvent(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function sanitizeMessage(msg, apiKey) {
  let out = String(msg || "Unknown error");
  if (apiKey && typeof apiKey === "string" && apiKey.length >= 4) {
    out = out.split(apiKey).join("[REDACTED]");
  }
  return out;
}

function snippet(text, max = PROGRESS_MAX_CHARS) {
  const clean = String(text || "").replace(/\s+/g, " ").trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, max - 1)}…`;
}

function describeEvent(event) {
  switch (event?.type) {
    case "status":
      return event.message
        ? `status: ${event.status} — ${snippet(event.message, 180)}`
        : `status: ${event.status}`;
    case "tool_call":
      return `tool ${event.name}: ${event.status}`;
    case "thinking":
      return event.text ? `thinking: ${snippet(event.text, 180)}` : null;
    case "assistant": {
      const text = (event.message?.content || [])
        .filter((block) => block?.type === "text")
        .map((block) => block.text)
        .join(" ");
      return text ? `assistant: ${snippet(text, 180)}` : null;
    }
    case "task":
      return `task${event.status ? ` ${event.status}` : ""}${
        event.text ? `: ${snippet(event.text, 180)}` : ""
      }`;
    case "summary":
      return `summary: ${event.status}`;
    default:
      return null;
  }
}

async function readStdinPayload() {
  const chunks = [];
  let total = 0;
  for await (const chunk of process.stdin) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    total += buf.length;
    if (total > MAX_STDIN_BYTES) {
      throw new Error("stdin payload exceeds maximum allowed size");
    }
    chunks.push(buf);
  }
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  if (!raw) {
    throw new Error("empty stdin payload");
  }
  return JSON.parse(raw);
}

async function buildModelSelection(Cursor, apiKey, rawModel, rawEffort) {
  const modelId = (rawModel || DEFAULT_MODEL).trim();
  if (!modelId) {
    throw new Error("model must not be empty");
  }
  const requestedEffort = rawEffort ? rawEffort.trim().toLowerCase() : null;

  let modelInfo = null;
  try {
    const catalog = await Cursor.models.list({ apiKey });
    if (Array.isArray(catalog)) {
      modelInfo =
        catalog.find((m) => m.id === modelId) ||
        catalog.find((m) => Array.isArray(m.aliases) && m.aliases.includes(modelId)) ||
        null;
    }
  } catch {
    // Non-fatal: fall back to direct model selection.
  }

  if (modelInfo) {
    const params = Array.isArray(modelInfo.parameters) ? modelInfo.parameters : [];
    const effortParam =
      params.find((p) => ["reasoning_effort", "effort", "reasoning"].includes(p.id)) || null;
    if (effortParam && requestedEffort) {
      const allowed = new Set(
        (effortParam.values || []).map((v) => String(v.value).toLowerCase())
      );
      if (allowed.size > 0 && !allowed.has(requestedEffort)) {
        throw new Error(
          `Model ${modelId} does not support reasoning_effort=${requestedEffort}; allowed: ${[
            ...allowed,
          ].join(", ")}`
        );
      }
      return {
        id: modelInfo.id,
        params: [{ id: effortParam.id, value: requestedEffort }],
      };
    }
    return { id: modelInfo.id };
  }

  if (modelId === DEFAULT_MODEL && (requestedEffort || DEFAULT_EFFORT)) {
    return {
      id: modelId,
      params: [{ id: "reasoning_effort", value: requestedEffort || DEFAULT_EFFORT }],
    };
  }
  return { id: modelId };
}

async function main() {
  let apiKey = "";
  try {
    const payload = await readStdinPayload();
    apiKey = typeof payload.apiKey === "string" ? payload.apiKey.trim() : "";
    const sdkEntry = typeof payload.sdkEntry === "string" ? payload.sdkEntry.trim() : "";
    if (!sdkEntry) {
      throw new Error("missing sdkEntry path");
    }
    if (!apiKey) {
      throw new Error("missing Grok Build API key");
    }

    const sdk = await import(pathToFileURL(sdkEntry).href);
    const { Agent, Cursor } = sdk;
    if (!Agent || !Cursor) {
      throw new Error("loaded @cursor/sdk module does not export Agent and Cursor");
    }

    if (payload.action === "probe") {
      const user = await Cursor.me({ apiKey });
      let modelCount = 0;
      try {
        const models = await Cursor.models.list({ apiKey });
        modelCount = Array.isArray(models) ? models.length : 0;
      } catch {
        // Keep Cursor.me result even if models list fails transiently.
      }
      writeEvent({
        type: "probe_result",
        ok: true,
        apiKeyName: user?.apiKeyName ?? null,
        userEmail: user?.userEmail ?? null,
        modelCount,
      });
      return;
    }

    if (payload.action !== "run") {
      throw new Error(`unsupported runner action: ${String(payload.action)}`);
    }

    const cwd = typeof payload.cwd === "string" ? payload.cwd : process.cwd();
    const mode = payload.mode === "agent" ? "agent" : "plan";
    const modelSelection = await buildModelSelection(
      Cursor,
      apiKey,
      payload.model,
      payload.reasoningEffort
    );

    const controller = new AbortController();
    let activeRun = null;
    const handleSignal = () => {
      controller.abort();
      if (activeRun && typeof activeRun.cancel === "function") {
        Promise.resolve(activeRun.cancel()).catch(() => {});
      }
    };
    process.on("SIGTERM", handleSignal);
    process.on("SIGINT", handleSignal);

    let agent;
    const resumeId =
      typeof payload.resumeAgentId === "string" && payload.resumeAgentId.trim()
        ? payload.resumeAgentId.trim()
        : null;
    if (resumeId) {
      agent = await Agent.resume(resumeId, {
        apiKey,
        model: modelSelection,
        local: { cwd },
        mode,
      });
    } else {
      agent = await Agent.create({
        apiKey,
        model: modelSelection,
        local: { cwd },
        mode,
        name: "agy-companion-subagent",
      });
    }

    const startedAt = Date.now();
    try {
      activeRun = await agent.send(String(payload.prompt || ""), {
        model: modelSelection,
        mode,
        signal: controller.signal,
      });

      const streamTask = (async () => {
        if (typeof activeRun.stream !== "function") return;
        for await (const event of activeRun.stream()) {
          const summary = describeEvent(event);
          if (summary) {
            writeEvent({ type: "progress", summary: snippet(summary) });
          }
        }
      })();

      let result;
      try {
        await streamTask;
        result = await activeRun.wait();
      } catch (err) {
        let settled = null;
        try {
          settled = await activeRun.wait();
        } catch {
          // ignore
        }
        if (settled) {
          result = settled;
        } else {
          throw err;
        }
      }

      let costUsd = null;
      if (typeof agent.getUsage === "function") {
        try {
          const agentUsage = await agent.getUsage();
          const cents =
            agentUsage?.cost?.chargedCents ?? agentUsage?.cost?.rawCostCents ?? null;
          if (typeof cents === "number" && Number.isFinite(cents)) {
            costUsd = cents / 100.0;
          }
        } catch {
          // Non-fatal: usage cost may lag or be unavailable.
        }
      }

      const durationMs =
        typeof result?.durationMs === "number" ? result.durationMs : Date.now() - startedAt;

      writeEvent({
        type: "result",
        status: result?.status || "unknown",
        text: result?.result || "",
        agentId: agent.agentId || resumeId || "",
        model: result?.model?.id || modelSelection.id,
        durationMs,
        usage: result?.usage || null,
        costUsd,
        error: result?.error?.message ? sanitizeMessage(result.error.message, apiKey) : null,
      });
    } finally {
      try {
        agent.close();
      } catch {
        // ignore
      }
      if (typeof Agent.disposeLocalStores === "function") {
        try {
          await Agent.disposeLocalStores();
        } catch {
          // ignore
        }
      }
    }
  } catch (err) {
    writeEvent({
      type: "error",
      message: sanitizeMessage(err?.message || err, apiKey),
    });
    process.exitCode = 1;
  }
}

await main();
