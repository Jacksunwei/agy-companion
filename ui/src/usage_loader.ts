import {
  USAGE_REFRESH_DIM_DELAY_MS,
  createAutoDismissTimer,
  getValidCachedUsage,
  invalidateUsageCacheEntries,
  markUsageCacheStale,
  usageTotalsEqual,
  localDateKey,
} from "./state.ts";
import type { SidecarApiOutcome } from "./transport.ts";
import type {
  AppState,
  UsageCache,
  UsageGroup,
  UsageRange,
  UsageSummary,
  UsageUnit,
} from "./types.ts";
import type { UsageViewActions } from "./usage.ts";

export interface UsageLoaderDeps {
  state: AppState;
  usagePanel: HTMLElement;
  isDestroyed: () => boolean;
  callGetUsage: (range: UsageRange) => Promise<SidecarApiOutcome<UsageSummary>>;
  renderActiveTab: (immediate?: boolean) => void;
  nowMs?: () => number;
}

export interface UsageLoader {
  actions: UsageViewActions;
  clearRefreshDim: () => void;
  invalidateCache: (keepRange?: UsageRange, maxBlockedEpoch?: number) => void;
  markCacheStale: (keepRange?: UsageRange, maxBlockedEpoch?: number) => void;
  applyCachedIfValid: () => void;
  load: (range: UsageRange, silent: boolean) => Promise<void>;
  destroy: () => void;
}

export function createUsageLoader(deps: UsageLoaderDeps): UsageLoader {
  const { state, usagePanel } = deps;
  const nowMs = deps.nowMs ?? (() => Date.now());
  const usageCache: UsageCache = {};
  let usageInvalidatedBeforeEpoch = 0;
  const usageRangeEpochs: Record<UsageRange, number> = { "1d": 0, "7d": 0, "30d": 0 };
  const usageRefreshDimTimer = createAutoDismissTimer();
  let destroyed = false;

  function isGone(): boolean {
    return destroyed || deps.isDestroyed();
  }

  function isSessionExpired(): boolean {
    return state.sidecarStatus === "session_expired";
  }

  function clearRefreshDim(): void {
    usageRefreshDimTimer.cancel();
    usagePanel.classList.remove("is-refreshing");
    usagePanel.removeAttribute("aria-busy");
  }

  function invalidateCache(keepRange?: UsageRange, maxBlockedEpoch?: number): void {
    const threshold = maxBlockedEpoch ?? state.usageEpoch;
    usageInvalidatedBeforeEpoch = Math.max(usageInvalidatedBeforeEpoch, threshold);
    const siblingBeforeEpoch =
      keepRange !== undefined && maxBlockedEpoch !== undefined
        ? maxBlockedEpoch + 1
        : undefined;
    invalidateUsageCacheEntries(usageCache, keepRange, siblingBeforeEpoch);
  }

  function markCacheStale(keepRange?: UsageRange, maxBlockedEpoch?: number): void {
    const threshold = maxBlockedEpoch ?? state.usageEpoch;
    usageInvalidatedBeforeEpoch = Math.max(usageInvalidatedBeforeEpoch, threshold);
    const siblingBeforeEpoch =
      keepRange !== undefined && maxBlockedEpoch !== undefined
        ? maxBlockedEpoch + 1
        : undefined;
    markUsageCacheStale(usageCache, keepRange, siblingBeforeEpoch);
  }

  function applyCachedIfValid(): void {
    if (isGone() || isSessionExpired()) return;
    const cached = getValidCachedUsage(usageCache, state.usageRange, nowMs());
    if (cached) {
      clearRefreshDim();
      state.usageSummary = cached.summary;
      state.usageLoading = false;
      state.usageError = null;
    }
  }

  async function load(range: UsageRange, silent: boolean): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      isSessionExpired() ||
      isGone()
    ) {
      return;
    }
    state.usageEpoch += 1;
    const epoch = state.usageEpoch;
    usageRangeEpochs[range] += 1;
    const rangeEpoch = usageRangeEpochs[range];
    const startedAtMs = nowMs();

    if (!silent) {
      clearRefreshDim();
      state.usageLoading = true;
      state.usageError = null;
      if (state.activeTab === "usage") {
        deps.renderActiveTab(true);
      }
      if (state.usageSummary !== null && state.activeTab === "usage") {
        usageRefreshDimTimer.schedule(USAGE_REFRESH_DIM_DELAY_MS, () => {
          if (
            !isGone() &&
            !isSessionExpired() &&
            state.usageEpoch === epoch &&
            state.usageLoading &&
            state.activeTab === "usage"
          ) {
            usagePanel.classList.add("is-refreshing");
            usagePanel.setAttribute("aria-busy", "true");
          }
        });
      }
    }

    let outcome: SidecarApiOutcome<UsageSummary>;
    try {
      outcome = await deps.callGetUsage(range);
    } catch (err) {
      if (isGone()) return;
      outcome = {
        ok: false,
        error: err instanceof Error ? err.message : String(err),
        networkError: true,
      };
    }
    if (isGone()) return;

    if (
      outcome.ok &&
      !isSessionExpired() &&
      epoch > usageInvalidatedBeforeEpoch &&
      rangeEpoch === usageRangeEpochs[range]
    ) {
      const prevCached = usageCache[range];
      if (prevCached && !usageTotalsEqual(prevCached.summary.totals, outcome.data.totals)) {
        markCacheStale(range, epoch - 1);
      }
      usageCache[range] = {
        summary: outcome.data,
        fetchedAtMs: startedAtMs,
        localDate: localDateKey(startedAtMs),
        epoch,
      };
    }

    if (state.usageEpoch !== epoch) {
      return;
    }

    clearRefreshDim();
    state.usageLoading = false;
    if (outcome.ok) {
      state.usageSummary = outcome.data;
      state.usageError = null;
    } else if (state.usageSummary !== null && state.usageSummary.range !== range) {
      state.usageSummary = null;
      state.usageError = outcome.error;
    } else if (!silent || !state.usageSummary) {
      state.usageError = outcome.error;
    }

    if (state.activeTab === "usage") {
      deps.renderActiveTab(!silent);
    }
  }

  const actions: UsageViewActions = {
    onSelectRange: (range: UsageRange) => {
      if (isGone() || isSessionExpired()) return;
      const retryActiveError =
        state.usageRange === range && state.usageError !== null && !state.usageLoading;
      if (state.usageRange === range && !retryActiveError) {
        return;
      }
      const cached = retryActiveError
        ? null
        : getValidCachedUsage(usageCache, range, nowMs());
      if (cached) {
        clearRefreshDim();
        state.usageRange = range;
        state.usageSummary = cached.summary;
        state.usageLoading = false;
        state.usageError = null;
        deps.renderActiveTab(true);
        void load(range, true);
        return;
      }
      state.usageRange = range;
      void load(range, false);
    },
    onSelectUnit: (unit: UsageUnit) => {
      if (isGone()) return;
      state.usageUnit = unit;
      deps.renderActiveTab(true);
    },
    onSelectGroup: (group: UsageGroup) => {
      if (isGone()) return;
      state.usageGroup = group;
      deps.renderActiveTab(true);
    },
  };

  return {
    actions,
    clearRefreshDim,
    invalidateCache,
    markCacheStale,
    applyCachedIfValid,
    load,
    destroy: () => {
      destroyed = true;
      clearRefreshDim();
    },
  };
}
