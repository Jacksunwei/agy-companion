import type {
  HostPlatform,
  HostSurface,
  SettingsSnapshot,
  UpdateStatusSnapshot,
} from "./types.ts";
import { versionReachedOrExceeded } from "./whats_new.ts";

export const UPGRADE_POLL_INTERVAL_MS = 2_000;
export const UPGRADE_DISCONNECT_GRACE_MS = 10_000;
export const UPGRADE_MIN_DISCONNECT_POLLS = 5;

export interface UpgradePollerDeps {
  pollUpdateStatus: () => Promise<
    { ok: true; data: UpdateStatusSnapshot } | { ok: false; error: string }
  >;
  getPlatform: () => HostPlatform;
  getHostSurface?: () => HostSurface;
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

  const isNonAutoReloadSurface = (): boolean =>
    deps.getPlatform() === "windows" || deps.getHostSurface?.() === "standalone_browser";

  const triggerAutoReloadOnce = (): boolean => {
    if (reloadedOnce || isNonAutoReloadSurface()) return false;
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
    if (!initiatedFromThisTab || reloadedOnce || isNonAutoReloadSurface()) {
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
