import { formatCaughtError } from "./decoder_primitives.ts";
import { DEV_DEBUG_TOOLS } from "./dev_debug/bridge.ts";
import type {
  ApiKeyPatch,
  DeleteCustomEndpointArgs,
  DiscoverCustomModelsArgs,
  SaveCustomEndpointArgs,
  SaveSettingsArgs,
  TestConnectionProvider,
  TestCustomEndpointArgs,
  UsageRange,
} from "./types.ts";

export type SidecarContext = {
  token: string;
  conversationId: string | null;
  initialTheme?: "dark" | "light" | null;
};

export type AllowedSidecarTool =
  | "get_settings"
  | "get_usage"
  | "save_settings"
  | "test_connection"
  | "get_openrouter_models"
  | "get_openrouter_key"
  | "get_ollama_local_models"
  | "set_launcher_integration"
  | "start_codex_login"
  | "cancel_codex_login"
  | "complete_codex_login"
  | "disconnect_codex"
  | "get_update_status"
  | "check_update"
  | "start_upgrade"
  | "reopen_with_companion"
  | "cancel_reopen_with_companion"
  | "get_opencode_go"
  | "save_opencode_go"
  | "test_opencode_go"
  | "save_custom_endpoint"
  | "delete_custom_endpoint"
  | "discover_custom_models"
  | "test_custom_endpoint";

export interface SidecarToolArgsMap {
  get_settings: { wake?: boolean; online?: boolean };
  get_usage: { range: UsageRange };
  save_settings: SaveSettingsArgs;
  test_connection: { provider?: TestConnectionProvider };
  get_openrouter_models: {
    query?: string;
    scope?: "all" | "coding";
    free_only?: boolean;
    force_refresh?: boolean;
  };
  get_openrouter_key: { force_refresh?: boolean };
  get_ollama_local_models: { force_refresh?: boolean };
  set_launcher_integration: { enabled: boolean };
  start_codex_login: Record<string, never>;
  cancel_codex_login: Record<string, never>;
  complete_codex_login: { callback_input: string };
  disconnect_codex: Record<string, never>;
  get_update_status: { wake?: boolean; online?: boolean };
  check_update: Record<string, never>;
  start_upgrade: Record<string, never>;
  reopen_with_companion: Record<string, never>;
  cancel_reopen_with_companion: Record<string, never>;
  get_opencode_go: Record<string, never>;
  save_opencode_go: { api_key?: ApiKeyPatch; enabled_models?: string[] };
  test_opencode_go: Record<string, never>;
  save_custom_endpoint: SaveCustomEndpointArgs;
  delete_custom_endpoint: DeleteCustomEndpointArgs;
  discover_custom_models: DiscoverCustomModelsArgs;
  test_custom_endpoint: TestCustomEndpointArgs;
}

const ALLOWED_SIDECAR_TOOLS: ReadonlySet<string> = new Set<string>([
  "get_settings",
  "get_usage",
  "save_settings",
  "test_connection",
  "get_openrouter_models",
  "get_openrouter_key",
  "get_ollama_local_models",
  "set_launcher_integration",
  "start_codex_login",
  "cancel_codex_login",
  "complete_codex_login",
  "disconnect_codex",
  "get_update_status",
  "check_update",
  "start_upgrade",
  "reopen_with_companion",
  "cancel_reopen_with_companion",
  "get_opencode_go",
  "save_opencode_go",
  "test_opencode_go",
  "save_custom_endpoint",
  "delete_custom_endpoint",
  "discover_custom_models",
  "test_custom_endpoint",
  ...DEV_DEBUG_TOOLS,
]);

const CONVERSATION_SCOPED_TOOLS: ReadonlySet<string> = new Set<AllowedSidecarTool>([
  "get_settings",
  "save_settings",
  "set_launcher_integration",
  "cancel_codex_login",
  "complete_codex_login",
  "disconnect_codex",
  "reopen_with_companion",
  "cancel_reopen_with_companion",
  "save_custom_endpoint",
  "delete_custom_endpoint",
]);

const CONVERSATION_ID_RE = /^[0-9A-Za-z_-]{6,64}$/;

export function sanitizeConversationId(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!CONVERSATION_ID_RE.test(trimmed)) return null;
  return trimmed;
}

const ALLOWED_SIDECAR_PROTOCOLS: ReadonlySet<string> = new Set([
  "http:",
  "https:",
  "plugin:",
]);

export function isPluginHostProtocol(protocol: string | null | undefined): boolean {
  return (protocol ?? "").trim().toLowerCase() === "plugin:";
}

export function isBrowserAuthMode(doc?: Document | null): boolean {
  const targetDoc =
    doc === undefined ? (typeof document !== "undefined" ? document : null) : doc;
  return (
    (targetDoc?.querySelector('meta[name="agyc-auth-mode"][content="browser"]') ?? null) !== null
  );
}

export type BrowserAuthOutcome =
  | { ok: true; token: string }
  | { ok: false; expired: boolean; error: string };

async function postBrowserAuth(
  endpoint: "/_api/exchange" | "/_api/refresh_token",
  bodyObj: Record<string, unknown>,
  fetchImpl?: typeof fetch,
): Promise<{ status: number; token: string | null; error: string | null; networkError: boolean }> {
  const init: RequestInit = {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(bodyObj),
  };
  try {
    const resp = fetchImpl
      ? await fetchImpl(endpoint, init)
      : endpoint === "/_api/exchange"
        ? await fetch("/_api/exchange", init)
        : await fetch("/_api/refresh_token", init);
    let rawJson: unknown = null;
    try {
      rawJson = await resp.json();
    } catch {
      rawJson = null;
    }
    const token =
      resp.ok &&
      rawJson &&
      typeof rawJson === "object" &&
      "token" in rawJson &&
      typeof (rawJson as { token?: unknown }).token === "string" &&
      (rawJson as { token: string }).token.trim().length > 0
        ? (rawJson as { token: string }).token.trim()
        : null;
    const error =
      rawJson &&
      typeof rawJson === "object" &&
      "error" in rawJson &&
      typeof (rawJson as { error?: unknown }).error === "string"
        ? (rawJson as { error: string }).error
        : null;
    return { status: resp.status, token, error, networkError: false };
  } catch (err) {
    return { status: 0, token: null, error: formatCaughtError(err), networkError: true };
  }
}

export async function bootstrapBrowserAuth(opts?: {
  search?: string;
  pathname?: string;
  hash?: string;
  replaceState?: (url: string) => void;
  fetchImpl?: typeof fetch;
}): Promise<BrowserAuthOutcome> {
  const search =
    opts?.search ?? (typeof window !== "undefined" && window.location ? window.location.search : "");
  const pathname =
    opts?.pathname ??
    (typeof window !== "undefined" && window.location ? window.location.pathname : "/");
  const hash =
    opts?.hash ?? (typeof window !== "undefined" && window.location ? window.location.hash : "");
  const replaceState =
    opts?.replaceState ??
    ((url: string) => {
      if (
        typeof window !== "undefined" &&
        window.history &&
        typeof window.history.replaceState === "function"
      ) {
        window.history.replaceState(null, "", url);
      }
    });

  const params = new URLSearchParams(search || "");
  const hasCode = params.has("code");
  const code = (params.get("code") ?? "").trim();
  if (hasCode) {
    const targetUrl = `${pathname || "/"}${hash || ""}` || "/";
    replaceState(targetUrl);
  }

  if (code.length > 0) {
    const exchanged = await postBrowserAuth("/_api/exchange", { code }, opts?.fetchImpl);
    if (exchanged.token) {
      return { ok: true, token: exchanged.token };
    }
    if (exchanged.networkError) {
      return { ok: false, expired: false, error: exchanged.error ?? "Network error." };
    }
    if (exchanged.status !== 401) {
      return {
        ok: false,
        expired: exchanged.status === 403 || exchanged.status === 200,
        error: exchanged.error ?? `Session exchange failed (HTTP ${exchanged.status})`,
      };
    }
  }

  const refreshed = await postBrowserAuth("/_api/refresh_token", {}, opts?.fetchImpl);
  if (refreshed.token) {
    return { ok: true, token: refreshed.token };
  }
  if (refreshed.networkError) {
    return { ok: false, expired: false, error: refreshed.error ?? "Network error." };
  }
  return {
    ok: false,
    expired: true,
    error: refreshed.error ?? `Session expired (HTTP ${refreshed.status})`,
  };
}

export function detectSidecarContext(
  search: string,
  protocol?: string,
): SidecarContext | null {
  const normalizedProtocol = protocol ? protocol.trim().toLowerCase() : "";
  if (normalizedProtocol && !ALLOWED_SIDECAR_PROTOCOLS.has(normalizedProtocol)) {
    return null;
  }
  const params = new URLSearchParams(search || "");
  if (!normalizedProtocol && !params.has("token") && !params.has("conversationId")) {
    return null;
  }
  const rawTheme = (params.get("theme") ?? "").trim().toLowerCase();
  const initialTheme = rawTheme === "dark" || rawTheme === "light" ? rawTheme : undefined;
  return {
    token: (params.get("token") ?? "").trim(),
    conversationId: sanitizeConversationId(params.get("conversationId")),
    ...(initialTheme ? { initialTheme } : {}),
  };
}

export function parseCssColorLuminance(raw: string): number | null {
  const s = raw.trim().toLowerCase();
  let r: number;
  let g: number;
  let b: number;

  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(s);
  if (hex) {
    const digits = hex[1];
    if (digits.length === 3) {
      r = parseInt(digits[0] + digits[0], 16);
      g = parseInt(digits[1] + digits[1], 16);
      b = parseInt(digits[2] + digits[2], 16);
    } else {
      r = parseInt(digits.slice(0, 2), 16);
      g = parseInt(digits.slice(2, 4), 16);
      b = parseInt(digits.slice(4, 6), 16);
    }
  } else {
    const rgb = /^rgba?\(\s*(\d+(?:\.\d+)?)\s*[,\s]\s*(\d+(?:\.\d+)?)\s*[,\s]\s*(\d+(?:\.\d+)?)/.exec(
      s,
    );
    if (!rgb) return null;
    r = Number(rgb[1]);
    g = Number(rgb[2]);
    b = Number(rgb[3]);
  }

  if (!Number.isFinite(r) || !Number.isFinite(g) || !Number.isFinite(b)) {
    return null;
  }
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
}

export function inferThemeFromCssVars(
  vars: Record<string, string>,
): "dark" | "light" | null {
  const bg =
    vars["--background"] ??
    vars["--color-background-primary"] ??
    vars["--vscode-sideBar-background"] ??
    vars["--vscode-editor-background"] ??
    vars["--bg-primary"] ??
    vars["--surface-primary"] ??
    vars["--color-bg"];
  if (!bg) return null;
  const lum = parseCssColorLuminance(bg);
  if (lum === null) return null;
  return lum < 0.5 ? "dark" : "light";
}

export type SidecarApiOutcome<T> =
  | { ok: true; data: T }
  | { ok: false; error: string; status?: number; networkError?: boolean };

async function postSidecarTool<T>(
  ctx: SidecarContext,
  toolName: string,
  bodyObj: Record<string, unknown>,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
  };
  if (ctx.token) {
    headers["X-Sidecar-Token"] = ctx.token;
  }

  try {
    const resp = await fetch(`/_api/${toolName}`, {
      method: "POST",
      credentials: "same-origin",
      headers,
      body: JSON.stringify(bodyObj),
    });

    let rawJson: unknown = null;
    try {
      rawJson = await resp.json();
    } catch {
      rawJson = null;
    }

    if (!resp.ok) {
      const msg =
        rawJson &&
        typeof rawJson === "object" &&
        "error" in rawJson &&
        typeof (rawJson as { error?: unknown }).error === "string"
          ? (rawJson as { error: string }).error
          : `Request failed (HTTP ${resp.status})`;
      return { ok: false, error: msg, status: resp.status };
    }

    if (
      rawJson &&
      typeof rawJson === "object" &&
      "ok" in rawJson &&
      (rawJson as { ok?: unknown }).ok === false &&
      "error" in rawJson &&
      typeof (rawJson as { error?: unknown }).error === "string"
    ) {
      return {
        ok: false,
        error: (rawJson as { error: string }).error,
        status: resp.status,
      };
    }

    const parsed = parser(rawJson);
    if (parsed === null) {
      return { ok: false, error: `Unexpected response from ${toolName}.`, status: resp.status };
    }
    return { ok: true, data: parsed };
  } catch (err) {
    return { ok: false, error: formatCaughtError(err), networkError: true };
  }
}

export async function callSidecarApi<K extends AllowedSidecarTool, T>(
  ctx: SidecarContext,
  toolName: K,
  args: SidecarToolArgsMap[K],
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  if (!ALLOWED_SIDECAR_TOOLS.has(toolName)) {
    return { ok: false, error: `Unsupported sidecar action: ${toolName}` };
  }
  const bodyObj: Record<string, unknown> = {};
  Object.assign(bodyObj, args);
  if (ctx.conversationId && CONVERSATION_SCOPED_TOOLS.has(toolName)) {
    bodyObj.conversation_id = ctx.conversationId;
  }
  return postSidecarTool(ctx, toolName, bodyObj, parser);
}

export async function callSidecarDynamic<T>(
  ctx: SidecarContext,
  toolName: string,
  args: unknown,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  if (!ALLOWED_SIDECAR_TOOLS.has(toolName)) {
    return { ok: false, error: `Unsupported sidecar action: ${toolName}` };
  }
  const bodyObj: Record<string, unknown> =
    args && typeof args === "object" && !Array.isArray(args)
      ? { ...(args as Record<string, unknown>) }
      : {};
  if (ctx.conversationId && CONVERSATION_SCOPED_TOOLS.has(toolName)) {
    bodyObj.conversation_id = ctx.conversationId;
  }
  return postSidecarTool(ctx, toolName, bodyObj, parser);
}

export async function saveCustomEndpointApi<T>(
  ctx: SidecarContext,
  args: SaveCustomEndpointArgs,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  return callSidecarApi(ctx, "save_custom_endpoint", args, parser);
}

export async function deleteCustomEndpointApi<T>(
  ctx: SidecarContext,
  args: DeleteCustomEndpointArgs,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  return callSidecarApi(ctx, "delete_custom_endpoint", args, parser);
}

export async function discoverCustomModelsApi<T>(
  ctx: SidecarContext,
  args: DiscoverCustomModelsArgs,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  return callSidecarApi(ctx, "discover_custom_models", args, parser);
}

export async function testCustomEndpointApi<T>(
  ctx: SidecarContext,
  args: TestCustomEndpointArgs,
  parser: (raw: unknown) => T | null,
): Promise<SidecarApiOutcome<T>> {
  return callSidecarApi(ctx, "test_custom_endpoint", args, parser);
}
