import {
  copyTextWithFallback,
  el,
  quitReopenCapitalized,
  supportsNativePopover,
} from "./dom.ts";
import { createAutoDismissTimer } from "./state.ts";
import {
  compareSemVer,
  type AppState,
  type HostPlatform,
  type InstallChannel,
  type SettingsSnapshot,
  type UpdateStatusSnapshot,
} from "./types.ts";
import { resolveWhatsNew, type ResolvedWhatsNew } from "./whats_new.ts";

export const UPGRADE_POLL_INTERVAL_MS = 2_000;
export const UPGRADE_DISCONNECT_GRACE_MS = 10_000;
export const UPGRADE_MIN_DISCONNECT_POLLS = 5;
export const RELOAD_PILL_AUTO_DISMISS_MS = 10_000;
export const FRESH_CONFIRM_AUTO_DISMISS_MS = 2_500;

export interface UpdateHeaderActions {
  onCheckUpdate: () => void;
  onStartUpgrade: () => void;
  onReloadPanel: () => void;
  onOpenExternalUrl?: (url: string, displayUrl: string) => void;
  onToast: (message: string) => void;
}

export interface UpdateHeaderOptions {
  scheduleFn?: (cb: () => void, ms: number) => number;
  clearFn?: (id: number) => void;
  nowMs?: () => number;
  reloadPillAutoDismissMs?: number;
  freshConfirmAutoDismissMs?: number;
}

export interface UpdateHeaderRenderState {
  connected: boolean;
  standalone: boolean;
  snapshot: SettingsSnapshot | null;
  checkingUpdate: boolean;
  holdingUpgrading: boolean;
  optimisticUpdate: UpdateStatusSnapshot | null;
}

export interface UpdateHeaderController {
  versionBtn: HTMLButtonElement;
  upgradeBtn: HTMLButtonElement;
  versionPopover: HTMLElement;
  upgradePopover: HTMLElement;
  liveRegion: HTMLElement;
  update: (renderState: UpdateHeaderRenderState) => void;
  notifyManualCheckUpToDate: () => void;
  closePopovers: () => void;
  isAnyPopoverOpen: () => boolean;
  isVersionPopoverOpen: () => boolean;
  isUpgradePopoverOpen: () => boolean;
  destroy: () => void;
}

export function formatChannelLabel(channel: InstallChannel): string {
  return channel === "local" ? "local dev" : channel;
}

export function formatRelativeAge(timestampMs: number, nowMs = Date.now()): string {
  if (!Number.isFinite(timestampMs) || !Number.isFinite(nowMs)) {
    return "just now";
  }
  const diffMs = Math.max(0, nowMs - timestampMs);
  if (diffMs < 60_000) return "just now";
  if (diffMs < 3_600_000) {
    return `${Math.floor(diffMs / 60_000)}m ago`;
  }
  if (diffMs < 86_400_000) {
    return `${Math.floor(diffMs / 3_600_000)}h ago`;
  }
  return `${Math.floor(diffMs / 86_400_000)}d ago`;
}

type VersionStatusTone = "muted" | "primary" | "ok" | "warn";

interface VersionPopoverCopy {
  statusText: string;
  statusTone: VersionStatusTone;
  subText: string;
}

function formatVersionPopoverCopy(
  effective: UpdateStatusSnapshot | null,
  platform: HostPlatform,
  convergedOnUnix: boolean,
  manualChecking: boolean,
  nowMs: number,
): VersionPopoverCopy {
  const isChecking = manualChecking || effective?.checking === true;
  const envDisabled =
    effective?.auto_check_disabled_by_env === true || effective?.state === "disabled";
  const autoOff = !envDisabled && effective?.auto_check_enabled === false;
  const checkedAge =
    effective?.checked_at_ms != null
      ? formatRelativeAge(effective.checked_at_ms, nowMs)
      : null;

  if (envDisabled) {
    return {
      statusText: "Disabled by env",
      statusTone: "muted",
      subText: "Disabled by AGY_COMPANION_NO_UPDATE_CHECK (or CI)",
    };
  }

  if (effective?.state === "upgrading") {
    const channelLbl = formatChannelLabel(effective.channel);
    return {
      statusText: "Upgrading\u2026",
      statusTone: "primary",
      subText: effective.latest_version
        ? `Installing v${effective.latest_version} via ${channelLbl}`
        : `Upgrading via ${channelLbl}`,
    };
  }

  if (isChecking) {
    const channelLbl = effective ? formatChannelLabel(effective.channel) : "release";
    return {
      statusText: "Checking for updates\u2026",
      statusTone: "primary",
      subText: checkedAge
        ? `Last checked ${checkedAge}`
        : `Contacting ${channelLbl} registry\u2026`,
    };
  }

  if (!effective) {
    return {
      statusText: "Not checked yet",
      statusTone: "muted",
      subText: "Checks hourly while running",
    };
  }

  if (effective.state === "failed") {
    return {
      statusText: "Upgrade failed",
      statusTone: "warn",
      subText: effective.error?.trim() || "Click Upgrade failed for details or retry.",
    };
  }

  if (effective.state === "upgraded" && !convergedOnUnix) {
    return {
      statusText: effective.latest_version
        ? `Updated to v${effective.latest_version}`
        : "Updated",
      statusTone: "ok",
      subText:
        platform === "windows"
          ? `${quitReopenCapitalized(platform)} to use the new version.`
          : "Reload panel to load the updated version.",
    };
  }

  const checkErr = effective.check_error?.trim() || "";
  if (checkErr.length > 0) {
    return {
      statusText: "Check failed",
      statusTone: "warn",
      subText: checkedAge ? `${checkErr} \u00b7 Last checked ${checkedAge}` : checkErr,
    };
  }

  if (effective.state === "available") {
    const freshness = checkedAge ? `Checked ${checkedAge}` : "New release ready to install";
    return {
      statusText: effective.latest_version
        ? `v${effective.latest_version} available`
        : "Update available",
      statusTone: "primary",
      subText: autoOff
        ? checkedAge
          ? `Auto-check off \u00b7 Checked ${checkedAge}`
          : "Auto-check off"
        : freshness,
    };
  }

  if (effective.checked_at_ms == null && !convergedOnUnix) {
    return {
      statusText: "Not checked yet",
      statusTone: "muted",
      subText: autoOff
        ? "Auto-check off \u00b7 Check manually anytime"
        : "Checks hourly while running",
    };
  }

  return {
    statusText: "Up to date",
    statusTone: "muted",
    subText: autoOff
      ? checkedAge
        ? `Auto-check off \u00b7 Checked ${checkedAge}`
        : "Auto-check off"
      : checkedAge
        ? `Checked ${checkedAge}`
        : "Checks hourly while running",
  };
}

function buildCopyCommandChip(
  command: string,
  onToast: (message: string) => void,
): HTMLElement {
  const chip = el("div", "cmd");
  const code = el("code", null, command);
  code.title = command;
  const copyBtn = el("button", "btn btn-sm", "Copy");
  copyBtn.type = "button";
  copyBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    void copyTextWithFallback(command).then((ok) => {
      if (ok) {
        copyBtn.textContent = "Copied";
        window.setTimeout(() => {
          copyBtn.textContent = "Copy";
        }, 1600);
      } else {
        onToast("Select and copy the upgrade command manually");
      }
    });
  });
  chip.append(code, copyBtn);
  return chip;
}

function buildWhatsNewGroups(
  highlights: ReadonlyArray<ResolvedWhatsNew["highlights"][number]>,
): HTMLElement {
  const groupsWrap = el("div", "whats-new-groups");
  for (const [kind, label] of [
    ["new", "New"],
    ["improved", "Improved"],
  ] as const) {
    const items = highlights.filter((h) => h.kind === kind);
    if (items.length === 0) continue;

    const tone = kind === "new" ? "is-new" : "is-improved";
    const group = el("div", "whats-new-group");
    const hdrRow = el("div", `whats-new-group-hdr ${tone}`);
    hdrRow.append(
      el("span", `whats-new-group-dot ${tone}`),
      el("span", null, label),
    );

    const ul = el("ul", `whats-new-group-list ${tone}`);
    for (const item of items) {
      const li = el("li", "whats-new-item");
      li.append(
        el("div", "whats-new-item-title", item.title),
        el("div", "whats-new-item-detail", item.detail),
      );
      ul.append(li);
    }
    group.append(hdrRow, ul);
    groupsWrap.append(group);
  }
  return groupsWrap;
}

interface AnchoredPopoverHandle {
  node: HTMLElement;
  open: () => void;
  close: () => void;
  toggle: () => void;
  isOpen: () => boolean;
  destroy: () => void;
}

function createAnchoredPopover(
  popoverEl: HTMLElement,
  triggerEl: HTMLButtonElement,
  shouldSyncAriaExpanded: () => boolean = () => true,
  onOpenChange?: (isOpen: boolean) => void,
): AnchoredPopoverHandle {
  const supportsPopover = supportsNativePopover(popoverEl);
  if (!supportsPopover) {
    popoverEl.hidden = true;
  }

  let openState = false;

  const isNativeOpen = (): boolean =>
    typeof popoverEl.matches === "function" ? popoverEl.matches(":popover-open") : openState;

  const isOpen = (): boolean => (supportsPopover ? isNativeOpen() : openState);

  const syncAriaExpanded = (nextOpen: boolean) => {
    if (shouldSyncAriaExpanded()) {
      triggerEl.setAttribute("aria-expanded", String(nextOpen));
    } else {
      triggerEl.removeAttribute("aria-expanded");
    }
  };

  const setOpen = (next: boolean) => {
    if (supportsPopover) {
      const currentlyOpen = isNativeOpen();
      if (next && !currentlyOpen) {
        try {
          popoverEl.showPopover({ source: triggerEl });
        } catch {
          // Ignore disconnected node or unsupported state
        }
      } else if (!next && currentlyOpen) {
        try {
          popoverEl.hidePopover();
        } catch {
          // Ignore disconnected node or unsupported state
        }
      }
      openState = next;
    } else {
      openState = next;
      popoverEl.hidden = !openState;
    }
    syncAriaExpanded(openState);
    onOpenChange?.(openState);
  };

  const onPopoverToggle = (e: Event) => {
    const toggleEvent = e as ToggleEvent;
    const nextOpen =
      typeof toggleEvent.newState === "string"
        ? toggleEvent.newState === "open"
        : isNativeOpen();
    openState = nextOpen;
    syncAriaExpanded(openState);
    onOpenChange?.(openState);
  };

  const onDocumentClick = (e: MouseEvent) => {
    if (!openState) return;
    const target = e.target;
    if (target instanceof Node && (triggerEl.contains(target) || popoverEl.contains(target))) {
      return;
    }
    setOpen(false);
  };

  if (supportsPopover) {
    popoverEl.addEventListener("toggle", onPopoverToggle);
  } else {
    document.addEventListener("click", onDocumentClick);
  }

  return {
    node: popoverEl,
    open: () => {
      if (!isOpen()) setOpen(true);
    },
    close: () => {
      if (isOpen()) setOpen(false);
    },
    toggle: () => {
      setOpen(!isOpen());
    },
    isOpen,
    destroy: () => {
      if (supportsPopover) {
        popoverEl.removeEventListener("toggle", onPopoverToggle);
        if (isNativeOpen()) {
          try {
            popoverEl.hidePopover();
          } catch {
            // Ignore detached node
          }
        }
      } else {
        document.removeEventListener("click", onDocumentClick);
      }
      popoverEl.remove();
    },
  };
}

export function createUpdateHeaderController(
  brandEl: HTMLElement,
  rootEl: HTMLElement,
  actions: UpdateHeaderActions,
  options?: UpdateHeaderOptions,
): UpdateHeaderController {
  // Clickable header version pill
  const versionBtn = el("button", "hdr-ver");
  versionBtn.type = "button";
  versionBtn.hidden = true;
  versionBtn.setAttribute("aria-expanded", "false");
  versionBtn.setAttribute("aria-controls", "version-popover");
  versionBtn.setAttribute("aria-label", "Version and update status");

  // Single morphing header action pill
  const upgradeBtn = el("button", "hdr-action-pill");
  upgradeBtn.type = "button";
  upgradeBtn.hidden = true;

  brandEl.append(versionBtn, upgradeBtn);

  // Visually-hidden live region for major update transitions
  const liveRegion = el("div", "visually-hidden sr-only");
  liveRegion.setAttribute("aria-live", "polite");
  liveRegion.setAttribute("aria-atomic", "true");

  // Version info + manual check popover
  const versionPopover = el("div", "hdr-popover hdr-ver-popover");
  versionPopover.id = "version-popover";
  versionPopover.setAttribute("popover", "auto");
  versionPopover.setAttribute("role", "region");
  versionPopover.setAttribute("aria-label", "Companion version");

  const verPopHead = el("div", "ver-pop-head");
  const verPopMeta = el("div", "hdr-pop-meta");
  const verPopTitle = el("span", "hdr-pop-title mono num", "");
  const verPopStatus = el("span", "hdr-pop-status", "Not checked yet");
  verPopMeta.append(verPopTitle, verPopStatus);

  const verPopSub = el("p", "hdr-pop-sub", "");

  const verPopActions = el("div", "ver-pop-actions");
  const checkBtn = el("button", "btn btn-sm hdr-pop-action", "Check for updates");
  checkBtn.type = "button";
  checkBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    actions.onCheckUpdate();
  });
  verPopActions.append(checkBtn);
  verPopHead.append(verPopMeta, verPopSub, verPopActions);

  const whatsNewBody = el("div", "whats-new-body");
  whatsNewBody.hidden = true;

  const whatsNewFoot = el("div", "whats-new-foot");
  whatsNewFoot.hidden = true;
  const changelogBtn = el("button", "lnk", "Full changelog \u2197");
  changelogBtn.type = "button";
  let currentResolvedWhatsNew: ResolvedWhatsNew | null = null;
  changelogBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    if (currentResolvedWhatsNew) {
      actions.onOpenExternalUrl?.(
        currentResolvedWhatsNew.compareUrl,
        currentResolvedWhatsNew.compareDisplayUrl,
      );
    }
  });
  whatsNewFoot.append(changelogBtn);

  versionPopover.append(verPopHead, whatsNewBody, whatsNewFoot);

  // Upgrade detail / manual command / failure / Windows restart popover
  const upgradePopover = el("div", "hdr-popover hdr-upgrade-popover");
  upgradePopover.id = "upgrade-popover";
  upgradePopover.setAttribute("popover", "auto");
  upgradePopover.setAttribute("role", "region");
  upgradePopover.setAttribute("aria-label", "Upgrade details");

  rootEl.append(versionPopover, upgradePopover, liveRegion);

  let upgradePillOpensPopover = false;
  const verPopHandle = createAnchoredPopover(versionPopover, versionBtn);
  const upgPopHandle = createAnchoredPopover(
    upgradePopover,
    upgradeBtn,
    () => upgradePillOpensPopover,
  );

  let latestRenderState: UpdateHeaderRenderState | null = null;
  let lastEffectiveState: string | null = null;
  let lastUpgradePopoverSig: string | null = null;
  let lastWhatsNewSig: string | null = null;
  let initialBinaryVersion: string | null = null;
  let reloadPillDismissed = false;
  let reloadTimerArmed = false;
  let freshConfirmActive = false;
  let destroyed = false;

  const nowMsFn = options?.nowMs ?? (() => Date.now());
  const reloadPillAutoDismissMs =
    options?.reloadPillAutoDismissMs ?? RELOAD_PILL_AUTO_DISMISS_MS;
  const freshConfirmAutoDismissMs =
    options?.freshConfirmAutoDismissMs ?? FRESH_CONFIRM_AUTO_DISMISS_MS;
  const reloadDismissTimer = createAutoDismissTimer(
    options?.scheduleFn,
    options?.clearFn,
  );
  const freshConfirmTimer = createAutoDismissTimer(
    options?.scheduleFn,
    options?.clearFn,
  );

  const resetReloadDismissState = () => {
    reloadDismissTimer.cancel();
    reloadTimerArmed = false;
    reloadPillDismissed = false;
  };

  const resetFreshConfirm = () => {
    freshConfirmTimer.cancel();
    freshConfirmActive = false;
  };

  const setUpgradePillPopoverAria = (opensPopover: boolean) => {
    upgradePillOpensPopover = opensPopover;
    if (opensPopover) {
      upgradeBtn.setAttribute("aria-controls", "upgrade-popover");
      upgradeBtn.setAttribute("aria-expanded", String(upgPopHandle.isOpen()));
    } else {
      upgradeBtn.removeAttribute("aria-controls");
      upgradeBtn.removeAttribute("aria-expanded");
    }
  };

  function resolveEffectiveUpdate(
    renderState: UpdateHeaderRenderState,
  ): UpdateStatusSnapshot | null {
    const base = renderState.optimisticUpdate ?? renderState.snapshot?.update ?? null;
    if (renderState.holdingUpgrading) {
      if (base) {
        return { ...base, state: "upgrading" };
      }
      return {
        state: "upgrading",
        channel: "npx",
        current_version: renderState.snapshot?.binary_version || "",
        latest_version: null,
        can_one_click_upgrade: true,
        fallback_command: "npx -y agy-companion@latest install",
        checked_at_ms: null,
        error: null,
        checking: false,
        check_error: null,
        last_attempt_at_ms: null,
        manual_cooldown_remaining_secs: null,
        auto_check_enabled: true,
        auto_check_disabled_by_env: false,
      };
    }
    return base;
  }

  versionBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    upgPopHandle.close();
    verPopHandle.toggle();
  });

  upgradeBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    if (!latestRenderState) return;
    const effective = resolveEffectiveUpdate(latestRenderState);
    if (!effective) return;
    if (
      effective.state === "disabled" ||
      effective.auto_check_disabled_by_env === true ||
      effective.state === "upgrading" ||
      latestRenderState.checkingUpdate
    ) {
      return;
    }

    const platform: HostPlatform = latestRenderState.snapshot?.platform ?? "macos";
    const verText =
      latestRenderState.snapshot?.binary_version || effective.current_version || "";
    const convergedOnUnix =
      platform !== "windows" &&
      effective.state === "upgraded" &&
      verText.length > 0 &&
      initialBinaryVersion === verText &&
      versionReachedOrExceeded(verText, effective.latest_version);

    if (effective.state === "available") {
      if (effective.can_one_click_upgrade) {
        verPopHandle.close();
        upgPopHandle.close();
        actions.onStartUpgrade();
      } else {
        verPopHandle.close();
        upgPopHandle.toggle();
      }
      return;
    }

    if (effective.state === "upgraded" && !convergedOnUnix && !reloadPillDismissed) {
      if (platform !== "windows") {
        verPopHandle.close();
        upgPopHandle.close();
        actions.onReloadPanel();
      } else {
        verPopHandle.close();
        upgPopHandle.toggle();
      }
      return;
    }

    if (effective.state === "failed") {
      verPopHandle.close();
      upgPopHandle.toggle();
      return;
    }

    // Idle "Check for updates" pill triggers a manual check directly
    if (!freshConfirmActive) {
      verPopHandle.close();
      upgPopHandle.close();
      actions.onCheckUpdate();
    }
  });

  function renderUpgradePopover(
    effective: UpdateStatusSnapshot | null,
    platform: HostPlatform,
    canInteract: boolean,
  ): void {
    if (!effective) {
      upgradePopover.replaceChildren();
      lastUpgradePopoverSig = null;
      return;
    }

    const sig = JSON.stringify([
      effective.state,
      effective.channel,
      effective.current_version,
      effective.latest_version,
      effective.can_one_click_upgrade,
      effective.fallback_command,
      effective.error,
      platform,
      canInteract,
    ]);
    if (sig === lastUpgradePopoverSig) return;
    lastUpgradePopoverSig = sig;

    if (effective.state === "available" && !effective.can_one_click_upgrade) {
      const nodes: HTMLElement[] = [];
      if (effective.current_version && effective.latest_version) {
        nodes.push(
          el(
            "div",
            "hdr-pop-title mono num",
            `v${effective.current_version} \u2192 v${effective.latest_version}`,
          ),
        );
      }
      const guide =
        effective.channel === "local"
          ? "Local dev build \u2014 update from your checkout:"
          : effective.channel === "direct"
            ? "Direct install \u2014 update manually:"
            : `${effective.channel} not found on PATH. Run manually:`;
      nodes.push(el("p", "hdr-pop-msg", guide));
      nodes.push(buildCopyCommandChip(effective.fallback_command, actions.onToast));
      upgradePopover.replaceChildren(...nodes);
      return;
    }

    if (effective.state === "upgraded" && platform === "windows") {
      const ver = effective.latest_version
        ? `v${effective.latest_version}`
        : "the latest version";
      const msg = el(
        "p",
        "hdr-pop-msg",
        `Proxy updated to ${ver}. ${quitReopenCapitalized(platform)} to use the new version.`,
      );
      upgradePopover.replaceChildren(msg);
      return;
    }

    if (effective.state === "failed") {
      const errMsg = el(
        "p",
        "hdr-pop-msg is-warn",
        effective.error?.trim() || "Upgrade failed.",
      );
      const chip = buildCopyCommandChip(effective.fallback_command, actions.onToast);
      const nodes: HTMLElement[] = [errMsg, chip];
      if (effective.can_one_click_upgrade) {
        const actRow = el("div", "hdr-pop-act-row");
        const retryBtn = el("button", "btn btn-primary btn-sm", "Retry");
        retryBtn.type = "button";
        retryBtn.disabled = !canInteract;
        retryBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          upgPopHandle.close();
          actions.onStartUpgrade();
        });
        actRow.append(retryBtn);
        nodes.push(actRow);
      }
      upgradePopover.replaceChildren(...nodes);
      return;
    }

    upgradePopover.replaceChildren();
  }

  function hideActionPill(platform: HostPlatform, canInteract: boolean): void {
    upgradeBtn.hidden = true;
    upgradeBtn.className = "hdr-action-pill";
    upgradeBtn.replaceChildren();
    upgradeBtn.title = "";
    setUpgradePillPopoverAria(false);
    upgPopHandle.close();
    renderUpgradePopover(null, platform, canInteract);
  }

  function renderIdleOrFreshPill(
    platform: HostPlatform,
    canInteract: boolean,
  ): void {
    setUpgradePillPopoverAria(false);
    upgPopHandle.close();
    renderUpgradePopover(null, platform, canInteract);

    upgradeBtn.hidden = false;
    if (freshConfirmActive) {
      upgradeBtn.className = "hdr-action-pill is-fresh";
      upgradeBtn.disabled = true;
      upgradeBtn.textContent = "\u2713 Up to date";
      upgradeBtn.title = "You are on the latest version";
    } else {
      upgradeBtn.className = "hdr-action-pill is-idle";
      upgradeBtn.disabled = !canInteract;
      upgradeBtn.textContent = "Check for updates";
      upgradeBtn.title = "Check for updates now";
    }
  }

  function announceTransition(
    prevState: string | null,
    nextState: string | null,
    effective: UpdateStatusSnapshot | null,
  ): void {
    if (nextState === prevState) return;
    if (nextState === "available") {
      liveRegion.textContent = effective?.latest_version
        ? `Update available: v${effective.latest_version}`
        : "Update available";
    } else if (nextState === "upgraded" && prevState === "upgrading") {
      liveRegion.textContent = "Upgrade complete";
    } else if (nextState === "failed" && prevState === "upgrading") {
      liveRegion.textContent = "Upgrade failed";
    }
  }

  function update(renderState: UpdateHeaderRenderState): void {
    latestRenderState = renderState;
    const snap = renderState.snapshot;
    const platform: HostPlatform = snap?.platform ?? "macos";
    const effective = resolveEffectiveUpdate(renderState);
    const canInteract = renderState.connected && !renderState.standalone;
    const now = nowMsFn();

    const rawBinVer = snap?.binary_version?.trim() || "";
    if (!initialBinaryVersion && rawBinVer) {
      initialBinaryVersion = rawBinVer;
    }

    // 1. Version pill
    const verText = snap?.binary_version || effective?.current_version || "";
    const resolvedWhatsNew = verText ? resolveWhatsNew(verText) : null;
    versionBtn.textContent = verText;
    versionBtn.hidden = !verText;
    versionBtn.title = verText
      ? resolvedWhatsNew
        ? `v${verText} \u00b7 What's new & updates`
        : `v${verText} \u00b7 Click for version & update details`
      : "";

    const convergedOnUnix =
      platform !== "windows" &&
      effective?.state === "upgraded" &&
      verText.length > 0 &&
      initialBinaryVersion === verText &&
      versionReachedOrExceeded(verText, effective.latest_version);

    const envDisabled =
      effective?.auto_check_disabled_by_env === true || effective?.state === "disabled";
    const isAnyChecking = renderState.checkingUpdate || effective?.checking === true;

    const channelLabel = effective ? formatChannelLabel(effective.channel) : null;
    verPopTitle.textContent = verText
      ? channelLabel
        ? `v${verText} \u00b7 ${channelLabel}`
        : `v${verText}`
      : "";

    const popCopy = formatVersionPopoverCopy(
      effective,
      platform,
      convergedOnUnix,
      renderState.checkingUpdate,
      now,
    );
    verPopStatus.textContent = popCopy.statusText;
    verPopStatus.className =
      popCopy.statusTone === "muted"
        ? "hdr-pop-status"
        : `hdr-pop-status is-${popCopy.statusTone}`;
    verPopSub.textContent = popCopy.subText;
    verPopSub.hidden = popCopy.subText.length === 0;

    checkBtn.textContent = isAnyChecking ? "Checking\u2026" : "Check for updates";
    checkBtn.disabled =
      !canInteract ||
      envDisabled ||
      isAnyChecking ||
      effective?.state === "upgrading";

    currentResolvedWhatsNew = resolvedWhatsNew;
    const whatsNewSig = resolvedWhatsNew
      ? JSON.stringify([
          resolvedWhatsNew.heading,
          resolvedWhatsNew.diffLabel,
          resolvedWhatsNew.emptyNote,
          resolvedWhatsNew.compareUrl,
          resolvedWhatsNew.highlights,
        ])
      : "none";
    if (whatsNewSig !== lastWhatsNewSig) {
      lastWhatsNewSig = whatsNewSig;
      if (!resolvedWhatsNew) {
        whatsNewBody.hidden = true;
        whatsNewBody.replaceChildren();
        whatsNewFoot.hidden = true;
        changelogBtn.title = "";
      } else {
        const wnHdr = el("div", "whats-new-hdr");
        wnHdr.append(
          el("span", "whats-new-title", resolvedWhatsNew.heading),
          el("span", "whats-new-diff-pill", resolvedWhatsNew.diffLabel),
        );
        const bodyChildren: HTMLElement[] = [wnHdr];
        if (resolvedWhatsNew.emptyNote) {
          bodyChildren.push(el("div", "whats-new-note", resolvedWhatsNew.emptyNote));
        }
        if (resolvedWhatsNew.highlights.length > 0) {
          bodyChildren.push(buildWhatsNewGroups(resolvedWhatsNew.highlights));
        }
        whatsNewBody.replaceChildren(...bodyChildren);
        whatsNewBody.hidden = false;
        changelogBtn.title = resolvedWhatsNew.compareUrl;
        whatsNewFoot.hidden = false;
      }
    }

    // 2. Single Morphing Header Action Pill
    const prevEffectiveState = lastEffectiveState;
    const nextEffectiveState = convergedOnUnix
      ? "up_to_date"
      : (effective?.state ?? null);
    lastEffectiveState = nextEffectiveState;

    announceTransition(prevEffectiveState, nextEffectiveState, effective);

    if (
      !effective ||
      effective.state !== "upgraded" ||
      platform === "windows" ||
      convergedOnUnix
    ) {
      resetReloadDismissState();
    }

    if (
      renderState.checkingUpdate ||
      (nextEffectiveState !== "up_to_date" && nextEffectiveState !== null)
    ) {
      resetFreshConfirm();
    }

    if (!effective || !verText || envDisabled) {
      hideActionPill(platform, canInteract);
      return;
    }

    // Active upgrading takes priority over checking
    if (effective.state === "upgrading") {
      setUpgradePillPopoverAria(false);
      upgPopHandle.close();
      renderUpgradePopover(null, platform, canInteract);

      upgradeBtn.hidden = false;
      upgradeBtn.className = "hdr-action-pill is-upgrading is-active";
      upgradeBtn.disabled = true;
      const spinner = el("span", "hdr-spinner");
      spinner.setAttribute("aria-hidden", "true");
      upgradeBtn.replaceChildren(spinner, el("span", null, "Upgrading\u2026"));
      upgradeBtn.title = `Upgrading via ${formatChannelLabel(effective.channel)}\u2026`;
      return;
    }

    // Manual check in-flight (silent hourly checks do NOT flash header spinner)
    if (renderState.checkingUpdate) {
      setUpgradePillPopoverAria(false);
      upgPopHandle.close();
      renderUpgradePopover(null, platform, canInteract);

      upgradeBtn.hidden = false;
      upgradeBtn.className = "hdr-action-pill is-checking is-active";
      upgradeBtn.disabled = true;
      const spinner = el("span", "hdr-spinner");
      spinner.setAttribute("aria-hidden", "true");
      upgradeBtn.replaceChildren(spinner, el("span", null, "Checking\u2026"));
      upgradeBtn.title = "Checking for updates\u2026";
      return;
    }

    if (effective.state === "available") {
      upgradeBtn.hidden = false;
      upgradeBtn.className = "hdr-action-pill is-available is-active";
      upgradeBtn.disabled = !canInteract;
      const compactLbl = el("span", "lbl-compact", "Update");
      compactLbl.setAttribute("aria-hidden", "true");
      upgradeBtn.replaceChildren(el("span", "lbl-full", "Update Available"), compactLbl);
      if (effective.can_one_click_upgrade) {
        setUpgradePillPopoverAria(false);
        upgPopHandle.close();
        renderUpgradePopover(null, platform, canInteract);
        upgradeBtn.title = effective.latest_version
          ? `Click to upgrade to v${effective.latest_version} via ${formatChannelLabel(effective.channel)}`
          : `Click to upgrade via ${formatChannelLabel(effective.channel)}`;
      } else {
        setUpgradePillPopoverAria(true);
        upgradeBtn.title = effective.latest_version
          ? `v${effective.latest_version} available \u2014 click for update command`
          : "Update available \u2014 click for update command";
        renderUpgradePopover(effective, platform, canInteract);
      }
      return;
    }

    if (effective.state === "upgraded" && !convergedOnUnix) {
      if (platform === "windows") {
        upgradeBtn.hidden = false;
        upgradeBtn.className = "hdr-action-pill is-upgraded is-active";
        upgradeBtn.disabled = !canInteract;
        upgradeBtn.textContent = "\u2713 Updated";
        upgradeBtn.title = effective.latest_version
          ? `Proxy updated to v${effective.latest_version}`
          : "Proxy updated";
        setUpgradePillPopoverAria(true);
        renderUpgradePopover(effective, platform, canInteract);
        return;
      }

      if (reloadPillDismissed) {
        renderIdleOrFreshPill(platform, canInteract);
        return;
      }

      setUpgradePillPopoverAria(false);
      upgPopHandle.close();
      renderUpgradePopover(null, platform, canInteract);

      upgradeBtn.hidden = false;
      upgradeBtn.className = "hdr-action-pill is-upgraded is-active";
      upgradeBtn.disabled = !canInteract;
      const compactReload = el("span", "lbl-compact", "\u2713 Reload");
      compactReload.setAttribute("aria-hidden", "true");
      upgradeBtn.replaceChildren(
        el("span", "lbl-full", "\u2713 Reload panel"),
        compactReload,
      );
      upgradeBtn.title = "Reload panel to load the updated version";
      if (!reloadTimerArmed) {
        reloadTimerArmed = true;
        reloadDismissTimer.schedule(reloadPillAutoDismissMs, () => {
          reloadTimerArmed = false;
          if (destroyed) return;
          reloadPillDismissed = true;
          if (latestRenderState) {
            update(latestRenderState);
          }
        });
      }
      return;
    }

    if (effective.state === "failed") {
      upgradeBtn.hidden = false;
      upgradeBtn.className = "hdr-action-pill is-failed is-active";
      upgradeBtn.disabled = false;
      const compactFailed = el("span", "lbl-compact", "Failed");
      compactFailed.setAttribute("aria-hidden", "true");
      upgradeBtn.replaceChildren(
        el("span", "lbl-full", "Upgrade failed"),
        compactFailed,
      );
      upgradeBtn.title = effective.error?.trim() || "Upgrade failed";
      setUpgradePillPopoverAria(true);
      renderUpgradePopover(effective, platform, canInteract);
      // Auto-open ONLY on live transition upgrading -> failed, never on panel mount/reopen
      if (prevEffectiveState === "upgrading") {
        verPopHandle.close();
        upgPopHandle.open();
      }
      return;
    }

    // Idle / up_to_date / convergedOnUnix
    renderIdleOrFreshPill(platform, canInteract);
  }

  const notifyManualCheckUpToDate = () => {
    if (destroyed) return;
    freshConfirmActive = true;
    freshConfirmTimer.schedule(freshConfirmAutoDismissMs, () => {
      if (destroyed) return;
      freshConfirmActive = false;
      if (latestRenderState) {
        update(latestRenderState);
      }
    });
    if (latestRenderState) {
      update(latestRenderState);
    }
  };

  const closePopovers = () => {
    verPopHandle.close();
    upgPopHandle.close();
  };

  const destroy = () => {
    destroyed = true;
    resetReloadDismissState();
    resetFreshConfirm();
    verPopHandle.destroy();
    upgPopHandle.destroy();
    versionBtn.remove();
    upgradeBtn.remove();
    liveRegion.remove();
  };

  return {
    versionBtn,
    upgradeBtn,
    versionPopover,
    upgradePopover,
    liveRegion,
    update,
    notifyManualCheckUpToDate,
    closePopovers,
    isAnyPopoverOpen: () => verPopHandle.isOpen() || upgPopHandle.isOpen(),
    isVersionPopoverOpen: () => verPopHandle.isOpen(),
    isUpgradePopoverOpen: () => upgPopHandle.isOpen(),
    destroy,
  };
}

export interface UpgradePollerDeps {
  pollUpdateStatus: () => Promise<
    { ok: true; data: UpdateStatusSnapshot } | { ok: false; error: string }
  >;
  getPlatform: () => HostPlatform;
  onUpdateStatus: (status: UpdateStatusSnapshot) => void;
  onHoldingChange: (holding: boolean) => void;
  onDisconnectTimeout: () => void;
  reloadPage: () => void;
  nowMs?: () => number;
  scheduleFn?: (cb: () => void, ms: number) => number;
  clearFn?: (id: number) => void;
  pollIntervalMs?: number;
  disconnectGraceMs?: number;
  minDisconnectPolls?: number;
}

export interface UpgradePoller {
  notifyUpgradeStarted: (status: UpdateStatusSnapshot) => void;
  syncSettingsSnapshot: (snap: SettingsSnapshot) => void;
  onWake: () => void;
  isPolling: () => boolean;
  isHoldingUpgrading: () => boolean;
  didAutoReload: () => boolean;
  destroy: () => void;
}

function versionReachedOrExceeded(current: string, target: string | null): boolean {
  if (!target) return false;
  const cmp = compareSemVer(current, target);
  if (cmp !== null) return cmp >= 0;
  return current.trim() === target.trim();
}

export function createUpgradePoller(deps: UpgradePollerDeps): UpgradePoller {
  const nowMs = deps.nowMs ?? (() => Date.now());
  const scheduleFn = deps.scheduleFn ?? ((cb, ms) => window.setTimeout(cb, ms));
  const clearFn = deps.clearFn ?? ((id) => window.clearTimeout(id));
  const pollIntervalMs = deps.pollIntervalMs ?? UPGRADE_POLL_INTERVAL_MS;
  const disconnectGraceMs = deps.disconnectGraceMs ?? UPGRADE_DISCONNECT_GRACE_MS;
  const minDisconnectPolls = deps.minDisconnectPolls ?? UPGRADE_MIN_DISCONNECT_POLLS;

  let timerId: number | null = null;
  let inFlight = false;
  let destroyed = false;
  let initiatedFromThisTab = false;
  let targetVersion: string | null = null;
  let reloadedOnce = false;
  let firstDisconnectAtMs: number | null = null;
  let consecutiveDisconnects = 0;
  let holdingUpgrading = false;

  const setHolding = (next: boolean) => {
    if (holdingUpgrading !== next) {
      holdingUpgrading = next;
      deps.onHoldingChange(next);
    }
  };

  const stopTimer = () => {
    if (timerId !== null) {
      clearFn(timerId);
      timerId = null;
    }
  };

  const resetDisconnectCounters = () => {
    firstDisconnectAtMs = null;
    consecutiveDisconnects = 0;
  };

  const triggerAutoReloadOnce = (): boolean => {
    if (reloadedOnce || deps.getPlatform() === "windows") return false;
    reloadedOnce = true;
    stopTimer();
    resetDisconnectCounters();
    setHolding(false);
    deps.reloadPage();
    return true;
  };

  const shouldAutoReloadOnUnix = (
    currentVersion: string,
    updateState: UpdateStatusSnapshot["state"] | null,
  ): boolean => {
    if (!initiatedFromThisTab || reloadedOnce || deps.getPlatform() === "windows") {
      return false;
    }
    if (updateState === "upgraded") {
      return true;
    }
    return versionReachedOrExceeded(currentVersion, targetVersion);
  };

  const scheduleNext = () => {
    if (destroyed || timerId !== null) return;
    timerId = scheduleFn(() => {
      timerId = null;
      void runPoll();
    }, pollIntervalMs);
  };

  const runPoll = async (): Promise<void> => {
    if (destroyed || inFlight) return;
    inFlight = true;
    const outcome = await deps.pollUpdateStatus();
    inFlight = false;
    if (destroyed) return;

    if (!outcome.ok) {
      const now = nowMs();
      consecutiveDisconnects += 1;
      if (firstDisconnectAtMs === null) {
        firstDisconnectAtMs = now;
      }
      const graceElapsed = now - firstDisconnectAtMs >= disconnectGraceMs;
      const pollsElapsed = consecutiveDisconnects >= minDisconnectPolls;
      if (!(graceElapsed && pollsElapsed)) {
        setHolding(true);
        scheduleNext();
      } else {
        resetDisconnectCounters();
        setHolding(false);
        stopTimer();
        deps.onDisconnectTimeout();
      }
      return;
    }

    resetDisconnectCounters();
    const status = outcome.data;
    if (status.latest_version && !targetVersion) {
      targetVersion = status.latest_version;
    }

    if (shouldAutoReloadOnUnix(status.current_version, status.state)) {
      triggerAutoReloadOnce();
      return;
    }

    if (status.state === "upgrading") {
      setHolding(true);
      deps.onUpdateStatus(status);
      scheduleNext();
      return;
    }

    setHolding(false);
    stopTimer();
    deps.onUpdateStatus(status);
  };

  const notifyUpgradeStarted = (status: UpdateStatusSnapshot) => {
    if (destroyed) return;
    if (status.latest_version) {
      targetVersion = status.latest_version;
    }
    if (status.state === "upgrading") {
      initiatedFromThisTab = true;
      resetDisconnectCounters();
      setHolding(true);
      scheduleNext();
    } else if (shouldAutoReloadOnUnix(status.current_version, status.state)) {
      triggerAutoReloadOnce();
    }
  };

  const syncSettingsSnapshot = (snap: SettingsSnapshot) => {
    if (destroyed) return;
    const upd = snap.update ?? null;
    if (upd?.state === "upgrading") {
      initiatedFromThisTab = true;
      if (upd.latest_version) {
        targetVersion = upd.latest_version;
      }
      resetDisconnectCounters();
      setHolding(true);
      scheduleNext();
      return;
    }

    const effectiveVersion = upd?.current_version || snap.binary_version;
    if (shouldAutoReloadOnUnix(effectiveVersion, upd?.state ?? null)) {
      triggerAutoReloadOnce();
    }
  };

  const onWake = () => {
    if (destroyed) return;
    if (!holdingUpgrading && timerId === null && !inFlight) return;
    resetDisconnectCounters();
    stopTimer();
    if (!inFlight) {
      void runPoll();
    }
  };

  return {
    notifyUpgradeStarted,
    syncSettingsSnapshot,
    onWake,
    isPolling: () => timerId !== null || inFlight,
    isHoldingUpgrading: () => holdingUpgrading,
    didAutoReload: () => reloadedOnce,
    destroy: () => {
      destroyed = true;
      stopTimer();
      resetDisconnectCounters();
      setHolding(false);
    },
  };
}

export function buildUpdateHeaderRenderState(
  state: AppState,
  checkingUpdate: boolean,
  holdingUpgrading: boolean,
  optimisticUpdate: UpdateStatusSnapshot | null,
): UpdateHeaderRenderState {
  return {
    connected: state.connected && state.sidecarStatus !== "session_expired",
    standalone: state.standalone,
    snapshot: state.snapshot,
    checkingUpdate,
    holdingUpgrading,
    optimisticUpdate,
  };
}
