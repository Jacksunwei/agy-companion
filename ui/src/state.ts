import { CURATED_MODEL_CATALOG } from "./catalogs.ts";
import type {
  ActiveTab,
  AppState,
  CachedUsageEntry,
  CatalogRefreshReminder,
  CuratedModelInfo,
  HostPlatform,
  HostSurface,
  SettingsSnapshot,
  SidecarConnectionStatus,
  UsageBucket,
  UsageCache,
  UsageRange,
} from "./types.ts";

export const HEALTHY_POLL_MS = 10_000;
export const ANTIGRAVITY_LOADING_POLL_MS = 1_000;
export const CODEX_PENDING_POLL_MS = 2_000;
export const UNHEALTHY_BACKOFF_MS: ReadonlyArray<number> = [3_000, 5_000, 10_000];
export const CATALOG_POLL_INTERVAL_MS = 300_000;
export const FEEDBACK_AUTO_DISMISS_MS = 4_000;
export const TIMER_DRIFT_WAKE_THRESHOLD_MS = 30_000;
export const SIDECAR_DISCONNECT_THRESHOLD = 3;
export const USAGE_REFRESH_DIM_DELAY_MS = 150;
export const USAGE_CACHE_TTL_MS = HEALTHY_POLL_MS * 6;
const CATALOG_OVERDUE_GRACE_MS = 60_000;
const USAGE_RANGE_ORDER: ReadonlyArray<UsageRange> = ["1d", "7d", "30d"];
const USAGE_RANGE_RANK: Record<UsageRange, number> = {
  "1d": 0,
  "7d": 1,
  "30d": 2,
};

export function detectTimerDriftWake(
  scheduledAtMs: number,
  expectedDelayMs: number,
  firedAtMs: number,
  thresholdMs = TIMER_DRIFT_WAKE_THRESHOLD_MS,
): boolean {
  if (
    !Number.isFinite(scheduledAtMs) ||
    !Number.isFinite(expectedDelayMs) ||
    !Number.isFinite(firedAtMs) ||
    !Number.isFinite(thresholdMs)
  ) {
    return false;
  }
  return firedAtMs - scheduledAtMs > expectedDelayMs + thresholdMs;
}

export interface SidecarFailureInput {
  status?: number;
  networkError?: boolean;
}

export function nextSidecarFailureState(
  currentStatus: SidecarConnectionStatus,
  currentFailStreak: number,
  failure: SidecarFailureInput,
  holdingUpgrading: boolean,
  threshold = SIDECAR_DISCONNECT_THRESHOLD,
): { status: SidecarConnectionStatus; failStreak: number } {
  if (failure.status === 401) {
    return { status: "session_expired", failStreak: currentFailStreak + 1 };
  }
  if (currentStatus === "session_expired") {
    return { status: "session_expired", failStreak: currentFailStreak };
  }
  const isTransportOrServerErr =
    failure.networkError === true ||
    (failure.status !== undefined && failure.status >= 500);
  if (!isTransportOrServerErr || holdingUpgrading) {
    return { status: currentStatus, failStreak: currentFailStreak };
  }
  const nextStreak = currentFailStreak + 1;
  return {
    status: nextStreak >= threshold ? "disconnected" : currentStatus,
    failStreak: nextStreak,
  };
}

export interface AutoDismissTimer {
  schedule: (delayMs: number, onDismiss: () => void) => void;
  cancel: () => void;
}

export function createAutoDismissTimer(
  scheduleFn: (cb: () => void, ms: number) => number = (cb, ms) => window.setTimeout(cb, ms),
  clearFn: (id: number) => void = (id) => window.clearTimeout(id),
): AutoDismissTimer {
  let timerId: number | null = null;
  let epoch = 0;

  const cancel = () => {
    epoch += 1;
    if (timerId !== null) {
      clearFn(timerId);
      timerId = null;
    }
  };

  const schedule = (delayMs: number, onDismiss: () => void) => {
    cancel();
    if (!Number.isFinite(delayMs) || delayMs <= 0) return;
    const myEpoch = epoch;
    timerId = scheduleFn(() => {
      if (epoch !== myEpoch) return;
      timerId = null;
      onDismiss();
    }, delayMs);
  };

  return { schedule, cancel };
}

export function hasConfiguredByomProvider(
  snapshot: SettingsSnapshot,
  openCodeGoConfigured = false,
): boolean {
  return (
    openCodeGoConfigured ||
    snapshot.config.providers.gemini.api_key_configured ||
    snapshot.config.providers.codex.authenticated ||
    snapshot.config.providers.ollama.api_key_configured ||
    snapshot.config.providers.ollama_local?.enabled === true ||
    snapshot.config.providers.openrouter.api_key_configured ||
    (snapshot.config.providers.custom_endpoints?.some((e) => e.enabled) ?? false)
  );
}

export function chooseInitialTab(
  snapshot: SettingsSnapshot,
  openCodeGoConfigured = false,
): ActiveTab {
  if (snapshot.host_surface === "standalone_browser") {
    return "settings";
  }
  const lsTelemetryActive = snapshot.ls_telemetry_active === true;
  const hybridActive = snapshot.launcher_integration?.hybrid_active === true;
  const byomConfigured = hasConfiguredByomProvider(snapshot, openCodeGoConfigured);
  return lsTelemetryActive || hybridActive || byomConfigured ? "monitor" : "settings";
}

export function nextTabForKey(
  tabIds: ReadonlyArray<ActiveTab>,
  current: ActiveTab,
  key: string,
): ActiveTab | null {
  if (tabIds.length === 0) return null;
  const idx = Math.max(0, tabIds.indexOf(current));
  if (key === "ArrowRight") {
    return tabIds[(idx + 1) % tabIds.length];
  }
  if (key === "ArrowLeft") {
    return tabIds[(idx - 1 + tabIds.length) % tabIds.length];
  }
  if (key === "Home") {
    return tabIds[0];
  }
  if (key === "End") {
    return tabIds[tabIds.length - 1];
  }
  return null;
}

export function shouldApplyRefresh(
  startedEpoch: number,
  currentEpoch: number,
  writeInFlight: boolean,
): boolean {
  return startedEpoch === currentEpoch && !writeInFlight;
}

export function isWriteInFlight(state: AppState, excludeOpenCodeGo = false): boolean {
  return (
    state.saving ||
    state.clearing ||
    state.updatingIntegration ||
    state.reopenBusy ||
    state.codexBusy ||
    state.ollamaSaving ||
    state.ollamaClearing ||
    state.ollamaLocalBusy === true ||
    state.openrouterSaving === true ||
    state.openrouterClearing === true ||
    state.openrouterZdrSaving === true ||
    state.customEndpointBusy === true ||
    (!excludeOpenCodeGo && state.opencodeGoBusy === true)
  );
}

export function nextPollDelayMs(
  reachable: boolean,
  unhealthyStreak: number,
  codexLoginPending = false,
  antigravityLoading = false,
): number {
  if (codexLoginPending) {
    return CODEX_PENDING_POLL_MS;
  }
  if (reachable && unhealthyStreak === 0) {
    return antigravityLoading ? ANTIGRAVITY_LOADING_POLL_MS : HEALTHY_POLL_MS;
  }
  const idx = Math.min(
    Math.max(0, unhealthyStreak - 1),
    UNHEALTHY_BACKOFF_MS.length - 1,
  );
  return UNHEALTHY_BACKOFF_MS[idx];
}

export function toggleEnabledModel(
  current: ReadonlyArray<string>,
  modelId: string,
  catalog: ReadonlyArray<Pick<CuratedModelInfo, "id">> = CURATED_MODEL_CATALOG,
): string[] {
  const nextSet = new Set(current);
  if (nextSet.has(modelId)) {
    nextSet.delete(modelId);
  } else {
    nextSet.add(modelId);
  }
  const ordered: string[] = [];
  for (const m of catalog) {
    if (nextSet.has(m.id)) {
      ordered.push(m.id);
      nextSet.delete(m.id);
    }
  }
  for (const extra of nextSet) {
    ordered.push(extra);
  }
  return ordered;
}

export function needsSettingsAttention(
  snapshot: SettingsSnapshot | null,
  openCodeGoConfigured = false,
): boolean {
  if (snapshot === null) return false;
  const li = snapshot.launcher_integration;
  const byomConfigured = hasConfiguredByomProvider(snapshot, openCodeGoConfigured);
  if (snapshot.ls_telemetry_active && !byomConfigured) {
    return li?.state === "manual_required";
  }
  const unixDisabled =
    snapshot.platform !== "windows" &&
    li !== null &&
    !li.enabled &&
    li.state !== "unsupported";
  if (
    snapshot.host_surface === "standalone_browser" &&
    byomConfigured &&
    li?.enabled === true &&
    li.state !== "manual_required"
  ) {
    return false;
  }
  return (
    !byomConfigured ||
    unixDisabled ||
    li?.state === "manual_required" ||
    li?.hybrid_active !== true
  );
}

export function supportsLsFastReload(
  platform: HostPlatform,
  hostSurface: HostSurface = "desktop_sidecar",
): boolean {
  return platform === "macos" || platform === "linux" || hostSurface === "hub_sidecar";
}

export function createCatalogRefreshReminder(
  prevSnap: SettingsSnapshot | null,
  nextSnap: SettingsSnapshot,
  nowMs: number,
): CatalogRefreshReminder | null {
  if (!nextSnap.proxy.reachable || nextSnap.launcher_integration?.hybrid_active !== true) {
    return null;
  }
  const baselineCatalogRefreshAtMs =
    nextSnap.last_catalog_refresh_at_ms ?? prevSnap?.last_catalog_refresh_at_ms ?? null;
  const lsCacheWarmed =
    supportsLsFastReload(nextSnap.platform, nextSnap.host_surface) &&
    nextSnap.ls_catalog_refreshed === true;
  return {
    baselineCatalogRefreshAtMs,
    changedAtMs: nowMs,
    lsCacheWarmed,
  };
}

export function reconcileCatalogRefreshReminder(
  reminder: CatalogRefreshReminder | null,
  snap: SettingsSnapshot,
): CatalogRefreshReminder | null {
  if (reminder === null) return null;
  if (!snap.proxy.reachable || snap.launcher_integration?.hybrid_active !== true) {
    return null;
  }
  if (reminder.lsCacheWarmed) {
    return reminder;
  }
  const current = snap.last_catalog_refresh_at_ms;
  if (reminder.baselineCatalogRefreshAtMs !== null) {
    if (current !== null && current > reminder.baselineCatalogRefreshAtMs) {
      return null;
    }
  } else if (current !== null) {
    return null;
  }
  return reminder;
}

export function formatCatalogRefreshWaitHint(
  lastRefreshAtMs: number | null,
  nowMs: number,
): string {
  if (
    lastRefreshAtMs === null ||
    !Number.isFinite(lastRefreshAtMs) ||
    lastRefreshAtMs <= 0 ||
    !Number.isFinite(nowMs)
  ) {
    return "up to ~5m";
  }
  const elapsed = nowMs - lastRefreshAtMs;
  if (elapsed < 0) {
    return "up to ~5m";
  }
  if (elapsed < CATALOG_POLL_INTERVAL_MS) {
    const remaining = CATALOG_POLL_INTERVAL_MS - elapsed;
    if (remaining <= 60_000) {
      return "<1m";
    }
    const mins = Math.min(5, Math.max(1, Math.round(remaining / 60_000)));
    return `~${mins}m`;
  }
  if (elapsed <= CATALOG_POLL_INTERVAL_MS + CATALOG_OVERDUE_GRACE_MS) {
    return "<1m";
  }
  return "up to ~5m";
}

export function localDateKey(nowMs: number): string {
  const d = new Date(nowMs);
  const year = d.getFullYear();
  const month = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

export function usageTotalsEqual(a: UsageBucket, b: UsageBucket): boolean {
  return (
    a.requests === b.requests &&
    a.input_tokens === b.input_tokens &&
    a.cached_tokens === b.cached_tokens &&
    a.output_tokens === b.output_tokens &&
    a.reasoning_tokens === b.reasoning_tokens
  );
}

export function shouldInvalidateUsageOnSnapshot(
  prev: SettingsSnapshot | null,
  next: SettingsSnapshot,
): boolean {
  if (prev === null) return false;
  const prevStatsRequests = prev.stats?.usage.requests ?? null;
  const nextStatsRequests = next.stats?.usage.requests ?? null;
  if (prevStatsRequests !== null && nextStatsRequests !== null) {
    if (prevStatsRequests !== nextStatsRequests) {
      return true;
    }
  } else if (prevStatsRequests === null && nextStatsRequests !== null && nextStatsRequests > 0) {
    return true;
  }

  const prevSessionRequests = prev.session_usage?.totals.requests ?? 0;
  const nextSessionRequests = next.session_usage?.totals.requests ?? 0;
  return prevSessionRequests !== nextSessionRequests;
}

export function getValidCachedUsage(
  cache: UsageCache,
  range: UsageRange,
  nowMs: number,
): CachedUsageEntry | null {
  const entry = cache[range];
  if (!entry || entry.summary.range !== range) {
    return null;
  }
  const todayLocal = localDateKey(nowMs);
  if (entry.localDate !== todayLocal) {
    return null;
  }
  const ageMs = nowMs - entry.fetchedAtMs;
  if (!Number.isFinite(ageMs) || ageMs < 0 || ageMs > USAGE_CACHE_TTL_MS) {
    return null;
  }

  const targetRank = USAGE_RANGE_RANK[range];
  for (const otherRange of USAGE_RANGE_ORDER) {
    if (USAGE_RANGE_RANK[otherRange] >= targetRank) continue;
    const other = cache[otherRange];
    if (!other || other.summary.range !== otherRange || other.localDate !== todayLocal) {
      continue;
    }
    const isOtherAtLeastAsFresh =
      other.epoch !== undefined && entry.epoch !== undefined
        ? other.epoch >= entry.epoch
        : other.fetchedAtMs >= entry.fetchedAtMs;
    if (!isOtherAtLeastAsFresh) {
      continue;
    }
    const a = other.summary.totals;
    const b = entry.summary.totals;
    if (
      a.requests > b.requests ||
      a.input_tokens > b.input_tokens ||
      a.cached_tokens > b.cached_tokens ||
      a.output_tokens > b.output_tokens ||
      a.reasoning_tokens > b.reasoning_tokens
    ) {
      return null;
    }
  }

  return entry;
}

export function invalidateUsageCacheEntries(
  cache: UsageCache,
  keepRange?: UsageRange,
  beforeEpoch?: number,
): void {
  for (const range of USAGE_RANGE_ORDER) {
    if (range === keepRange) continue;
    const entry = cache[range];
    if (
      beforeEpoch === undefined ||
      entry?.epoch === undefined ||
      entry.epoch < beforeEpoch
    ) {
      delete cache[range];
    }
  }
}

export function markUsageCacheStale(
  cache: UsageCache,
  keepRange?: UsageRange,
  beforeEpoch?: number,
): void {
  for (const range of USAGE_RANGE_ORDER) {
    if (range === keepRange) continue;
    const entry = cache[range];
    if (
      entry &&
      (beforeEpoch === undefined || entry.epoch === undefined || entry.epoch < beforeEpoch)
    ) {
      entry.stale = true;
    }
  }
}

export function createInitialAppState(): AppState {
  return {
    connected: false,
    standalone: false,
    hydratedFromInitialResult: false,
    initialTabApplied: false,
    tabPinnedByUser: false,
    activeTab: "settings",
    snapshot: null,
    snapshotEpoch: 0,
    loadError: null,
    sidecarStatus: "connected",
    sidecarFailStreak: 0,

    refreshing: false,
    saving: false,
    testing: false,
    clearing: false,
    updatingIntegration: false,
    reopenBusy: false,
    unhealthyStreak: 0,

    apiKeyDraft: "",
    geminiKeyEditOpen: false,
    clearConfirmOpen: false,
    disableProxyConfirmOpen: false,
    advOpen: false,
    keyFeedback: null,
    modelFeedback: null,
    advFeedback: null,
    catalogRefreshReminder: null,

    codexBusy: false,
    codexTesting: false,
    codexAuthorizeUrl: null,
    codexManualFallbackOpen: false,
    codexManualInputDraft: "",
    codexSignOutConfirmOpen: false,
    codexFeedback: null,
    codexModelFeedback: null,
    codexCompactionFeedback: null,

    ollamaApiKeyDraft: "",
    ollamaKeyEditOpen: false,
    ollamaClearConfirmOpen: false,
    ollamaSaving: false,
    ollamaTesting: false,
    ollamaClearing: false,
    ollamaKeyFeedback: null,
    ollamaModelFeedback: null,

    openrouterApiKeyDraft: "",
    openrouterKeyEditOpen: false,
    openrouterClearConfirmOpen: false,
    openrouterSaving: false,
    openrouterTesting: false,
    openrouterClearing: false,
    openrouterKeyFeedback: null,
    openrouterModelFeedback: null,
    openrouterCatalog: null,
    openrouterCatalogTotalCount: 0,
    openrouterCatalogCodingReadyCount: 0,
    openrouterCatalogLoading: false,
    openrouterCatalogError: null,
    openrouterCatalogNote: null,
    openrouterZdrFetched: false,
    openrouterZdrError: null,
    openrouterZdrSaving: false,

    opencodeGoBusy: false,
    openCodeGoConfigured: false,
    openCodeGoEnabled: false,

    ollamaLocalBusy: false,
    ollamaLocalTesting: false,
    ollamaLocalCatalogLoading: false,
    ollamaLocalCatalogFetched: false,
    ollamaLocalReachable: null,
    ollamaLocalModels: null,
    ollamaLocalCatalogError: null,
    ollamaLocalFeedback: null,
    ollamaLocalModelFeedback: null,

    customEndpointBusy: false,
    customEndpointForm: null,
    customEndpointResults: {},
    customEndpointListFeedback: null,

    usageRange: "7d",
    usageUnit: "usd",
    usageGroup: "provider",
    usageSummary: null,
    usageLoading: false,
    usageError: null,
    usageEpoch: 0,

    toastMessage: null,
  };
}
