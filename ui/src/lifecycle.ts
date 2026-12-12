import { detectTimerDriftWake, nextPollDelayMs } from "./state.ts";
import { inferThemeFromCssVars } from "./transport.ts";
import type { AppState } from "./types.ts";

export const FOCUS_RECHECK_MIN_GAP_MS = 2_000;

export interface WakeRefreshOptions {
  wake?: boolean;
  online?: boolean;
}

export interface LifecycleWindow {
  setTimeout: (cb: () => void, delay?: number) => number;
  clearTimeout: (id: number) => void;
  addEventListener: (type: string, listener: (event: unknown) => void) => void;
  removeEventListener?: (type: string, listener: (event: unknown) => void) => void;
}

export interface LifecycleDocument {
  readonly hidden: boolean;
  readonly documentElement?: {
    style?: {
      setProperty: (name: string, value: string) => void;
    };
  };
  addEventListener: (type: string, listener: (event: unknown) => void) => void;
  removeEventListener?: (type: string, listener: (event: unknown) => void) => void;
}

export type LifecycleState = Pick<
  AppState,
  | "connected"
  | "standalone"
  | "sidecarStatus"
  | "snapshot"
  | "unhealthyStreak"
  | "codexAuthorizeUrl"
>;

export interface HostMessageHandlers {
  applyCssVar: (key: string, value: string) => void;
  onHostTheme: (theme: "dark" | "light") => void;
  onHostRefresh: () => void;
}

export interface LifecycleControllerDeps {
  state: LifecycleState;
  enableHostMessages: boolean;
  onRefresh: (isBackgroundPoll: boolean, wakeOpts?: WakeRefreshOptions) => void;
  onWake: () => void;
  onPageHide: (persisted: boolean) => void;
  onDestroy: () => void;
  onHostTheme: (theme: "dark" | "light") => void;
  onHostRefresh: () => void;
  onEscapeKey?: () => void;
  win?: LifecycleWindow;
  doc?: LifecycleDocument;
  nowMs?: () => number;
  focusRecheckMinGapMs?: number;
}

export interface LifecycleController {
  clearPollTimer: () => void;
  scheduleNextPoll: () => void;
  triggerWakeRecheck: (online?: boolean) => void;
  markPollCompleted: (atMs?: number) => void;
  isDestroyed: () => boolean;
  destroy: () => void;
}

export function dispatchHostMessage(data: unknown, handlers: HostMessageHandlers): void {
  if (!data || typeof data !== "object") return;
  const msg = data as { type?: unknown; payload?: { cssVariables?: unknown } };
  if (msg.type === "theme-change") {
    const vars = msg.payload?.cssVariables;
    if (!vars || typeof vars !== "object" || Array.isArray(vars)) return;
    const sanitizedVars: Record<string, string> = {};
    for (const [key, value] of Object.entries(vars)) {
      if (key.startsWith("--") && typeof value === "string") {
        sanitizedVars[key] = value;
        handlers.applyCssVar(key, value);
      }
    }
    const theme = inferThemeFromCssVars(sanitizedVars);
    if (theme) {
      handlers.onHostTheme(theme);
    }
  } else if (msg.type === "companion-refresh") {
    handlers.onHostRefresh();
  }
}

export function createLifecycleController(deps: LifecycleControllerDeps): LifecycleController {
  const { state } = deps;
  const win = deps.win ?? (window as unknown as LifecycleWindow);
  const doc = deps.doc ?? (document as unknown as LifecycleDocument);
  const now = deps.nowMs ?? (() => Date.now());
  const minGapMs = deps.focusRecheckMinGapMs ?? FOCUS_RECHECK_MIN_GAP_MS;

  let pollTimer: number | null = null;
  let pollEpoch = 0;
  let destroyed = false;
  let lastPollCompletedAt = 0;

  function clearPollTimer(): void {
    pollEpoch += 1;
    if (pollTimer !== null) {
      win.clearTimeout(pollTimer);
      pollTimer = null;
    }
  }

  function markPollCompleted(atMs?: number): void {
    lastPollCompletedAt = atMs !== undefined && Number.isFinite(atMs) ? atMs : now();
  }

  function scheduleNextPoll(): void {
    clearPollTimer();
    if (
      destroyed ||
      !state.connected ||
      state.standalone ||
      doc.hidden ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    const reachable = state.snapshot?.proxy.reachable ?? true;
    const codexPending =
      state.snapshot?.codex_login_pending === true ||
      (state.codexAuthorizeUrl !== null &&
        state.snapshot?.config.providers.codex.authenticated !== true);
    const antigravityLoading =
      state.snapshot?.antigravity_subscription == null &&
      state.snapshot?.antigravity_subscription_state === "loading";
    const delayMs = nextPollDelayMs(
      reachable,
      state.unhealthyStreak,
      codexPending,
      antigravityLoading,
    );
    const scheduledAtMs = now();
    const myEpoch = pollEpoch;
    pollTimer = win.setTimeout(() => {
      if (myEpoch !== pollEpoch) return;
      pollTimer = null;
      if (
        !destroyed &&
        state.connected &&
        !state.standalone &&
        !doc.hidden &&
        state.sidecarStatus !== "session_expired"
      ) {
        const drifted = detectTimerDriftWake(scheduledAtMs, delayMs, now());
        deps.onRefresh(true, drifted ? { wake: true } : undefined);
      }
    }, delayMs);
  }

  function triggerWakeRecheck(online = false): void {
    if (
      destroyed ||
      !state.connected ||
      state.standalone ||
      doc.hidden ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    deps.onWake();
    if (online || now() - lastPollCompletedAt >= minGapMs) {
      deps.onRefresh(true, online ? { wake: true, online: true } : { wake: true });
    } else {
      scheduleNextPoll();
    }
  }

  const onVisibilityChange = (): void => {
    if (destroyed) return;
    if (doc.hidden) {
      clearPollTimer();
    } else {
      triggerWakeRecheck(false);
    }
  };

  const onFocus = (): void => {
    if (destroyed) return;
    triggerWakeRecheck(false);
  };

  const onOnline = (): void => {
    if (destroyed) return;
    triggerWakeRecheck(true);
  };

  const onPageHide = (event: unknown): void => {
    if (destroyed) return;
    const persisted = Boolean((event as { persisted?: unknown } | null | undefined)?.persisted);
    clearPollTimer();
    deps.onPageHide(persisted);
    if (!persisted) {
      destroy();
    }
  };

  const onPageShow = (event: unknown): void => {
    if (destroyed) return;
    const persisted = Boolean((event as { persisted?: unknown } | null | undefined)?.persisted);
    if (persisted) {
      triggerWakeRecheck(false);
    }
  };

  const onKeyDown = deps.onEscapeKey
    ? (event: unknown): void => {
        if (destroyed) return;
        if ((event as { key?: unknown } | null | undefined)?.key === "Escape") {
          deps.onEscapeKey?.();
        }
      }
    : null;

  const onMessage = deps.enableHostMessages
    ? (event: unknown): void => {
        if (destroyed) return;
        dispatchHostMessage((event as { data?: unknown } | null | undefined)?.data, {
          applyCssVar: (key, value) => {
            doc.documentElement?.style?.setProperty(key, value);
          },
          onHostTheme: deps.onHostTheme,
          onHostRefresh: deps.onHostRefresh,
        });
      }
    : null;

  function destroy(): void {
    if (destroyed) return;
    destroyed = true;
    clearPollTimer();
    doc.removeEventListener?.("visibilitychange", onVisibilityChange);
    win.removeEventListener?.("focus", onFocus);
    win.removeEventListener?.("online", onOnline);
    win.removeEventListener?.("pagehide", onPageHide);
    win.removeEventListener?.("pageshow", onPageShow);
    if (onKeyDown) {
      doc.removeEventListener?.("keydown", onKeyDown);
    }
    if (onMessage) {
      win.removeEventListener?.("message", onMessage);
    }
    deps.onDestroy();
  }

  doc.addEventListener("visibilitychange", onVisibilityChange);
  win.addEventListener("focus", onFocus);
  win.addEventListener("online", onOnline);
  win.addEventListener("pagehide", onPageHide);
  win.addEventListener("pageshow", onPageShow);
  if (onKeyDown) {
    doc.addEventListener("keydown", onKeyDown);
  }
  if (onMessage) {
    win.addEventListener("message", onMessage);
  }

  return {
    clearPollTimer,
    scheduleNextPoll,
    triggerWakeRecheck,
    markPollCompleted,
    isDestroyed: () => destroyed,
    destroy,
  };
}
