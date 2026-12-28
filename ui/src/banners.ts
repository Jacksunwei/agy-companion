import {
  copyTextWithFallback,
  createIcon,
  el,
  formatCatalogRefreshCopy,
  quitReopenCapitalized,
  quitReopenSentence,
} from "./dom.ts";
import {
  formatCatalogRefreshWaitHint,
  hasConfiguredByomProvider,
  isWriteInFlight,
  supportsLsFastReload,
} from "./state.ts";
import type { AppState } from "./types.ts";

export interface BannerActions {
  onRecheck: () => void;
  onEnableProxy: () => void;
  onDismissCatalogReminder: () => void;
  onToast: (message: string) => void;
  onReloadPanel?: () => void;
  onReopenWithCompanion: () => void;
  onCancelReopen: () => void;
}

const DEFAULT_MANUAL_SNIPPET =
  '[ -r "$HOME/.local/share/agy-companion/env.sh" ] && . "$HOME/.local/share/agy-companion/env.sh"';

export function computeBannerSignature(
  state: AppState,
  nowMs = Date.now(),
  browserAuthMode = false,
): string {
  if (state.standalone) {
    return "standalone";
  }

  const isStandaloneBrowser =
    state.snapshot?.host_surface === "standalone_browser" || browserAuthMode;

  if (state.sidecarStatus === "session_expired") {
    return isStandaloneBrowser ? "session_expired:standalone_browser" : "session_expired";
  }

  if (state.sidecarStatus === "disconnected") {
    return JSON.stringify([
      "sidecar_disconnected",
      state.refreshing,
      isStandaloneBrowser ? "standalone_browser" : "sidecar",
    ]);
  }

  if (state.loadError && !state.snapshot) {
    return JSON.stringify(["load_error", state.loadError, state.refreshing]);
  }

  const snap = state.snapshot;
  if (!snap) return "none";

  const platform = snap.platform;
  const hostSurface = snap.host_surface ?? "desktop_sidecar";
  const li = snap.launcher_integration;
  const writeBusy = isWriteInFlight(state);

  if (li && li.state === "manual_required") {
    const snippet = li.manual_snippet?.trim() || DEFAULT_MANUAL_SNIPPET;
    return JSON.stringify([
      "manual_required",
      platform,
      hostSurface,
      snippet,
      state.refreshing || writeBusy,
    ]);
  }

  if (!snap.proxy.reachable) {
    return JSON.stringify(["proxy_offline", platform, hostSurface]);
  }

  const byomConfigured = hasConfiguredByomProvider(snap, state.openCodeGoConfigured === true);
  const suppressProxySetupNags = snap.ls_telemetry_active && !byomConfigured;
  const hybridActive = li?.hybrid_active === true;

  if (
    !suppressProxySetupNags &&
    platform !== "windows" &&
    li &&
    !li.enabled &&
    li.state !== "unsupported"
  ) {
    return JSON.stringify([
      "proxy_disabled",
      platform,
      hostSurface,
      hybridActive,
      state.updatingIntegration,
      !state.connected || writeBusy,
    ]);
  }

  if (
    !suppressProxySetupNags &&
    platform === "windows" &&
    hostSurface === "desktop_sidecar" &&
    !hybridActive
  ) {
    return JSON.stringify([
      "reopen_windows",
      snap.reopen_pending,
      !state.connected || writeBusy,
    ]);
  }

  if (!suppressProxySetupNags && hostSurface === "hub_sidecar" && !hybridActive) {
    return JSON.stringify(["reopen_hub", platform]);
  }

  if (!suppressProxySetupNags && hostSurface === "standalone_browser" && !hybridActive) {
    return JSON.stringify(["proxy_ready_standalone", platform, hostSurface]);
  }

  if (!suppressProxySetupNags && platform !== "windows" && li && li.enabled && !hybridActive) {
    return JSON.stringify(["reopen_unix", platform, hostSurface]);
  }

  if (hybridActive && state.catalogRefreshReminder) {
    const lsWarmed =
      supportsLsFastReload(platform, hostSurface) && state.catalogRefreshReminder.lsCacheWarmed;
    if (lsWarmed) {
      return JSON.stringify(["catalog_refresh", platform, hostSurface, "ls_warmed"]);
    }
    const waitHint = formatCatalogRefreshWaitHint(snap.last_catalog_refresh_at_ms, nowMs);
    return JSON.stringify(["catalog_refresh", platform, hostSurface, waitHint]);
  }

  return "none";
}

export function buildBannerNode(
  state: AppState,
  actions: BannerActions,
  nowMs = Date.now(),
  browserAuthMode = false,
): HTMLElement | null {
  if (state.standalone) {
    const b = el("aside", "banner info");
    b.setAttribute("aria-label", "Preview mode");
    const ic = el("span", "ic");
    ic.append(createIcon("info"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Preview mode"),
      el(
        "span",
        "sub",
        "Open Antigravity Companion from Antigravity to manage live settings and local proxy telemetry.",
      ),
    );
    b.append(ic, txt);
    return b;
  }

  const isStandaloneBrowser =
    state.snapshot?.host_surface === "standalone_browser" || browserAuthMode;

  if (state.sidecarStatus === "session_expired") {
    const b = el("div", "banner warn");
    b.setAttribute("role", "alert");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Session expired"),
      el(
        "span",
        "sub",
        isStandaloneBrowser
          ? "Re-run 'agy-companion ui' or open a fresh link to reconnect."
          : "Close and reopen the Antigravity Companion panel to reconnect with a fresh session token.",
      ),
    );
    if (!isStandaloneBrowser && actions.onReloadPanel) {
      const act = el("div", "b-act");
      const row = el("div", "b-act-row");
      const reloadBtn = el("button", "btn btn-sm", "Reload panel");
      reloadBtn.type = "button";
      reloadBtn.addEventListener("click", () => actions.onReloadPanel?.());
      row.append(reloadBtn);
      act.append(row);
      b.append(ic, txt, act);
    } else {
      b.append(ic, txt);
    }
    return b;
  }

  if (state.sidecarStatus === "disconnected") {
    const b = el("div", "banner warn");
    b.setAttribute("role", "alert");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, isStandaloneBrowser ? "UI server stopped" : "Companion sidecar unreachable"),
      el(
        "span",
        "sub",
        isStandaloneBrowser
          ? "UI server stopped \u2014 re-run 'agy-companion ui' to reconnect."
          : "Unable to reach the companion sidecar. Retrying in the background.",
      ),
    );
    const act = el("div", "b-act");
    const row = el("div", "b-act-row");
    const retryBtn = el("button", "btn btn-sm", "Re-check");
    retryBtn.type = "button";
    retryBtn.disabled = state.refreshing;
    retryBtn.addEventListener("click", () => actions.onRecheck());
    row.append(retryBtn);
    act.append(row);
    b.append(ic, txt, act);
    return b;
  }

  if (state.loadError && !state.snapshot) {
    const b = el("div", "banner warn");
    b.setAttribute("role", "alert");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Unable to load companion state"),
      el("span", "sub", state.loadError),
    );
    const act = el("div", "b-act");
    const row = el("div", "b-act-row");
    const retryBtn = el("button", "btn btn-sm", "Re-check");
    retryBtn.type = "button";
    retryBtn.disabled = state.refreshing;
    retryBtn.addEventListener("click", () => actions.onRecheck());
    row.append(retryBtn);
    act.append(row);
    b.append(ic, txt, act);
    return b;
  }

  const snap = state.snapshot;
  if (!snap) return null;

  const platform = snap.platform;
  const hostSurface = snap.host_surface ?? "desktop_sidecar";
  const li = snap.launcher_integration;
  const writeBusy = isWriteInFlight(state);

  // Priority 1: Symlinked or read-only shell profile requiring one manual line
  if (li && li.state === "manual_required") {
    const b = el("div", "banner warn");
    b.setAttribute("role", "status");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "One manual step needed"),
      el(
        "span",
        "sub",
        `Your shell profile is symlinked. Add this line, then ${quitReopenSentence(platform, hostSurface)}:`,
      ),
    );

    const act = el("div", "b-act");
    const snippet = li.manual_snippet?.trim() || DEFAULT_MANUAL_SNIPPET;
    const chip = el("div", "cmd");
    const code = el("code", null, snippet);
    code.title = snippet;
    const copyBtn = el("button", "btn btn-sm", "Copy");
    copyBtn.type = "button";
    copyBtn.addEventListener("click", () => {
      void copyTextWithFallback(snippet).then((ok) => {
        if (ok) {
          copyBtn.textContent = "Copied";
          window.setTimeout(() => {
            copyBtn.textContent = "Copy";
          }, 1600);
        } else {
          actions.onToast("Select and copy the shell snippet manually");
        }
      });
    });
    chip.append(code, copyBtn);

    const row = el("div", "b-act-row");
    const recheckBtn = el("button", "btn btn-sm", "Re-check");
    recheckBtn.type = "button";
    recheckBtn.disabled = state.refreshing || writeBusy;
    recheckBtn.addEventListener("click", () => actions.onRecheck());
    row.append(recheckBtn);

    act.append(chip, row);
    b.append(ic, txt, act);
    return b;
  }

  // Priority 2: Local proxy unreachable
  if (!snap.proxy.reachable) {
    const b = el("div", "banner warn");
    b.setAttribute("role", "alert");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Local proxy offline"),
      el(
        "span",
        "sub",
        `Retrying automatically in background. If this persists, ${quitReopenSentence(platform, hostSurface)}.`,
      ),
    );
    b.append(ic, txt);
    return b;
  }

  // When live Antigravity LS telemetry is active and no BYOM provider is configured,
  // built-in monitoring works without proxy injection — avoid nagging about proxy
  // opt-out or reopening Antigravity for custom models the user hasn't configured.
  const byomConfigured = hasConfiguredByomProvider(snap, state.openCodeGoConfigured === true);
  const suppressProxySetupNags = snap.ls_telemetry_active && !byomConfigured;
  const hybridActive = li?.hybrid_active === true;

  // Priority 3: Explicit Unix opt-out (local proxy hook disabled)
  if (
    !suppressProxySetupNags &&
    platform !== "windows" &&
    li &&
    !li.enabled &&
    li.state !== "unsupported"
  ) {
    const b = el("div", "banner warn");
    b.setAttribute("role", "status");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    const disabledHybridCopy =
      hostSurface === "hub_sidecar"
        ? "Enabled models still work in this session, but won't load after you restart agy --hub."
        : hostSurface === "standalone_browser"
          ? "Enabled models still work in this session, but won't load in your next agy session."
          : "Enabled models still work in this session, but won't load after you reopen Antigravity.";
    const disabledCopy =
      hostSurface === "hub_sidecar"
        ? "Your enabled models won't appear in agy --hub. Re-enable the proxy, then restart agy --hub."
        : hostSurface === "standalone_browser"
          ? "Your enabled models won't load automatically. Re-enable the proxy, then start a new agy session."
          : `Your enabled models won't appear in Antigravity. Re-enable the proxy, then ${quitReopenSentence(platform)}.`;
    txt.append(
      el(
        "b",
        null,
        hybridActive ? "Local proxy disabled for next launch" : "Local proxy is disabled",
      ),
      el("span", "sub", hybridActive ? disabledHybridCopy : disabledCopy),
    );
    const act = el("div", "b-act");
    const row = el("div", "b-act-row");
    const enableBtn = el(
      "button",
      "btn btn-primary btn-sm",
      state.updatingIntegration ? "Re-enabling\u2026" : "Re-enable proxy",
    );
    enableBtn.type = "button";
    enableBtn.disabled = !state.connected || writeBusy;
    enableBtn.addEventListener("click", () => actions.onEnableProxy());
    row.append(enableBtn);
    act.append(row);
    b.append(ic, txt, act);
    return b;
  }

  // Priority 4: Enabled (or Windows) but Antigravity / agy --hub has not reconnected yet
  if (
    !suppressProxySetupNags &&
    platform === "windows" &&
    hostSurface === "desktop_sidecar" &&
    !hybridActive
  ) {
    return buildWindowsReopenBanner(
      snap.reopen_pending,
      !state.connected || writeBusy,
      actions,
    );
  }

  if (!suppressProxySetupNags && hostSurface === "hub_sidecar" && !hybridActive) {
    const b = el("aside", "banner warn");
    b.setAttribute("aria-label", "Restart agy --hub");
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Restart agy --hub"),
      el(
        "span",
        "sub",
        "The local proxy is enabled. Restart agy --hub to load your enabled models.",
      ),
    );
    b.append(ic, txt);
    return b;
  }

  if (!suppressProxySetupNags && hostSurface === "standalone_browser" && !hybridActive) {
    const b = el("aside", "banner info");
    b.setAttribute("aria-label", "Local proxy is ready");
    const ic = el("span", "ic");
    ic.append(createIcon("info"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Local proxy is ready"),
      el("span", "sub", "Start agyc or agyc --hub to load your enabled models."),
    );
    b.append(ic, txt);
    return b;
  }

  if (!suppressProxySetupNags && platform !== "windows" && li && li.enabled && !hybridActive) {
    const b = el("aside", "banner warn");
    const title = quitReopenCapitalized(platform, hostSurface);
    b.setAttribute("aria-label", hostSurface === "desktop_sidecar" ? "Reopen Antigravity" : title);
    const ic = el("span", "ic");
    ic.append(createIcon("warn"));
    const txt = el("div", "txt");
    txt.append(
      el("b", null, title),
      el(
        "span",
        "sub",
        `The local proxy is enabled. ${title} to use your enabled models.`,
      ),
    );
    b.append(ic, txt);
    return b;
  }

  // Priority 5: Post-change model-selector update reminder (only when proxy is wired in)
  if (hybridActive && state.catalogRefreshReminder) {
    const b = el("div", "banner info banner-dismissible");
    b.setAttribute("role", "status");
    const ic = el("span", "ic");
    ic.append(createIcon("info"));
    const lsWarmed =
      supportsLsFastReload(platform, hostSurface) && state.catalogRefreshReminder.lsCacheWarmed;
    const waitHint = formatCatalogRefreshWaitHint(snap.last_catalog_refresh_at_ms, nowMs);
    const txt = el("div", "txt");
    txt.append(
      el("b", null, "Model list updated"),
      el("span", "sub", formatCatalogRefreshCopy(platform, waitHint, lsWarmed, hostSurface)),
    );
    const dismissBtn = el("button", "banner-dismiss");
    dismissBtn.type = "button";
    dismissBtn.setAttribute("aria-label", "Dismiss");
    dismissBtn.title = "Dismiss";
    dismissBtn.append(createIcon("close"));
    dismissBtn.addEventListener("click", () => actions.onDismissCatalogReminder());
    b.append(ic, txt, dismissBtn);
    return b;
  }

  return null;
}

function kbd(text: string): HTMLElement {
  return el("b", "kbd", text);
}

// Windows: Antigravity was opened without the Companion launcher (taskbar pin or regular
// shortcut). Offer a one-click reopen (a detached helper waits for the user to quit, then
// relaunches via Companion) plus collapsed manual steps; pending state is cancellable.
function buildWindowsReopenBanner(
  pending: boolean,
  disabled: boolean,
  actions: BannerActions,
): HTMLElement {
  const b = el("aside", pending ? "banner info" : "banner warn");
  b.setAttribute("aria-label", "Reopen Antigravity");
  const ic = el("span", "ic");
  const txt = el("div", "txt");
  const act = el("div", "b-act");
  const row = el("div", "b-act-row");
  act.append(row);

  if (pending) {
    b.setAttribute("role", "status");
    const spin = el("span", "spin");
    spin.setAttribute("aria-hidden", "true");
    ic.append(spin);
    const sub = el("span", "sub");
    sub.append(
      "Quit Antigravity (",
      kbd("File \u2192 Exit"),
      " or tray icon \u2192 ",
      kbd("Quit"),
      "). Companion will reopen it with your models automatically.",
    );
    txt.append(el("b", null, "Waiting for Antigravity to quit\u2026"), sub);
    const cancelBtn = el("button", "btn btn-sm", "Cancel");
    cancelBtn.type = "button";
    cancelBtn.disabled = disabled;
    cancelBtn.addEventListener("click", () => actions.onCancelReopen());
    row.append(cancelBtn);
    b.append(ic, txt, act);
    return b;
  }

  ic.append(createIcon("warn"));
  txt.append(
    el("b", null, "Your enabled models aren't loaded yet"),
    el(
      "span",
      "sub",
      "This Antigravity window was opened from the taskbar or the regular Antigravity shortcut, which skips Companion.",
    ),
  );
  const reopenBtn = el("button", "btn btn-primary btn-sm", "Reopen with Companion");
  reopenBtn.type = "button";
  reopenBtn.disabled = disabled;
  reopenBtn.addEventListener("click", () => actions.onReopenWithCompanion());
  row.append(reopenBtn);

  const details = el("details", "b-hint");
  const summary = el("summary");
  const chev = el("span", "b-hint-chev", "\u203a");
  chev.setAttribute("aria-hidden", "true");
  summary.append(chev, el("span", null, "Prefer to do it yourself?"));
  const steps = el("ol");
  const quit = el("li");
  quit.append(
    "Fully quit Antigravity \u2014 ",
    kbd("File \u2192 Exit"),
    ", or right-click its tray icon \u2192 ",
    kbd("Quit"),
    ".",
  );
  const open = el("li");
  open.append("Open ", kbd("Antigravity (Companion)"), " from the Start Menu.");
  const pin = el("li");
  pin.append(
    "Tip: right-click that shortcut \u2192 ",
    kbd("Pin to taskbar"),
    ", and unpin the regular Antigravity icon so this doesn't happen again.",
  );
  steps.append(quit, open, pin);
  details.append(summary, steps);
  act.append(details);

  b.append(ic, txt, act);
  return b;
}
