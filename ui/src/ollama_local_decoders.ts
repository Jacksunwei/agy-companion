import { DEFAULT_OLLAMA_LOCAL_CONFIG } from "./catalogs.ts";
import {
  asBoolean,
  asFiniteNumber,
  asNonEmptyString,
  asString,
  isRecord,
} from "./decoder_primitives.ts";
import type {
  GetOllamaLocalModelsResult,
  LocalOllamaModelInfo,
  RedactedOllamaLocalConfig,
} from "./types.ts";

export const MIN_OLLAMA_LOCAL_NUM_CTX = 512;
export const MAX_OLLAMA_LOCAL_NUM_CTX = 16_777_216;

function parseEnabledModels(raw: unknown): string[] | null {
  if (raw === undefined) {
    return [];
  }
  if (!Array.isArray(raw)) {
    return null;
  }
  return raw
    .filter((item): item is string => typeof item === "string")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

export function parseRedactedOllamaLocalConfig(raw: unknown): RedactedOllamaLocalConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_OLLAMA_LOCAL_CONFIG,
      enabled_models: [],
    };
  }
  if (!isRecord(raw)) return null;

  const enabled = asBoolean(raw.enabled);
  const baseUrl = asString(raw.base_url);
  const timeoutSecs = asFiniteNumber(raw.timeout_secs);
  if (enabled === null || baseUrl === null || timeoutSecs === null) {
    return null;
  }

  let numCtx: number | null = null;
  if (raw.num_ctx !== undefined && raw.num_ctx !== null) {
    const parsedNumCtx = asFiniteNumber(raw.num_ctx);
    if (
      parsedNumCtx === null ||
      !Number.isInteger(parsedNumCtx) ||
      parsedNumCtx < MIN_OLLAMA_LOCAL_NUM_CTX ||
      parsedNumCtx > MAX_OLLAMA_LOCAL_NUM_CTX
    ) {
      return null;
    }
    numCtx = parsedNumCtx;
  }

  const enabledModels = parseEnabledModels(raw.enabled_models);
  if (enabledModels === null) return null;

  return {
    enabled,
    base_url: baseUrl,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
    num_ctx: numCtx,
  };
}

export function parseLocalOllamaModelInfo(raw: unknown): LocalOllamaModelInfo | null {
  if (!isRecord(raw)) return null;
  const id = asNonEmptyString(raw.id);
  const displayName = asNonEmptyString(raw.display_name);
  if (!id || !displayName) return null;

  const rawCtx = asFiniteNumber(raw.context_window);
  const contextWindow = rawCtx !== null && rawCtx > 0 ? Math.trunc(rawCtx) : null;
  const rawSize = asFiniteNumber(raw.size_bytes);
  const sizeBytes = rawSize !== null && rawSize >= 0 ? Math.trunc(rawSize) : null;

  const thinkingLevels: string[] = [];
  if (Array.isArray(raw.thinking_levels)) {
    for (const item of raw.thinking_levels) {
      if (typeof item === "string" && item.trim().length > 0) {
        thinkingLevels.push(item.trim());
      }
    }
  }

  return {
    id,
    display_name: displayName,
    context_window: contextWindow,
    size_bytes: sizeBytes,
    parameter_size: asNonEmptyString(raw.parameter_size),
    quantization_level: asNonEmptyString(raw.quantization_level),
    family: asNonEmptyString(raw.family),
    supports_tools: asBoolean(raw.supports_tools) ?? false,
    supports_vision: asBoolean(raw.supports_vision) ?? false,
    supports_thinking: asBoolean(raw.supports_thinking) ?? false,
    thinking_levels: thinkingLevels,
    thinking_default: asNonEmptyString(raw.thinking_default),
    thinking_allow_disable: asBoolean(raw.thinking_allow_disable) ?? false,
  };
}

export function parseGetOllamaLocalModelsResult(raw: unknown): GetOllamaLocalModelsResult | null {
  if (!isRecord(raw)) return null;
  const reachable = asBoolean(raw.reachable);
  const cached = asBoolean(raw.cached);
  if (reachable === null || cached === null || !Array.isArray(raw.models)) {
    return null;
  }

  const models: LocalOllamaModelInfo[] = [];
  for (const item of raw.models) {
    const parsed = parseLocalOllamaModelInfo(item);
    if (parsed) models.push(parsed);
  }

  return {
    reachable,
    models,
    cached,
    error: asNonEmptyString(raw.error),
  };
}

function isLoopbackHost(hostname: string): boolean {
  const host = hostname.trim().toLowerCase();
  return host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]";
}

/** Client-side UX validation for Ollama Local server URL (server remains security authority). */
export function validateOllamaLocalBaseUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return "Enter an Ollama server URL (for example http://127.0.0.1:11434).";
  }
  if (/[\s\x00-\x1f\x7f]/.test(trimmed)) {
    return "Server URL must not contain spaces or control characters.";
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return "Enter a valid URL starting with http:// (localhost) or https://.";
  }
  if (parsed.username || parsed.password) {
    return "Server URL must not contain embedded credentials.";
  }
  if (parsed.search || parsed.hash) {
    return "Server URL must not include query parameters or fragments.";
  }
  if (parsed.protocol === "https:") {
    return null;
  }
  if (parsed.protocol === "http:") {
    if (isLoopbackHost(parsed.hostname)) {
      return null;
    }
    return "Remote Ollama servers must use https:// (http:// is allowed only on localhost / 127.0.0.1).";
  }
  return "Server URL must use http:// (localhost) or https://.";
}

/** Client-side UX validation for optional `num_ctx` override (blank clears override). */
export function validateOllamaLocalNumCtx(
  raw: string,
): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: null };
  }
  if (!/^\d+$/.test(trimmed)) {
    return {
      ok: false,
      error: `Context override must be a whole number (${MIN_OLLAMA_LOCAL_NUM_CTX}–${MAX_OLLAMA_LOCAL_NUM_CTX.toLocaleString()}) or left blank.`,
    };
  }
  const value = Number(trimmed);
  if (
    !Number.isSafeInteger(value) ||
    value < MIN_OLLAMA_LOCAL_NUM_CTX ||
    value > MAX_OLLAMA_LOCAL_NUM_CTX
  ) {
    return {
      ok: false,
      error: `Context override must be between ${MIN_OLLAMA_LOCAL_NUM_CTX} and ${MAX_OLLAMA_LOCAL_NUM_CTX.toLocaleString()} tokens.`,
    };
  }
  return { ok: true, value };
}
