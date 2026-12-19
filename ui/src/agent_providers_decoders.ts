import { PLACEHOLDER_API_KEY } from "./catalogs.ts";
import {
  asBoolean,
  asFiniteNumber,
  asNullableString,
  asString,
  isRecord,
} from "./decoder_primitives.ts";
import type {
  AgentHarnessRuntimeStatus,
  AgentMode,
  AgentProviderId,
  AgentProvidersStatus,
  RedactedAgentHarnessConfig,
  RedactedAgentProvidersConfig,
  RedactedGrokBuildConfig,
  SetupGrokBuildRuntimePayload,
  TestAgentProviderPayload,
} from "./types.ts";

export const XAI_WRONG_HARNESS_MSG =
  "This looks like an xAI Model API key (xai-...); Grok Build requires a grok_... key from grok.com/dashboard/api-keys";

export function defaultAgentHarnessConfig(): RedactedAgentHarnessConfig {
  return {
    enabled: false,
    default_mode: "plan",
    default_model: null,
    default_effort: null,
  };
}

export function defaultGrokBuildConfig(): RedactedGrokBuildConfig {
  return {
    ...defaultAgentHarnessConfig(),
    api_key_configured: false,
    api_key_hint: null,
  };
}

export function defaultAgentProvidersConfig(): RedactedAgentProvidersConfig {
  return {
    codex: defaultAgentHarnessConfig(),
    claude: defaultAgentHarnessConfig(),
    grok_build: defaultGrokBuildConfig(),
  };
}

function asAgentProviderId(raw: unknown): AgentProviderId | null {
  if (raw === "codex" || raw === "claude" || raw === "grok-build") {
    return raw;
  }
  return null;
}

function asAgentMode(raw: unknown): AgentMode | null {
  if (raw === "plan" || raw === "agent") {
    return raw;
  }
  return null;
}

function parseOptionalNullableString(raw: unknown): string | null | undefined {
  return raw === undefined ? null : asNullableString(raw);
}

function parseAgentHarnessConfig(raw: unknown): RedactedAgentHarnessConfig | null {
  if (raw === undefined) {
    return defaultAgentHarnessConfig();
  }
  if (!isRecord(raw)) return null;

  const enabled = raw.enabled === undefined ? false : asBoolean(raw.enabled);
  const defaultMode = raw.default_mode === undefined ? "plan" : asAgentMode(raw.default_mode);
  const defaultModel = parseOptionalNullableString(raw.default_model);
  const defaultEffort = parseOptionalNullableString(raw.default_effort);

  if (
    enabled === null ||
    defaultMode === null ||
    defaultModel === undefined ||
    defaultEffort === undefined
  ) {
    return null;
  }

  return {
    enabled,
    default_mode: defaultMode,
    default_model: defaultModel,
    default_effort: defaultEffort,
  };
}

function parseGrokBuildConfig(raw: unknown): RedactedGrokBuildConfig | null {
  if (raw === undefined) {
    return defaultGrokBuildConfig();
  }
  const base = parseAgentHarnessConfig(raw);
  if (!base || !isRecord(raw)) return null;

  const apiKeyConfigured =
    raw.api_key_configured === undefined ? false : asBoolean(raw.api_key_configured);
  const apiKeyHint = parseOptionalNullableString(raw.api_key_hint);
  if (apiKeyConfigured === null || apiKeyHint === undefined) {
    return null;
  }

  return {
    ...base,
    api_key_configured: apiKeyConfigured,
    api_key_hint: apiKeyHint,
  };
}

export function parseRedactedAgentProvidersConfig(
  raw: unknown,
): RedactedAgentProvidersConfig | null {
  if (raw === undefined) {
    return defaultAgentProvidersConfig();
  }
  if (!isRecord(raw)) return null;

  const codex = parseAgentHarnessConfig(raw.codex);
  const claude = parseAgentHarnessConfig(raw.claude);
  const grokBuild = parseGrokBuildConfig(raw.grok_build);
  if (!codex || !claude || !grokBuild) {
    return null;
  }

  return {
    codex,
    claude,
    grok_build: grokBuild,
  };
}

export function parseAgentHarnessRuntimeStatus(raw: unknown): AgentHarnessRuntimeStatus | null {
  if (!isRecord(raw)) return null;
  const cliFound = asBoolean(raw.cli_found);
  const authenticated = asBoolean(raw.authenticated);
  const runtimeReady = asBoolean(raw.runtime_ready);
  const cliVersion = parseOptionalNullableString(raw.cli_version);
  const authSource = parseOptionalNullableString(raw.auth_source);
  const accountHint = parseOptionalNullableString(raw.account_hint);
  const planHint = parseOptionalNullableString(raw.plan_hint);
  const error = parseOptionalNullableString(raw.error);

  if (
    cliFound === null ||
    authenticated === null ||
    runtimeReady === null ||
    cliVersion === undefined ||
    authSource === undefined ||
    accountHint === undefined ||
    planHint === undefined ||
    error === undefined
  ) {
    return null;
  }

  return {
    cli_found: cliFound,
    cli_version: cliVersion,
    authenticated,
    auth_source: authSource,
    account_hint: accountHint,
    plan_hint: planHint,
    runtime_ready: runtimeReady,
    error,
  };
}

export function parseAgentProvidersStatus(raw: unknown): AgentProvidersStatus | null {
  if (raw === undefined || raw === null) return null;
  if (!isRecord(raw)) return null;
  const codex = parseAgentHarnessRuntimeStatus(raw.codex);
  const claude = parseAgentHarnessRuntimeStatus(raw.claude);
  const grokBuild = parseAgentHarnessRuntimeStatus(raw.grok_build);
  const checkedAtMs = asFiniteNumber(raw.checked_at_ms);
  if (!codex || !claude || !grokBuild || checkedAtMs === null || checkedAtMs < 0) {
    return null;
  }
  return {
    codex,
    claude,
    grok_build: grokBuild,
    checked_at_ms: Math.trunc(checkedAtMs),
  };
}

export function parseTestAgentProviderPayload(raw: unknown): TestAgentProviderPayload | null {
  if (!isRecord(raw)) return null;
  const ok = asBoolean(raw.ok);
  const message = asString(raw.message);
  const provider = asAgentProviderId(raw.provider);
  const status = parseAgentHarnessRuntimeStatus(raw.status);
  if (ok === null || message === null || !provider || !status) {
    return null;
  }
  return { ok, message, provider, status };
}

export const parseLoginAgentProviderPayload = parseTestAgentProviderPayload;

export function parseSetupGrokBuildRuntimePayload(
  raw: unknown,
): SetupGrokBuildRuntimePayload | null {
  if (!isRecord(raw)) return null;
  const ok = asBoolean(raw.ok);
  const message = asString(raw.message);
  const status = parseAgentHarnessRuntimeStatus(raw.status);
  if (ok === null || message === null || !status) {
    return null;
  }
  return { ok, message, status };
}

export function validateGrokBuildApiKey(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return "Paste a Grok Build API key first.";
  }
  if (trimmed.toLowerCase() === PLACEHOLDER_API_KEY) {
    return "Placeholder key cannot be saved. Paste a real Grok Build API key.";
  }
  if (!/^[\x21-\x7e]+$/.test(trimmed)) {
    return "API key must contain printable ASCII characters with no spaces.";
  }
  if (trimmed.startsWith("xai-")) {
    return XAI_WRONG_HARNESS_MSG;
  }
  return null;
}
