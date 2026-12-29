import { PLACEHOLDER_API_KEY } from "./catalogs.ts";
import {
  asBoolean,
  asFiniteNumber,
  asNonEmptyString,
  asNullableString,
  asString,
  isRecord,
  lenientOptionalNumber,
  lenientOptionalString,
} from "./decoder_primitives.ts";
import type {
  ChatCompletionCapabilities,
  CustomEndpointPresetDto,
  CustomManualModelConfig,
  CustomMaxTokensField,
  CustomModelMetadata,
  CustomReasoningEchoField,
  CustomReasoningRequestFormat,
  CustomRoutingEffort,
  DiscoverCustomModelsResult,
  DiscoveredCustomModel,
  RedactedCustomEndpointConfig,
  TestCustomEndpointResult,
} from "./types.ts";

export const MAX_CUSTOM_ENDPOINTS = 16;
export const MAX_CUSTOM_ENDPOINT_ID_LEN = 32;
export const MAX_CUSTOM_ENDPOINT_NAME_LEN = 64;
export const MAX_CUSTOM_MODEL_ID_LEN = 128;
export const DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS = 600;
export const DEFAULT_CUSTOM_SESSION_ID_HEADER = "x-session-id";
export const MAX_CUSTOM_SESSION_ID_HEADER_LEN = 64;
export const BASE_URL_HINT_DEFAULT =
  "Empty path adds /v1; /v3, /v4 and custom paths are preserved.";

export const DEFAULT_GENERIC_CAPABILITIES: ChatCompletionCapabilities = {
  reasoning_text_echo_field: null,
  reasoning_request_format: "open_ai_effort",
  max_tokens_field: "max_tokens",
  send_stream_options_include_usage: true,
  repair_stringified_tool_args: true,
};

export const BUILTIN_CUSTOM_ENDPOINT_PRESETS_FALLBACK: ReadonlyArray<CustomEndpointPresetDto> = [
  {
    id: "deepseek",
    name: "DeepSeek",
    default_base_url: "https://api.deepseek.com/v1",
    key_portal_url: "https://platform.deepseek.com/api_keys",
    key_portal_display: "platform.deepseek.com/api_keys",
    default_capabilities: {
      reasoning_text_echo_field: "reasoning_content",
      reasoning_request_format: "open_ai_effort",
      max_tokens_field: "max_tokens",
      send_stream_options_include_usage: true,
      repair_stringified_tool_args: true,
    },
  },
];

function asReasoningEchoField(raw: unknown): CustomReasoningEchoField | null {
  if (raw === "reasoning_content" || raw === "reasoning") return raw;
  return null;
}

function asReasoningRequestFormat(raw: unknown): CustomReasoningRequestFormat | null {
  if (raw === "none" || raw === "open_ai_effort" || raw === "open_router_object") return raw;
  return null;
}

function asMaxTokensField(raw: unknown): CustomMaxTokensField | null {
  if (raw === "max_tokens" || raw === "max_completion_tokens") return raw;
  return null;
}

export function decodeCapabilities(
  raw: unknown,
  fallback: ChatCompletionCapabilities = DEFAULT_GENERIC_CAPABILITIES,
): ChatCompletionCapabilities {
  if (!isRecord(raw)) {
    return { ...fallback };
  }
  const echoRaw = raw.reasoning_text_echo_field;
  const reasoningEcho =
    echoRaw === undefined
      ? (fallback.reasoning_text_echo_field ?? null)
      : echoRaw === null
        ? null
        : asReasoningEchoField(echoRaw);
  return {
    reasoning_text_echo_field: reasoningEcho,
    reasoning_request_format:
      asReasoningRequestFormat(raw.reasoning_request_format) ?? fallback.reasoning_request_format,
    max_tokens_field: asMaxTokensField(raw.max_tokens_field) ?? fallback.max_tokens_field,
    send_stream_options_include_usage:
      asBoolean(raw.send_stream_options_include_usage) ??
      fallback.send_stream_options_include_usage,
    repair_stringified_tool_args:
      asBoolean(raw.repair_stringified_tool_args) ?? fallback.repair_stringified_tool_args,
  };
}

function decodeManualModels(raw: unknown): CustomManualModelConfig[] {
  if (!Array.isArray(raw)) return [];
  const out: CustomManualModelConfig[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const id = asNonEmptyString(item.id);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const displayName = asNonEmptyString(item.display_name);
    out.push(displayName ? { id, display_name: displayName } : { id });
  }
  return out;
}

const VALID_ROUTING_EFFORTS = new Set<string>([
  "off",
  "on",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
]);

function asRoutingEffort(raw: unknown): CustomRoutingEffort | null {
  if (typeof raw !== "string") return null;
  const lower = raw.trim().toLowerCase();
  return VALID_ROUTING_EFFORTS.has(lower) ? (lower as CustomRoutingEffort) : null;
}

function decodeEffortLevels(raw: unknown): CustomRoutingEffort[] {
  if (!Array.isArray(raw)) return [];
  const out: CustomRoutingEffort[] = [];
  for (const item of raw) {
    const eff = asRoutingEffort(item);
    if (eff && !out.includes(eff)) {
      out.push(eff);
    }
  }
  return out;
}

function decodeOneModelMetadata(raw: unknown): CustomModelMetadata | null {
  if (!isRecord(raw)) return null;
  const displayName = asNonEmptyString(raw.display_name);
  const ctx = lenientOptionalNumber(raw.context_window);
  const maxOut = lenientOptionalNumber(raw.max_output_tokens);
  const supportsImages = asBoolean(raw.supports_images);
  const effortLevels = decodeEffortLevels(raw.effort_levels);
  const rawDefault = asRoutingEffort(raw.default_effort);
  const defaultEffort =
    rawDefault && effortLevels.includes(rawDefault) ? rawDefault : null;
  const meta: CustomModelMetadata = {};
  if (displayName) meta.display_name = displayName;
  if (ctx !== null && ctx > 0) meta.context_window = Math.trunc(ctx);
  if (maxOut !== null && maxOut > 0) meta.max_output_tokens = Math.trunc(maxOut);
  if (supportsImages !== null) meta.supports_images = supportsImages;
  if (effortLevels.length > 0) meta.effort_levels = effortLevels;
  if (defaultEffort) meta.default_effort = defaultEffort;
  return Object.keys(meta).length > 0 ? meta : null;
}

function decodeModelMetadata(raw: unknown): Record<string, CustomModelMetadata> | null {
  if (!isRecord(raw)) return null;
  const out: Record<string, CustomModelMetadata> = {};
  let count = 0;
  for (const [k, v] of Object.entries(raw)) {
    const cleanId = k.trim();
    if (!cleanId) continue;
    const decoded = decodeOneModelMetadata(v);
    if (!decoded) continue;
    out[cleanId] = decoded;
    count += 1;
  }
  return count > 0 ? out : null;
}

function decodeStringList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

const FORBIDDEN_SESSION_ID_HEADERS = new Set([
  "authorization",
  "proxy-authorization",
  "host",
  "content-length",
  "content-type",
  "transfer-encoding",
  "connection",
  "keep-alive",
  "upgrade",
  "cookie",
  "set-cookie",
  "x-goog-api-key",
  "x-api-key",
  "accept-encoding",
  "te",
  "trailer",
  "forwarded",
  "x-forwarded-for",
  "x-forwarded-host",
  "x-forwarded-proto",
]);

export function validateCustomSessionIdHeaderClient(
  raw: string,
): { ok: true; header: string } | { ok: false; error: string } {
  if (/[\x00-\x1f\x7f]/.test(raw)) {
    return { ok: false, error: "Session ID header must not contain control characters." };
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, header: "" };
  }
  if (trimmed.length > MAX_CUSTOM_SESSION_ID_HEADER_LEN) {
    return {
      ok: false,
      error: `Session ID header must not exceed ${MAX_CUSTOM_SESSION_ID_HEADER_LEN} characters.`,
    };
  }
  if (!/^[A-Za-z0-9-]+$/.test(trimmed)) {
    return {
      ok: false,
      error: "Session ID header must contain only ASCII letters, digits, and '-'.",
    };
  }
  const lower = trimmed.toLowerCase();
  if (FORBIDDEN_SESSION_ID_HEADERS.has(lower)) {
    return { ok: false, error: `Header '${lower}' is forbidden.` };
  }
  return { ok: true, header: lower };
}

export function decodeCustomEndpoints(raw: unknown): RedactedCustomEndpointConfig[] | null {
  if (raw === undefined || raw === null) {
    return [];
  }
  if (!Array.isArray(raw)) {
    return null;
  }
  const out: RedactedCustomEndpointConfig[] = [];
  for (const item of raw) {
    if (!isRecord(item)) return null;
    const id = asNonEmptyString(item.id);
    const name = asNonEmptyString(item.name);
    const baseUrl = asNonEmptyString(item.base_url);
    const enabled = asBoolean(item.enabled);
    const timeoutSecs = asFiniteNumber(item.timeout_secs);
    const apiKeyConfigured = asBoolean(item.api_key_configured);
    const apiKeyHint =
      item.api_key_hint === undefined ? null : asNullableString(item.api_key_hint);
    if (
      !id ||
      !name ||
      !baseUrl ||
      enabled === null ||
      timeoutSecs === null ||
      apiKeyConfigured === null ||
      apiKeyHint === undefined
    ) {
      return null;
    }
    const preset = asNonEmptyString(item.preset);
    const capabilities = isRecord(item.capabilities)
      ? decodeCapabilities(item.capabilities)
      : null;
    const modelMetadata = decodeModelMetadata(item.model_metadata);
    out.push({
      id,
      name,
      base_url: baseUrl,
      enabled,
      ...(preset ? { preset } : {}),
      enabled_models: decodeStringList(item.enabled_models),
      manual_models: decodeManualModels(item.manual_models),
      ...(modelMetadata ? { model_metadata: modelMetadata } : {}),
      timeout_secs: Math.max(1, Math.trunc(timeoutSecs)),
      session_id_header:
        typeof item.session_id_header === "string"
          ? item.session_id_header.trim().toLowerCase()
          : DEFAULT_CUSTOM_SESSION_ID_HEADER,
      ...(capabilities ? { capabilities } : {}),
      api_key_configured: apiKeyConfigured,
      api_key_hint: apiKeyHint,
    });
  }
  return out;
}

export function decodeCustomEndpointPresets(raw: unknown): CustomEndpointPresetDto[] {
  if (!Array.isArray(raw)) return [];
  const out: CustomEndpointPresetDto[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const id = asNonEmptyString(item.id);
    const name = asNonEmptyString(item.name);
    const defaultBaseUrl = asNonEmptyString(item.default_base_url);
    if (!id || !name || !defaultBaseUrl) continue;
    const keyPortalUrl = asNonEmptyString(item.key_portal_url);
    const keyPortalDisplay = asNonEmptyString(item.key_portal_display);
    out.push({
      id,
      name,
      default_base_url: defaultBaseUrl,
      ...(keyPortalUrl ? { key_portal_url: keyPortalUrl } : {}),
      ...(keyPortalDisplay ? { key_portal_display: keyPortalDisplay } : {}),
      default_capabilities: decodeCapabilities(item.default_capabilities),
    });
  }
  return out;
}

export function parseDiscoverCustomModelsResult(raw: unknown): DiscoverCustomModelsResult | null {
  if (!isRecord(raw)) return null;
  const supported = asBoolean(raw.supported);
  const normalizedBaseUrl = asString(raw.normalized_base_url);
  if (supported === null || normalizedBaseUrl === null) return null;

  const models: DiscoveredCustomModel[] = [];
  const seen = new Set<string>();
  if (Array.isArray(raw.models)) {
    for (const item of raw.models) {
      if (!isRecord(item)) continue;
      const id = asNonEmptyString(item.id);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const displayName = asNonEmptyString(item.display_name);
      const ctx = lenientOptionalNumber(item.context_window);
      const maxOut = lenientOptionalNumber(item.max_output_tokens);
      const supportsImages = asBoolean(item.supports_images);
      const effortLevels = decodeEffortLevels(item.effort_levels);
      const rawDefault = asRoutingEffort(item.default_effort);
      const defaultEffort =
        rawDefault && effortLevels.includes(rawDefault) ? rawDefault : null;
      models.push({
        id,
        ...(displayName ? { display_name: displayName } : {}),
        ...(ctx !== null && ctx > 0 ? { context_window: Math.trunc(ctx) } : {}),
        ...(maxOut !== null && maxOut > 0 ? { max_output_tokens: Math.trunc(maxOut) } : {}),
        ...(supportsImages !== null ? { supports_images: supportsImages } : {}),
        ...(effortLevels.length > 0 ? { effort_levels: effortLevels } : {}),
        ...(defaultEffort ? { default_effort: defaultEffort } : {}),
      });
    }
  }
  const message = lenientOptionalString(raw.message);
  return {
    supported,
    normalized_base_url: normalizedBaseUrl,
    models,
    ...(message !== null ? { message } : {}),
  };
}

export function parseTestCustomEndpointResult(raw: unknown): TestCustomEndpointResult | null {
  if (!isRecord(raw)) return null;
  const ok = asBoolean(raw.ok);
  const discoverySupported = asBoolean(raw.discovery_supported);
  const normalizedBaseUrl = asString(raw.normalized_base_url);
  const modelsFound = asFiniteNumber(raw.models_found);
  const message = asString(raw.message);
  if (
    ok === null ||
    discoverySupported === null ||
    normalizedBaseUrl === null ||
    modelsFound === null ||
    message === null
  ) {
    return null;
  }
  const latencyMs = lenientOptionalNumber(raw.latency_ms);
  return {
    ok,
    discovery_supported: discoverySupported,
    normalized_base_url: normalizedBaseUrl,
    ...(latencyMs !== null && latencyMs >= 0 ? { latency_ms: Math.trunc(latencyMs) } : {}),
    models_found: Math.max(0, Math.trunc(modelsFound)),
    message,
  };
}

export const RESERVED_CUSTOM_ENDPOINT_NAMES: ReadonlyArray<string> = [
  "AI Studio",
  "Codex",
  "Ollama",
  "Ollama Local",
  "OpenRouter",
  "OpenCode Go",
];

export function isReservedCustomEndpointName(raw: string): boolean {
  const collapsed = raw.trim().replace(/\s+/g, " ").toLowerCase();
  return RESERVED_CUSTOM_ENDPOINT_NAMES.some((r) => r.toLowerCase() === collapsed);
}

/** Deterministic slugifier matching companion-core::derive_custom_endpoint_id:
 * `[a-z0-9-]`, length 1..=32, starts/ends alphanumeric, zero `"--"`.
 * Returns `null` if the name contains no ASCII alphanumeric characters.
 * Never appends `-2`/`-3` auto-dedup suffixes. */
export function deriveCustomEndpointId(name: string): string | null {
  const lowered = name.trim().toLowerCase();
  let slug = lowered
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-+|-+$/g, "");
  if (slug.length > MAX_CUSTOM_ENDPOINT_ID_LEN) {
    slug = slug.slice(0, MAX_CUSTOM_ENDPOINT_ID_LEN).replace(/-+$/g, "");
  }
  return slug || null;
}

export type CustomNameValidationResult =
  | { ok: true; name: string; id: string }
  | { ok: false; error: string };

export function validateCustomEndpointNameClient(
  rawName: string,
  existingEndpoints: ReadonlyArray<{ id: string; name: string }>,
): CustomNameValidationResult {
  const trimmed = rawName.trim();
  if (!trimmed) {
    return { ok: false, error: "Display name is required." };
  }
  if (/[\x00-\x1f\x7f]/.test(trimmed)) {
    return { ok: false, error: "Display name cannot contain control characters." };
  }
  if (trimmed.length > MAX_CUSTOM_ENDPOINT_NAME_LEN) {
    return {
      ok: false,
      error: `Display name must be 1\u2013${MAX_CUSTOM_ENDPOINT_NAME_LEN} characters.`,
    };
  }
  if (isReservedCustomEndpointName(trimmed)) {
    return {
      ok: false,
      error: `"${trimmed}" is reserved for a built-in provider. Choose a different name.`,
    };
  }
  const id = deriveCustomEndpointId(trimmed);
  if (!id) {
    return {
      ok: false,
      error: "Display name must contain at least one ASCII letter or digit.",
    };
  }
  const nameKey = trimmed.toLowerCase();
  for (const ep of existingEndpoints) {
    if (ep.name.trim().toLowerCase() === nameKey) {
      return {
        ok: false,
        error: `An endpoint named "${ep.name}" already exists.`,
      };
    }
    if (ep.id === id) {
      return {
        ok: false,
        error: `Display name conflicts with existing endpoint ID "${ep.id}".`,
      };
    }
  }
  return { ok: true, name: trimmed, id };
}

export interface CustomUrlValidationResult {
  valid: boolean;
  normalizedPreview: string | null;
  isLoopback: boolean;
  message: string;
}

export function validateCustomEndpointUrlClient(raw: string): CustomUrlValidationResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: BASE_URL_HINT_DEFAULT,
    };
  }
  if (trimmed.includes("\\") || trimmed.includes("..") || /[\s\x00-\x1f\x7f]/.test(trimmed)) {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: "URL cannot contain spaces, backslashes, or '..'.",
    };
  }
  if (trimmed.includes("?") || trimmed.includes("#")) {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: "URL cannot contain query strings (?) or fragments (#).",
    };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: "Enter a valid URL (e.g. https://api.deepseek.com/v1 or http://127.0.0.1:4000).",
    };
  }

  if (parsed.username || parsed.password) {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: "URL must not contain embedded credentials.",
    };
  }

  const hostLower = parsed.hostname.toLowerCase();
  const isLoopback = hostLower === "127.0.0.1" || hostLower === "localhost";
  if (parsed.protocol === "http:") {
    if (!isLoopback) {
      return {
        valid: false,
        normalizedPreview: null,
        isLoopback: false,
        message: "Remote endpoints must use https:// (http:// is allowed only for 127.0.0.1 or localhost).",
      };
    }
  } else if (parsed.protocol !== "https:") {
    return {
      valid: false,
      normalizedPreview: null,
      isLoopback: false,
      message: "Only https:// (or http:// for loopback) URLs are supported.",
    };
  }

  let path = parsed.pathname.replace(/\/+$/, "");
  if (path.endsWith("/chat/completions")) {
    path = path.slice(0, -"/chat/completions".length).replace(/\/+$/, "");
  } else if (path.endsWith("/models")) {
    path = path.slice(0, -"/models".length).replace(/\/+$/, "");
  }
  const finalPath = path === "" ? "/v1" : path;
  const normalizedPreview = `${parsed.origin}${finalPath}`;

  return {
    valid: true,
    normalizedPreview,
    isLoopback,
    message: `Will call ${normalizedPreview}/models & /chat/completions${isLoopback ? " (API key optional for loopback)" : ""}`,
  };
}

export function validateCustomModelIdClient(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_CUSTOM_MODEL_ID_LEN) {
    return `Model ID must be 1\u2013${MAX_CUSTOM_MODEL_ID_LEN} characters.`;
  }
  if (
    !/^[\x21-\x7e]+$/.test(trimmed) ||
    trimmed === "." ||
    trimmed.includes("..") ||
    /[\\?#%;]/.test(trimmed)
  ) {
    return "Model ID must be printable non-whitespace ASCII without '..', '\\', '?', '#', '%', or ';'.";
  }
  return null;
}

export function validateCustomApiKeyClient(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.toLowerCase() === PLACEHOLDER_API_KEY) {
    return "Placeholder key cannot be saved. Paste a real API key or leave blank.";
  }
  if (!/^[\x21-\x7e]+$/.test(trimmed)) {
    return "API key must contain printable ASCII characters with no spaces.";
  }
  return null;
}
