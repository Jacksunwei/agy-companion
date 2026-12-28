import {
  el,
  formatAccountPlanSummary,
  formatMb,
  formatRamMb,
  quitReopenSentence,
  supportsNativePopover,
  svgEl,
} from "./dom.ts";
import { DEFAULT_CONFIG } from "./catalogs.ts";
import type { AppState } from "./types.ts";

export const REPO_URL = "https://github.com/Jacksunwei/agy-companion";
export const REPO_DISPLAY = "github.com/Jacksunwei/agy-companion";

export interface FooterDeps {
  /** Opens an external URL in the host browser (app falls back to clipboard copy). */
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
}

export interface FooterController {
  footer: HTMLElement;
  ramEl: HTMLElement;
  popover: HTMLElement;
  update: (state: AppState) => void;
  closePopover: () => void;
  isPopoverOpen: () => boolean;
  destroy: () => void;
}

export function createFooterController(
  container: HTMLElement,
  deps: FooterDeps,
): FooterController {
  const footer = el("footer", "status-bar");

  // Left trigger: stable DOM button (never destroyed across background polls)
  const trigger = el("button", "status-trigger");
  trigger.type = "button";
  trigger.setAttribute("aria-expanded", "false");
  trigger.setAttribute("aria-controls", "status-popover");
  trigger.setAttribute("popovertarget", "status-popover");

  const statusDot = el("span", "sdot ok");
  const statusLabel = el("span", null, "Live");
  trigger.append(statusDot, statusLabel);

  // Right indicator: quiet XX MB RAM when reachable & available (hidden offline)
  const ramEl = el("span", "footer-ram mono num");
  ramEl.hidden = true;

  // Far-right GitHub repository link (icon-only; opens the project repo)
  const repoEl = el("button", "footer-repo");
  repoEl.type = "button";
  repoEl.setAttribute(
    "aria-label",
    "Open the Antigravity Companion repository on GitHub",
  );
  const repoIcon = svgEl("svg", {
    viewBox: "0 0 16 16",
    "aria-hidden": "true",
    focusable: "false",
  });
  repoIcon.append(
    svgEl("path", {
      d: "M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0 0 16 8c0-4.42-3.58-8-8-8Z",
      fill: "currentColor",
    }),
  );
  repoEl.append(repoIcon);
  repoEl.addEventListener("click", () => {
    deps.onOpenExternalUrl(REPO_URL, REPO_DISPLAY);
  });

  footer.append(trigger, ramEl, repoEl);

  // Anchored upward health popover (strictly proxy health rows ONLY)
  const popover = el("div", "footer-popover pop-left");
  popover.id = "status-popover";
  popover.setAttribute("popover", "auto");
  popover.setAttribute("role", "region");
  popover.setAttribute("aria-label", "Proxy health");

  const supportsPopover = supportsNativePopover(popover);
  if (!supportsPopover) {
    popover.hidden = true;
  }

  const popHdr = el("div", "pop-hdr");
  const popTitle = el("span", null, "Companion");
  const popTag = el("span", "tag tag-ok", "Live");
  popHdr.append(popTitle, popTag);

  const kvList = el("div", "kv-list");

  const createKvRow = (keyLabel: string, valueClass: string) => {
    const row = el("div", "kv-row");
    const k = el("span", "kv-k", keyLabel);
    const v = el("span", valueClass ? `kv-v ${valueClass}` : "kv-v", "\u2014");
    row.append(k, v);
    kvList.append(row);
    return { row, valueEl: v };
  };

  const endpointRow = createKvRow("Address", "mono num");
  const planRow = createKvRow("Plan", "");
  const versionRow = createKvRow("Version", "mono num");
  const memoryRow = createKvRow("Memory", "mono num");
  const issueRow = createKvRow("Issue", "warn");
  issueRow.row.hidden = true;

  popover.append(popHdr, kvList);

  let open = false;
  let hoverTimer: number | null = null;
  let hoverDismissed = false;
  let openedByMouseDown = false;
  let pointerDownOnTrigger = false;
  let openedByHoverAt = 0;

  const isNativeOpen = (): boolean =>
    typeof popover.matches === "function" ? popover.matches(":popover-open") : open;

  const cancelHoverTimer = () => {
    if (hoverTimer !== null) {
      window.clearTimeout(hoverTimer);
      hoverTimer = null;
    }
  };

  const setOpen = (next: boolean) => {
    if (supportsPopover) {
      const currentlyOpen = isNativeOpen();
      if (next) {
        if (!currentlyOpen) {
          try {
            popover.showPopover({ source: trigger });
          } catch {
            // Guard against disconnected node or unsupported invocation state
          }
        }
      } else if (currentlyOpen) {
        try {
          popover.hidePopover();
        } catch {
          // Guard against disconnected node or unsupported invocation state
        }
      }
      open = next;
      trigger.setAttribute("aria-expanded", String(open));
      return;
    }
    open = next;
    popover.hidden = !open;
    trigger.setAttribute("aria-expanded", String(open));
  };

  const openPopover = () => {
    cancelHoverTimer();
    if (!open || (supportsPopover && !isNativeOpen())) setOpen(true);
  };

  const closePopover = () => {
    cancelHoverTimer();
    if (open || (supportsPopover && isNativeOpen())) setOpen(false);
  };

  const scheduleClose = () => {
    cancelHoverTimer();
    hoverTimer = window.setTimeout(() => {
      hoverTimer = null;
      if (open || (supportsPopover && isNativeOpen())) setOpen(false);
    }, 160);
  };

  const handleBlur = (e: FocusEvent) => {
    const next = e.relatedTarget;
    if (next instanceof Node) {
      if (next === trigger || popover.contains(next)) return;
    }
    cancelHoverTimer();
    if (open || (supportsPopover && isNativeOpen())) setOpen(false);
  };

  trigger.addEventListener("mouseenter", () => {
    if (hoverDismissed) return;
    const wasOpen = supportsPopover ? isNativeOpen() : open;
    openPopover();
    if (supportsPopover && !wasOpen) {
      openedByHoverAt = Date.now();
    }
  });
  trigger.addEventListener("mouseleave", () => {
    pointerDownOnTrigger = false;
    if (hoverDismissed) hoverDismissed = false;
    scheduleClose();
  });
  trigger.addEventListener("mousedown", () => {
    if (supportsPopover) {
      pointerDownOnTrigger = true;
    } else {
      openedByMouseDown = !open;
    }
  });
  trigger.addEventListener("focus", () => {
    if (supportsPopover && pointerDownOnTrigger) return;
    openPopover();
  });
  trigger.addEventListener("blur", (e) => {
    pointerDownOnTrigger = false;
    handleBlur(e);
  });
  trigger.addEventListener("click", (e) => {
    cancelHoverTimer();
    if (supportsPopover) {
      pointerDownOnTrigger = false;
      const currentlyOpen = isNativeOpen();
      if (currentlyOpen && openedByHoverAt > 0 && Date.now() - openedByHoverAt < 250) {
        openedByHoverAt = 0;
        hoverDismissed = false;
        e.preventDefault();
        return;
      }
      openedByHoverAt = 0;
      hoverDismissed = currentlyOpen;
      return;
    }
    e.stopPropagation();
    if (openedByMouseDown) {
      openedByMouseDown = false;
      hoverDismissed = false;
      if (!open) setOpen(true);
      return;
    }
    if (open) {
      setOpen(false);
      hoverDismissed = true;
    } else {
      hoverDismissed = false;
      setOpen(true);
    }
  });

  popover.addEventListener("mouseenter", cancelHoverTimer);
  popover.addEventListener("mouseleave", scheduleClose);
  popover.addEventListener("focusout", (e) => handleBlur(e));

  const onPopoverToggle = (e: Event) => {
    const toggleEvent = e as ToggleEvent;
    const nextOpen =
      typeof toggleEvent.newState === "string"
        ? toggleEvent.newState === "open"
        : isNativeOpen();
    open = nextOpen;
    trigger.setAttribute("aria-expanded", String(open));
    if (!open) {
      openedByHoverAt = 0;
      cancelHoverTimer();
    }
  };

  const onDocumentClick = (e: MouseEvent) => {
    if (!open) return;
    const target = e.target;
    if (target instanceof Node && (trigger.contains(target) || popover.contains(target))) {
      return;
    }
    closePopover();
  };

  if (supportsPopover) {
    popover.addEventListener("toggle", onPopoverToggle);
  } else {
    document.addEventListener("click", onDocumentClick);
  }

  container.append(footer, popover);

  const update = (state: AppState) => {
    const snap = state.snapshot;
    const host = snap?.config.proxy.host ?? DEFAULT_CONFIG.proxy.host;
    const port = snap?.config.proxy.port ?? DEFAULT_CONFIG.proxy.port;
    const endpointText = `${host}:${port}`;

    const reachable = snap ? snap.proxy.reachable : false;
    const updateState = snap?.update?.state ?? null;
    const suppressVersionSkew = updateState === "upgrading" || updateState === "upgraded";
    const versionSkew = snap ? snap.version_skew && !suppressVersionSkew : false;
    const platform = snap?.platform ?? "macos";
    const li = snap?.launcher_integration ?? null;
    const isUnixDisabled =
      platform !== "windows" &&
      li !== null &&
      !li.enabled &&
      li.state !== "manual_required" &&
      li.state !== "unsupported";

    const sidecarStatus = state.sidecarStatus ?? "connected";
    const sessionExpired = sidecarStatus === "session_expired";
    const sidecarDisconnected = sidecarStatus === "disconnected";

    // Left trigger pill
    if (sessionExpired) {
      trigger.className = "status-trigger is-warn";
      statusDot.className = "sdot warn";
      statusLabel.textContent = "Session expired";
    } else if (sidecarDisconnected) {
      trigger.className = "status-trigger is-warn";
      statusDot.className = "sdot warn";
      statusLabel.textContent = "Disconnected";
    } else if (!snap) {
      trigger.className = "status-trigger";
      statusDot.className = "sdot";
      statusLabel.textContent = state.standalone ? "Preview" : "Connecting\u2026";
    } else if (!reachable) {
      trigger.className = "status-trigger is-warn";
      statusDot.className = "sdot warn";
      statusLabel.textContent = "Proxy offline \u00b7 Retrying\u2026";
    } else if (isUnixDisabled) {
      trigger.className = "status-trigger is-warn";
      statusDot.className = "sdot warn";
      statusLabel.textContent = "Proxy disabled";
    } else if (versionSkew) {
      trigger.className = "status-trigger is-warn";
      statusDot.className = "sdot warn";
      statusLabel.textContent = "Reopen needed";
    } else {
      trigger.className = "status-trigger";
      statusDot.className = "sdot ok";
      statusLabel.textContent = "Live";
    }

    // Right side RAM indicator (visible ONLY when sidecar connected, proxy reachable & rss known)
    const rssBytes = snap?.proxy_rss_bytes ?? snap?.stats?.proxy_rss_bytes ?? null;
    if (
      !sessionExpired &&
      !sidecarDisconnected &&
      snap &&
      reachable &&
      rssBytes !== null &&
      rssBytes > 0
    ) {
      ramEl.textContent = formatRamMb(rssBytes);
      ramEl.hidden = false;
    } else {
      ramEl.textContent = "";
      ramEl.hidden = true;
    }

    // Popover header & strictly health-only rows
    popTitle.textContent = "Companion";
    if (sessionExpired) {
      popTag.className = "tag tag-warn";
      popTag.textContent = "Session expired";
    } else if (sidecarDisconnected) {
      popTag.className = "tag tag-warn";
      popTag.textContent = "Disconnected";
    } else if (!snap) {
      popTag.className = "tag";
      popTag.textContent = state.standalone ? "Preview" : "Connecting";
    } else if (!reachable) {
      popTag.className = "tag tag-warn";
      popTag.textContent = "Offline";
    } else if (isUnixDisabled) {
      popTag.className = "tag tag-warn";
      popTag.textContent = "Disabled";
    } else if (versionSkew) {
      popTag.className = "tag tag-warn";
      popTag.textContent = "Reopen needed";
    } else {
      popTag.className = "tag tag-ok";
      popTag.textContent = "Live";
    }

    endpointRow.valueEl.textContent = endpointText;
    planRow.valueEl.textContent = snap
      ? formatAccountPlanSummary(snap.account_plan)
      : "Auto-detect";

    const binVer = snap?.binary_version;
    const pVer = snap?.proxy.version;
    if (!snap) {
      versionRow.valueEl.textContent = "\u2014";
    } else if (reachable) {
      if (pVer && binVer && pVer !== binVer) {
        versionRow.valueEl.textContent = `v${pVer} (CLI v${binVer})`;
      } else if (pVer) {
        versionRow.valueEl.textContent = `v${pVer}`;
      } else if (binVer) {
        versionRow.valueEl.textContent = `v${binVer}`;
      } else {
        versionRow.valueEl.textContent = "\u2014";
      }
    } else {
      versionRow.valueEl.textContent = binVer ? `v${binVer}` : "\u2014";
    }

    memoryRow.valueEl.textContent =
      snap && reachable && rssBytes !== null && rssBytes > 0
        ? formatMb(rssBytes)
        : "\u2014";

    // Issue row (ONLY shown when unhealthy / offline / version-skewed / session expired / disconnected)
    let issueText: string | null = null;
    if (sessionExpired) {
      issueText =
        "Close and reopen the Antigravity Companion panel to reconnect with a fresh session token.";
    } else if (sidecarDisconnected) {
      issueText = "Companion sidecar is unreachable. Retrying automatically.";
    } else if (snap && !reachable) {
      issueText =
        snap.proxy.error?.trim() ||
        `Not responding on ${endpointText}. Retrying automatically.`;
    } else if (snap && versionSkew) {
      const runningVer = pVer ? `v${pVer}` : "unknown";
      const target = binVer ? ` to use v${binVer}` : "";
      issueText = `Running ${runningVer} \u2014 ${quitReopenSentence(platform, snap.host_surface ?? "desktop_sidecar")}${target}.`;
    } else if (snap && snap.proxy.error?.trim()) {
      issueText = snap.proxy.error.trim();
    }

    if (issueText) {
      issueRow.valueEl.textContent = issueText;
      issueRow.row.hidden = false;
    } else {
      issueRow.valueEl.textContent = "";
      issueRow.row.hidden = true;
    }
  };

  const destroy = () => {
    cancelHoverTimer();
    if (supportsPopover) {
      popover.removeEventListener("toggle", onPopoverToggle);
      if (isNativeOpen()) {
        try {
          popover.hidePopover();
        } catch {
          // Ignore if already detached
        }
      }
    } else {
      document.removeEventListener("click", onDocumentClick);
    }
    footer.remove();
    popover.remove();
  };

  return {
    footer,
    ramEl,
    popover,
    update,
    closePopover,
    isPopoverOpen: () => (supportsPopover ? isNativeOpen() : open),
    destroy,
  };
}
