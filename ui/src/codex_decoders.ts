import { DEFAULT_CODEX_CONFIG, DEFAULT_ENABLED_CODEX_MODELS } from "./catalogs.ts";
import {
  asBoolean,
  asFiniteNumber,
  asNonEmptyString,
  asNullableNumber,
  asNullableString,
  asString,
  isRecord,
} from "./decoder_primitives.ts";
import type {
  CodexUsageLimits,
  CodexUsageWindow,
  RedactedCodexConfig,
  StartCodexLoginPayload,
} from "./types.ts";

function parseCodexEnabledModels(
  raw: unknown,
  fallback: ReadonlyArray<string>,
): string[] | null {
  if (raw === undefined) {
    return [...fallback];
  }
  if (!Array.isArray(raw)) {
    return null;
  }
  return raw
    .filter((item): item is string => typeof item === "string")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

export function parseRedactedCodexConfig(raw: unknown): RedactedCodexConfig | null {
  if (raw === undefined) {
    return {
      ...DEFAULT_CODEX_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
    };
  }
  if (!isRecord(raw)) return null;

  const baseUrl = asString(raw.base_url);
  const defaultModel = asString(raw.default_model);
  const timeoutSecs = asFiniteNumber(raw.timeout_secs);
  const authenticated = asBoolean(raw.authenticated);
  const accountHint = asNullableString(raw.account_hint);
  const planType = asNullableString(raw.plan_type);
  const expiresAtMs = asNullableNumber(raw.expires_at_ms);

  if (
    baseUrl === null ||
    defaultModel === null ||
    timeoutSecs === null ||
    authenticated === null ||
    accountHint === undefined ||
    planType === undefined ||
    expiresAtMs === undefined
  ) {
    return null;
  }

  let compactionWindow: number | null = null;
  if (raw.compaction_window !== undefined && raw.compaction_window !== null) {
    const parsed = asFiniteNumber(raw.compaction_window);
    if (parsed === null || !Number.isSafeInteger(parsed) || parsed <= 0) {
      return null;
    }
    compactionWindow = parsed;
  }

  const enabledModels = parseCodexEnabledModels(raw.enabled_models, DEFAULT_ENABLED_CODEX_MODELS);
  if (enabledModels === null) return null;

  return {
    base_url: baseUrl,
    default_model: defaultModel,
    enabled_models: enabledModels,
    timeout_secs: timeoutSecs,
    authenticated,
    account_hint: accountHint,
    plan_type: planType,
    expires_at_ms: expiresAtMs,
    ...(compactionWindow !== null ? { compaction_window: compactionWindow } : {}),
  };
}

export function parseCodexUsageWindow(raw: unknown): CodexUsageWindow | null {
  if (!isRecord(raw)) return null;
  const usedPercent = asFiniteNumber(raw.used_percent);
  const observedAtMs = asFiniteNumber(raw.observed_at_ms);
  if (
    usedPercent === null || usedPercent < 0 || usedPercent > 100 ||
    observedAtMs === null || !Number.isSafeInteger(observedAtMs) || observedAtMs <= 0
  ) {
    return null;
  }
  const resetsAt = asFiniteNumber(raw.resets_at);
  return {
    used_percent: usedPercent,
    observed_at_ms: observedAtMs,
    resets_at: resetsAt !== null && Number.isSafeInteger(resetsAt) && resetsAt > 0 &&
      Number.isFinite(new Date(resetsAt * 1000).getTime()) ? resetsAt : null,
  };
}

export function parseCodexUsageLimits(raw: unknown): CodexUsageLimits | null {
  if (!isRecord(raw)) return null;
  const fiveHour = parseCodexUsageWindow(raw.five_hour);
  const weekly = parseCodexUsageWindow(raw.weekly);
  return fiveHour || weekly ? { five_hour: fiveHour, weekly } : null;
}

export function parseStartCodexLoginPayload(raw: unknown): StartCodexLoginPayload | null {
  if (!isRecord(raw)) return null;
  const authorizeUrl = asNonEmptyString(raw.authorize_url);
  const callbackListening = asBoolean(raw.callback_listening);
  const manualFallback = asBoolean(raw.manual_fallback);
  if (!authorizeUrl || callbackListening === null || manualFallback === null) return null;
  return {
    authorize_url: authorizeUrl,
    callback_listening: callbackListening,
    manual_fallback: manualFallback,
  };
}
