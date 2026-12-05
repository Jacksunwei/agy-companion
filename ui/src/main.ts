import { buildBannerNode, computeBannerSignature } from "./banners.ts";
import { destroyQuotaPopover, hideQuotaPopover } from "./codex_limits.ts";
import {
  copyTextWithFallback,
  createBrandMarkSvg,
  createIcon,
  createThemeController,
  createToastController,
  createTooltipController,
  el,
  quitReopenSentence,
} from "./dom.ts";
import { createFooterController } from "./footer.ts";
import { createMonitorController } from "./monitor.ts";
import { createSettingsView } from "./settings.ts";
import {
  FEEDBACK_AUTO_DISMISS_MS,
  UNHEALTHY_BACKOFF_MS,
  USAGE_REFRESH_DIM_DELAY_MS,
  chooseInitialTab,
  createAutoDismissTimer,
  createCatalogRefreshReminder,
  detectTimerDriftWake,
  getValidCachedUsage,
  invalidateUsageCacheEntries,
  needsSettingsAttention,
  nextPollDelayMs,
  nextSidecarFailureState,
  nextTabForKey,
  reconcileCatalogRefreshReminder,
  shouldApplyRefresh,
  shouldInvalidateUsageOnSnapshot,
  toggleEnabledModel,
  usageTotalsEqual,
  utcDateKey,
} from "./state.ts";
import "./style.css";
import {
  CURATED_CODEX_MODEL_CATALOG,
  CURATED_OLLAMA_MODEL_CATALOG,
  DEFAULT_ENABLED_CODEX_MODELS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  parseSettingsSnapshot,
  parseStartCodexLoginPayload,
  parseTestConnectionPayload,
  parseUpdateStatusSnapshot,
  parseUsageSummary,
  validateApiKey,
  type AccountPlanChoice,
  type ActiveTab,
  type AppState,
  type InlineFeedback,
  type SaveSettingsArgs,
  type SettingsSnapshot,
  type UpdateStatusSnapshot,
  type UsageCache,
  type UsageGroup,
  type UsageRange,
  type UsageUnit,
} from "./types.ts";
import {
  callSidecarApi,
  detectSidecarContext,
  inferThemeFromCssVars,
  isPluginHostProtocol,
  type SidecarApiOutcome,
} from "./transport.ts";
import {
  buildUpdateHeaderRenderState,
  createUpdateHeaderController,
  createUpgradePoller,
} from "./update_header.ts";
import { buildUsageView, computeUsageSignature } from "./usage.ts";

const FOCUS_RECHECK_MIN_GAP_MS = 2_000;

type ToolOutcome<T> = SidecarApiOutcome<T>;

async function main(): Promise<void> {
  const root = document.getElementById("app");
  if (!root) return;

  const sidecarCtx = detectSidecarContext(window.location.search, window.location.protocol);
  const isPluginHost = isPluginHostProtocol(window.location.protocol);

  const state: AppState = {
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

    ollamaApiKeyDraft: "",
    ollamaKeyEditOpen: false,
    ollamaClearConfirmOpen: false,
    ollamaSaving: false,
    ollamaTesting: false,
    ollamaClearing: false,
    ollamaKeyFeedback: null,
    ollamaModelFeedback: null,

    usageRange: "7d",
    usageUnit: "usd",
    usageGroup: "model",
    usageSummary: null,
    usageLoading: false,
    usageError: null,
    usageEpoch: 0,

    toastMessage: null,
  };

  let pollTimer: number | null = null;
  let destroyed = false;
  const keyFeedbackTimer = createAutoDismissTimer();
  const codexFeedbackTimer = createAutoDismissTimer();
  const ollamaKeyFeedbackTimer = createAutoDismissTimer();
  const modelFeedbackTimers = {
    modelFeedback: createAutoDismissTimer(),
    codexModelFeedback: createAutoDismissTimer(),
    ollamaModelFeedback: createAutoDismissTimer(),
  };
  let lastPollCompletedAt = 0;
  let lastBannerSig: string | null = null;
  let lastUsageSig: string | null = null;
  let checkingUpdate = false;
  let optimisticUpdate: UpdateStatusSnapshot | null = null;
  const usageCache: UsageCache = {};
  let usageInvalidatedBeforeEpoch = 0;
  const usageRangeEpochs: Record<UsageRange, number> = { "1d": 0, "7d": 0, "30d": 0 };
  const usageRefreshDimTimer = createAutoDismissTimer();

  function setKeyFeedback(feedback: InlineFeedback | null, autoDismissMs?: number): void {
    keyFeedbackTimer.cancel();
    state.keyFeedback = feedback;
    if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
      keyFeedbackTimer.schedule(autoDismissMs, () => {
        if (state.keyFeedback === feedback) {
          state.keyFeedback = null;
          settingsView.update(state);
        }
      });
    }
  }

  function setCodexFeedback(feedback: InlineFeedback | null, autoDismissMs?: number): void {
    codexFeedbackTimer.cancel();
    state.codexFeedback = feedback;
    if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
      codexFeedbackTimer.schedule(autoDismissMs, () => {
        if (state.codexFeedback === feedback) {
          state.codexFeedback = null;
          settingsView.update(state);
        }
      });
    }
  }

  function setOllamaKeyFeedback(feedback: InlineFeedback | null, autoDismissMs?: number): void {
    ollamaKeyFeedbackTimer.cancel();
    state.ollamaKeyFeedback = feedback;
    if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
      ollamaKeyFeedbackTimer.schedule(autoDismissMs, () => {
        if (state.ollamaKeyFeedback === feedback) {
          state.ollamaKeyFeedback = null;
          settingsView.update(state);
        }
      });
    }
  }

  function setModelFeedback(
    field: "modelFeedback" | "codexModelFeedback" | "ollamaModelFeedback",
    feedback: InlineFeedback | null,
  ): void {
    const timer = modelFeedbackTimers[field];
    timer.cancel();
    state[field] = feedback;
    if (feedback?.tone === "ok") {
      timer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => {
        if (state[field] === feedback) {
          state[field] = null;
          settingsView.update(state);
        }
      });
    }
  }

  function isWriteInFlight(): boolean {
    return (
      state.saving ||
      state.clearing ||
      state.updatingIntegration ||
      state.reopenBusy ||
      state.codexBusy ||
      state.ollamaSaving ||
      state.ollamaClearing
    );
  }

  /* =========================================================================
   * STATIC 3-ZONE SHELL MOUNT (PRESERVES INPUT FOCUS & POPOVER STABILITY)
   * ========================================================================= */
  const hdr = el("header", "hdr");
  const brand = el("div", "brand");
  const mark = el("span", "brand-mark");
  mark.append(createBrandMarkSvg());
  brand.append(mark, el("h1", "brand-name", "Antigravity Companion"));

  const nav = el("nav", "hdr-nav");
  nav.setAttribute("aria-label", "Companion views");
  const tablist = el("div", "hdr-tabs");
  tablist.setAttribute("role", "tablist");
  tablist.setAttribute("aria-label", "Companion views");
  nav.append(tablist);

  const tabSpecs: ReadonlyArray<{
    id: ActiveTab;
    icon: "pulse" | "bars" | "gear";
    label: string;
  }> = [
    { id: "monitor", icon: "pulse", label: "Monitor" },
    { id: "usage", icon: "bars", label: "Usage & Costs" },
    { id: "settings", icon: "gear", label: "Settings" },
  ];
  const tabOrder: ReadonlyArray<ActiveTab> = tabSpecs.map((spec) => spec.id);

  const tabBtns = new Map<ActiveTab, HTMLButtonElement>();
  const settingsDot = el("span", "tab-dot");
  settingsDot.hidden = true;

  for (const spec of tabSpecs) {
    const btn = el("button", "icon-tab");
    const isActive = state.activeTab === spec.id;
    btn.id = `tab-${spec.id}`;
    btn.type = "button";
    btn.setAttribute("role", "tab");
    btn.setAttribute("aria-label", spec.label);
    btn.setAttribute("aria-controls", `panel-${spec.id}`);
    btn.setAttribute("aria-selected", String(isActive));
    btn.setAttribute("tabindex", isActive ? "0" : "-1");
    btn.title = spec.label;
    btn.append(createIcon(spec.icon));
    if (spec.id === "settings") {
      btn.append(settingsDot);
    }
    btn.addEventListener("click", () => {
      selectTab(spec.id, true);
    });
    tabBtns.set(spec.id, btn);
    tablist.append(btn);
  }
  tablist.addEventListener("keydown", (event: KeyboardEvent) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const focusedTab =
      tabSpecs.find((spec) => tabBtns.get(spec.id) === document.activeElement)?.id ??
      state.activeTab;
    const nextTab = nextTabForKey(tabOrder, focusedTab, event.key);
    if (!nextTab) return;
    event.preventDefault();
    selectTab(nextTab, true);
    tabBtns.get(nextTab)?.focus();
  });
  hdr.append(brand, nav);

  const scroll = el("main", "pane-scroll");
  const contentWrap = el("div", "content-wrap");
  const bannerSlot = el("div", "banner-slot");
  const monitorPanel = el("div", "tab-panel");
  monitorPanel.id = "panel-monitor";
  monitorPanel.setAttribute("role", "tabpanel");
  monitorPanel.setAttribute("aria-labelledby", "tab-monitor");

  const usagePanel = el("div", "tab-panel");
  usagePanel.id = "panel-usage";
  usagePanel.setAttribute("role", "tabpanel");
  usagePanel.setAttribute("aria-labelledby", "tab-usage");

  function clearUsageRefreshDim(): void {
    usageRefreshDimTimer.cancel();
    usagePanel.classList.remove("is-refreshing");
    usagePanel.removeAttribute("aria-busy");
  }

  function invalidateUsageCache(keepRange?: UsageRange, maxBlockedEpoch?: number): void {
    const threshold = maxBlockedEpoch ?? state.usageEpoch;
    usageInvalidatedBeforeEpoch = Math.max(usageInvalidatedBeforeEpoch, threshold);
    const siblingBeforeEpoch =
      keepRange !== undefined && maxBlockedEpoch !== undefined
        ? maxBlockedEpoch + 1
        : undefined;
    invalidateUsageCacheEntries(usageCache, keepRange, siblingBeforeEpoch);
  }

  root.replaceChildren(hdr, scroll);

  const tooltip = createTooltipController(root);
  const monitorCtrl = createMonitorController(monitorPanel, tooltip);
  const settingsView = createSettingsView(
    {
      onOpenExternalUrl: (url, displayUrl) => {
        void handleOpenExternalUrl(url, displayUrl);
      },
      onDraftChange: (draft) => {
        state.apiKeyDraft = draft;
        settingsView.update(state);
      },
      onOpenGeminiKeyEdit: () => {
        state.geminiKeyEditOpen = true;
        state.clearConfirmOpen = false;
        settingsView.update(state);
        settingsView.focusKeyInput();
      },
      onCancelGeminiKeyEdit: () => {
        state.geminiKeyEditOpen = false;
        state.apiKeyDraft = "";
        settingsView.clearKeyInputDom();
        settingsView.update(state);
      },
      onSaveKey: () => {
        void handleSaveKey();
      },
      onTestConnection: () => {
        void handleTestConnection();
      },
      onToggleClearConfirm: () => {
        state.clearConfirmOpen = !state.clearConfirmOpen;
        if (state.clearConfirmOpen) {
          state.geminiKeyEditOpen = false;
        }
        settingsView.update(state);
      },
      onCancelClear: () => {
        state.clearConfirmOpen = false;
        settingsView.update(state);
      },
      onClearKey: () => {
        void handleClearKey();
      },
      onToggleModel: (modelId) => {
        void handleToggleModel(modelId);
      },
      onRestoreDefaultModels: () => {
        void handleRestoreDefaultModels();
      },
      onStartCodexLogin: () => {
        void handleStartCodexLogin();
      },
      onOpenPendingCodexUrl: () => {
        handleOpenPendingCodexUrlSync();
      },
      onCopyPendingCodexUrl: () => {
        void handleCopyPendingCodexUrl();
      },
      onCancelCodexLogin: () => {
        void handleCancelCodexLogin();
      },
      onToggleCodexFallbackOpen: (open) => {
        state.codexManualFallbackOpen = open;
      },
      onCodexManualInputChange: (draft) => {
        state.codexManualInputDraft = draft;
        settingsView.update(state);
      },
      onCompleteCodexLogin: () => {
        void handleCompleteCodexLogin();
      },
      onTestCodexConnection: () => {
        void handleTestCodexConnection();
      },
      onToggleCodexSignOutConfirm: () => {
        state.codexSignOutConfirmOpen = !state.codexSignOutConfirmOpen;
        settingsView.update(state);
      },
      onCancelCodexSignOut: () => {
        state.codexSignOutConfirmOpen = false;
        settingsView.update(state);
      },
      onDisconnectCodex: () => {
        void handleDisconnectCodex();
      },
      onToggleCodexModel: (modelId) => {
        void handleToggleCodexModel(modelId);
      },
      onRestoreDefaultCodexModels: () => {
        void handleRestoreDefaultCodexModels();
      },
      onOllamaDraftChange: (draft) => {
        state.ollamaApiKeyDraft = draft;
        settingsView.update(state);
      },
      onOpenOllamaKeyEdit: () => {
        state.ollamaKeyEditOpen = true;
        state.ollamaClearConfirmOpen = false;
        settingsView.update(state);
        settingsView.focusOllamaKeyInput();
      },
      onCancelOllamaKeyEdit: () => {
        state.ollamaKeyEditOpen = false;
        state.ollamaApiKeyDraft = "";
        settingsView.clearOllamaKeyInputDom();
        settingsView.update(state);
      },
      onSaveOllamaKey: () => {
        void handleSaveOllamaKey();
      },
      onTestOllamaConnection: () => {
        void handleTestOllamaConnection();
      },
      onToggleOllamaClearConfirm: () => {
        state.ollamaClearConfirmOpen = !state.ollamaClearConfirmOpen;
        if (state.ollamaClearConfirmOpen) {
          state.ollamaKeyEditOpen = false;
        }
        settingsView.update(state);
      },
      onCancelOllamaClear: () => {
        state.ollamaClearConfirmOpen = false;
        settingsView.update(state);
      },
      onClearOllamaKey: () => {
        void handleClearOllamaKey();
      },
      onToggleOllamaModel: (modelId) => {
        void handleToggleOllamaModel(modelId);
      },
      onRestoreDefaultOllamaModels: () => {
        void handleRestoreDefaultOllamaModels();
      },
      onSelectAccountPlan: (plan) => {
        void handleSelectAccountPlan(plan);
      },
      onToggleAutoCheckUpdates: (enabled) => {
        void handleToggleAutoCheckUpdates(enabled);
      },
      onToggleAdvOpen: (open) => {
        state.advOpen = open;
      },
      onRecheckIntegration: () => {
        void refreshSettings(false);
      },
      onOpenDisableProxyConfirm: () => {
        state.disableProxyConfirmOpen = true;
        settingsView.update(state);
      },
      onCancelDisableProxy: () => {
        state.disableProxyConfirmOpen = false;
        settingsView.update(state);
      },
      onDisableProxy: () => {
        void handleSetLauncherIntegration(false);
      },
      onEnableProxy: () => {
        void handleSetLauncherIntegration(true);
      },
    },
    tooltip,
  );
  settingsView.root.id = "panel-settings";
  settingsView.root.setAttribute("role", "tabpanel");
  settingsView.root.setAttribute("aria-labelledby", "tab-settings");

  contentWrap.append(bannerSlot, monitorPanel, usagePanel, settingsView.root);
  scroll.append(contentWrap);

  const footerCtrl = createFooterController(root);
  const toastCtrl = createToastController(root);
  const updateHeaderCtrl = createUpdateHeaderController(brand, root, {
    onCheckUpdate: () => {
      void handleCheckUpdate();
    },
    onStartUpgrade: () => {
      void handleStartUpgrade();
    },
    onReloadPanel: () => {
      window.location.reload();
    },
    onOpenExternalUrl: (url, displayUrl) => {
      void handleOpenExternalUrl(url, displayUrl);
    },
    onToast: showToast,
  });
  const upgradePoller = createUpgradePoller({
    pollUpdateStatus: () => callTool("get_update_status", {}, parseUpdateStatusSnapshot),
    getPlatform: () => state.snapshot?.platform ?? "macos",
    onUpdateStatus: (status) => {
      applyUpdateStatus(status);
    },
    onHoldingChange: () => {
      renderHeader();
      footerCtrl.update(state);
    },
    onDisconnectTimeout: () => {
      void refreshSettings(true);
    },
    reloadPage: () => {
      window.location.reload();
    },
  });
  const themeCtrl = createThemeController(
    document.documentElement,
    root,
    typeof window.matchMedia === "function" ? (q) => window.matchMedia(q) : null,
  );

  /* =========================================================================
   * RENDERERS (IN-PLACE FOR HEADER, SETTINGS & FOOTER; REBUILD MONITOR/USAGE)
   * ========================================================================= */
  function showToast(message: string): void {
    state.toastMessage = message;
    toastCtrl.show(message, 3200, () => {
      if (state.toastMessage === message) {
        state.toastMessage = null;
      }
    });
  }

  function renderHeader(): void {
    updateHeaderCtrl.update(
      buildUpdateHeaderRenderState(
        state,
        checkingUpdate,
        upgradePoller.isHoldingUpgrading(),
        optimisticUpdate,
      ),
    );
    for (const [id, btn] of tabBtns.entries()) {
      const selected = state.activeTab === id;
      btn.setAttribute("aria-selected", String(selected));
      btn.setAttribute("tabindex", selected ? "0" : "-1");
    }

    settingsDot.hidden = !(
      needsSettingsAttention(state.snapshot) && state.activeTab !== "settings"
    );
  }

  function renderBanner(): void {
    const nowMs = Date.now();
    const sig = computeBannerSignature(state, nowMs);
    if (sig === lastBannerSig) return;
    lastBannerSig = sig;
    const node = buildBannerNode(
      state,
      {
        onRecheck: () => {
          void refreshSettings(false);
        },
        onEnableProxy: () => {
          void handleSetLauncherIntegration(true);
        },
        onDismissCatalogReminder: () => {
          state.catalogRefreshReminder = null;
          renderBanner();
        },
        onToast: showToast,
        onReloadPanel: () => {
          window.location.reload();
        },
        onReopenWithCompanion: () => {
          void handleReopenWithCompanion("reopen_with_companion");
        },
        onCancelReopen: () => {
          void handleReopenWithCompanion("cancel_reopen_with_companion");
        },
      },
      nowMs,
    );
    if (node) {
      bannerSlot.replaceChildren(node);
    } else {
      bannerSlot.replaceChildren();
    }
  }

  function renderActiveTab(): void {
    monitorPanel.hidden = state.activeTab !== "monitor";
    usagePanel.hidden = state.activeTab !== "usage";
    settingsView.root.hidden = state.activeTab !== "settings";

    if (state.activeTab === "monitor") {
      monitorCtrl.update(state, sidecarCtx?.conversationId != null);
    } else if (state.activeTab === "usage") {
      const usageSig = computeUsageSignature(state);
      if (usageSig !== lastUsageSig) {
        lastUsageSig = usageSig;
        const activeEl = document.activeElement;
        const focusedCtrl =
          activeEl instanceof HTMLElement && usagePanel.contains(activeEl)
            ? activeEl.getAttribute("data-usage-ctrl")
            : null;
        usagePanel.replaceChildren(
          buildUsageView(state, {
            onSelectRange: (range: UsageRange) => {
              const retryActiveError =
                state.usageRange === range && state.usageError !== null && !state.usageLoading;
              if (state.usageRange === range && !retryActiveError) {
                return;
              }
              const cached = retryActiveError
                ? null
                : getValidCachedUsage(usageCache, range, Date.now());
              if (cached) {
                clearUsageRefreshDim();
                state.usageRange = range;
                state.usageSummary = cached.summary;
                state.usageLoading = false;
                state.usageError = null;
                renderActiveTab();
                void loadUsage(range, true);
                return;
              }
              state.usageRange = range;
              void loadUsage(range, false);
            },
            onSelectUnit: (unit: UsageUnit) => {
              state.usageUnit = unit;
              renderActiveTab();
            },
            onSelectGroup: (group: UsageGroup) => {
              state.usageGroup = group;
              renderActiveTab();
            },
          }),
        );
        if (focusedCtrl) {
          const nextCtrl = Array.from(
            usagePanel.querySelectorAll("button[data-usage-ctrl]"),
          ).find((btn) => btn.getAttribute("data-usage-ctrl") === focusedCtrl);
          if (nextCtrl instanceof HTMLElement) {
            nextCtrl.focus();
          }
        }
      }
    } else {
      settingsView.update(state);
    }
  }

  function renderAll(): void {
    renderHeader();
    renderBanner();
    renderActiveTab();
    footerCtrl.update(state);
  }

  function selectTab(tab: ActiveTab, fromUser: boolean): void {
    if (fromUser) {
      state.tabPinnedByUser = true;
    }
    if (state.activeTab !== tab) {
      if (state.activeTab === "monitor") {
        monitorCtrl.clearPending();
      } else if (state.activeTab === "usage") {
        clearUsageRefreshDim();
      }
      tooltip.hideNow();
      hideQuotaPopover();
      state.activeTab = tab;
      scroll.scrollTop = 0;
    }
    if (tab === "usage") {
      const cached = getValidCachedUsage(usageCache, state.usageRange, Date.now());
      if (cached) {
        clearUsageRefreshDim();
        state.usageSummary = cached.summary;
        state.usageLoading = false;
        state.usageError = null;
      }
    }
    renderAll();
    if (tab === "usage" && state.connected && !state.standalone) {
      const silent =
        state.usageSummary !== null && state.usageSummary.range === state.usageRange;
      void loadUsage(state.usageRange, silent);
    }
  }

  function applySnapshot(snap: SettingsSnapshot): void {
    const prevSnap = state.snapshot;
    if (shouldInvalidateUsageOnSnapshot(prevSnap, snap)) {
      invalidateUsageCache();
    }
    const wasCodexAuthed = prevSnap?.config.providers.codex.authenticated === true;
    const wasCodexPending =
      prevSnap?.codex_login_pending === true || state.codexAuthorizeUrl !== null;

    state.snapshot = snap;
    state.loadError = null;
    if (!snap.config.providers.gemini.api_key_configured) {
      state.geminiKeyEditOpen = false;
    }
    if (!snap.config.providers.ollama.api_key_configured) {
      state.ollamaKeyEditOpen = false;
      state.ollamaClearConfirmOpen = false;
    }
    if (snap.proxy.reachable) {
      state.unhealthyStreak = 0;
    } else {
      state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
    }

    state.catalogRefreshReminder = reconcileCatalogRefreshReminder(
      state.catalogRefreshReminder,
      snap,
    );

    if (!snap.codex_login_pending) {
      if (state.codexAuthorizeUrl !== null) {
        state.codexAuthorizeUrl = null;
        state.codexManualFallbackOpen = false;
        state.codexManualInputDraft = "";
        settingsView.clearCodexManualInputDom();
      }
      if (!wasCodexAuthed && snap.config.providers.codex.authenticated && wasCodexPending) {
        setCodexFeedback({ tone: "ok", text: "Signed in" }, FEEDBACK_AUTO_DISMISS_MS);
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          prevSnap,
          snap,
          Date.now(),
        );
      }
    }

    if (!state.initialTabApplied && !state.tabPinnedByUser) {
      state.activeTab = chooseInitialTab(snap);
      state.initialTabApplied = true;
    }

    if (snap.update !== undefined && snap.update !== null) {
      optimisticUpdate = null;
    }
    upgradePoller.syncSettingsSnapshot(snap);

    renderAll();
  }

  function recordSidecarSuccess(): void {
    state.sidecarFailStreak = 0;
    if (state.sidecarStatus !== "connected") {
      state.sidecarStatus = "connected";
    }
  }

  function recordSidecarFailure(
    outcome: { status?: number; networkError?: boolean },
  ): void {
    const next = nextSidecarFailureState(
      state.sidecarStatus ?? "connected",
      state.sidecarFailStreak ?? 0,
      outcome,
      upgradePoller.isHoldingUpgrading(),
    );
    state.sidecarStatus = next.status;
    state.sidecarFailStreak = next.failStreak;
    if (state.sidecarStatus === "session_expired") {
      clearPollTimer();
      clearUsageRefreshDim();
      upgradePoller.destroy();
    }
  }

  function applyUpdateStatus(status: UpdateStatusSnapshot): void {
    optimisticUpdate = status;
    if (state.snapshot) {
      state.snapshot = { ...state.snapshot, update: status };
    }
    renderHeader();
    footerCtrl.update(state);
  }

  async function handleCheckUpdate(): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      checkingUpdate ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    state.snapshotEpoch += 1;
    checkingUpdate = true;
    renderHeader();

    const outcome = await callTool("check_update", {}, parseUpdateStatusSnapshot);
    checkingUpdate = false;

    if (outcome.ok) {
      recordSidecarSuccess();
      state.snapshotEpoch += 1;
      applyUpdateStatus(outcome.data);
      const cooldown = outcome.data.manual_cooldown_remaining_secs;
      const checkErr = outcome.data.check_error?.trim() || "";
      if (cooldown !== null && cooldown !== undefined && cooldown > 0) {
        showToast(`Checked just now \u2014 try again in ${cooldown}s`);
      } else if (checkErr.length > 0) {
        showToast(`Update check failed: ${checkErr}`);
      } else if (outcome.data.state === "up_to_date") {
        updateHeaderCtrl.notifyManualCheckUpToDate();
      } else if (outcome.data.state === "upgrading") {
        upgradePoller.notifyUpgradeStarted(outcome.data);
      }
    } else {
      recordSidecarFailure(outcome);
      showToast(outcome.error);
      renderAll();
    }
  }

  async function handleStartUpgrade(): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    state.snapshotEpoch += 1;
    const currentUpdate = optimisticUpdate ?? state.snapshot?.update ?? null;
    if (currentUpdate) {
      applyUpdateStatus({ ...currentUpdate, state: "upgrading", error: null });
    }

    const outcome = await callTool("start_upgrade", {}, parseUpdateStatusSnapshot);
    if (outcome.ok) {
      recordSidecarSuccess();
      state.snapshotEpoch += 1;
      applyUpdateStatus(outcome.data);
      upgradePoller.notifyUpgradeStarted(outcome.data);
    } else {
      recordSidecarFailure(outcome);
      const base = currentUpdate ?? {
        state: "failed" as const,
        channel: "npx" as const,
        current_version: state.snapshot?.binary_version || "",
        latest_version: null,
        can_one_click_upgrade: true,
        fallback_command: "npx -y agy-companion@latest install",
        checked_at_ms: null,
        error: null,
      };
      applyUpdateStatus({
        ...base,
        state: "failed",
        error: outcome.error,
      });
      renderBanner();
    }
  }

  /* =========================================================================
   * SIDECAR API INVOCATION HELPERS
   * ========================================================================= */
  async function callTool<T>(
    name: string,
    args: Record<string, unknown>,
    parser: (raw: unknown) => T | null,
  ): Promise<ToolOutcome<T>> {
    if (!sidecarCtx) {
      return { ok: false, error: "Sidecar Web UI transport unavailable." };
    }
    const outcome = await callSidecarApi(sidecarCtx, name, args, parser);
    if (!outcome.ok && outcome.status === 401) {
      recordSidecarFailure(outcome);
      renderAll();
    }
    return outcome;
  }

  function clearCodexUsageLimits(): void {
    if (state.snapshot?.codex_usage_limits) {
      state.snapshot = { ...state.snapshot, codex_usage_limits: null };
    }
  }

  function clearOllamaBalance(): void {
    if (state.snapshot?.ollama_balance) {
      state.snapshot = { ...state.snapshot, ollama_balance: null };
    }
  }

  async function refreshSettings(
    isBackgroundPoll: boolean,
    wakeOpts?: { wake?: boolean; online?: boolean },
  ): Promise<void> {
    if (!state.connected || state.standalone || state.refreshing) return;
    if (isBackgroundPoll && state.sidecarStatus === "session_expired") return;
    if (isBackgroundPoll && isWriteInFlight()) return;

    const epoch = state.snapshotEpoch;
    state.refreshing = true;
    if (!isBackgroundPoll) {
      renderBanner();
      settingsView.update(state);
    }

    const args: Record<string, unknown> = {};
    if (wakeOpts?.wake) {
      args.wake = true;
    }
    if (wakeOpts?.online) {
      args.online = true;
    }

    const outcome = await callTool("get_settings", args, parseSettingsSnapshot);
    state.refreshing = false;
    lastPollCompletedAt = Date.now();

    if (!shouldApplyRefresh(epoch, state.snapshotEpoch, isWriteInFlight())) {
      if (state.sidecarStatus !== "session_expired") {
        scheduleNextPoll();
      }
      return;
    }

    if (outcome.ok) {
      recordSidecarSuccess();
      applySnapshot(outcome.data);
      if (state.activeTab === "usage" && !state.usageLoading) {
        void loadUsage(state.usageRange, true);
      }
    } else {
      recordSidecarFailure(outcome);
      state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
      if (!state.snapshot) {
        state.loadError = outcome.error;
      }
      renderAll();
    }

    if (state.sidecarStatus !== "session_expired") {
      scheduleNextPoll();
    }
  }

  async function loadUsage(range: UsageRange, silent: boolean): Promise<void> {
    if (!state.connected || state.standalone || destroyed) return;
    state.usageEpoch += 1;
    const epoch = state.usageEpoch;
    usageRangeEpochs[range] += 1;
    const rangeEpoch = usageRangeEpochs[range];
    const startedAtMs = Date.now();

    if (!silent) {
      clearUsageRefreshDim();
      state.usageLoading = true;
      state.usageError = null;
      if (state.activeTab === "usage") {
        renderActiveTab();
      }
      if (state.usageSummary !== null && state.activeTab === "usage") {
        usageRefreshDimTimer.schedule(USAGE_REFRESH_DIM_DELAY_MS, () => {
          if (
            !destroyed &&
            state.sidecarStatus !== "session_expired" &&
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

    const outcome = await callTool("get_usage", { range }, parseUsageSummary);
    if (destroyed) return;

    if (
      outcome.ok &&
      state.sidecarStatus !== "session_expired" &&
      epoch > usageInvalidatedBeforeEpoch &&
      rangeEpoch === usageRangeEpochs[range]
    ) {
      const prevCached = usageCache[range];
      if (prevCached && !usageTotalsEqual(prevCached.summary.totals, outcome.data.totals)) {
        invalidateUsageCache(range, epoch - 1);
      }
      usageCache[range] = {
        summary: outcome.data,
        fetchedAtMs: startedAtMs,
        utcDate: utcDateKey(startedAtMs),
        epoch,
      };
    }

    if (state.usageEpoch !== epoch) {
      return;
    }

    clearUsageRefreshDim();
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
      renderActiveTab();
    }
  }

  /* =========================================================================
   * SETTINGS & LAUNCHER MUTATIONS (SERIALIZED WITH EPOCH + WRITE LOCKOUT)
   * ========================================================================= */
  async function handleOpenExternalUrl(url: string, displayUrl: string): Promise<void> {
    let opened = false;
    if (state.connected && !state.standalone) {
      try {
        const popup = window.open(url, "_blank", "noopener,noreferrer");
        // Antigravity's Electron plugin:// host opens external URLs via setWindowOpenHandler
        // and returns `{ action: 'deny' }`, which makes `window.open` return `null` on success.
        if (popup !== null || isPluginHost) {
          opened = true;
        }
      } catch {
        opened = false;
      }
    }
    if (!opened) {
      const copied = await copyTextWithFallback(url);
      showToast(copied ? `Copied ${displayUrl}` : `Open ${displayUrl} in your browser`);
    }
  }

  async function handleSaveKey(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    const validationErr = validateApiKey(state.apiKeyDraft);
    if (validationErr) {
      setKeyFeedback({ tone: "err", text: validationErr });
      settingsView.update(state);
      return;
    }

    const trimmed = state.apiKeyDraft.trim();
    state.snapshotEpoch += 1;
    state.saving = true;
    setKeyFeedback(null);
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        gemini: {
          api_key: { set: trimmed },
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.saving = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.apiKeyDraft = "";
      state.geminiKeyEditOpen = false;
      state.clearConfirmOpen = false;
      settingsView.clearKeyInputDom();
      setKeyFeedback({ tone: "ok", text: "Key saved" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
    } else {
      setKeyFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleClearKey(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.clearing = true;
    setKeyFeedback(null);
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        gemini: {
          api_key: "clear",
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.clearing = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.geminiKeyEditOpen = false;
      state.clearConfirmOpen = false;
      setKeyFeedback({ tone: "warn", text: "Key cleared" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
    } else {
      setKeyFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleTestConnection(): Promise<void> {
    if (!state.connected || state.standalone || state.testing || isWriteInFlight()) return;
    state.testing = true;
    setKeyFeedback({ tone: "info", text: "Testing connection\u2026" });
    settingsView.update(state);

    const outcome = await callTool("test_connection", {}, parseTestConnectionPayload);
    state.testing = false;

    if (outcome.ok) {
      setKeyFeedback(
        {
          tone: outcome.data.ok ? "ok" : "err",
          text: outcome.data.message,
        },
        outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
      );
    } else {
      setKeyFeedback({ tone: "err", text: outcome.error });
    }
    settingsView.update(state);
  }

  async function saveEnabledModels(
    nextModels: string[],
    successText: string | null,
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.saving = true;
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        gemini: {
          enabled_models: nextModels,
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.saving = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      const count = outcome.data.config.providers.gemini.enabled_models.length;
      setModelFeedback(
        "modelFeedback",
        count > 0
          ? {
              tone: "ok",
              text:
                successText ??
                `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled`,
            }
          : null,
      );
      if (outcome.data.config.providers.gemini.api_key_configured) {
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
      }
      applySnapshot(outcome.data);
    } else {
      setModelFeedback("modelFeedback", { tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleToggleModel(modelId: string): Promise<void> {
    const current =
      state.snapshot?.config.providers.gemini.enabled_models ?? [...DEFAULT_ENABLED_MODELS];
    await saveEnabledModels(toggleEnabledModel(current, modelId), null);
  }

  async function handleRestoreDefaultModels(): Promise<void> {
    await saveEnabledModels(
      [...DEFAULT_ENABLED_MODELS],
      `Restored default Gemini 4 models (${DEFAULT_ENABLED_MODELS.length} enabled)`,
    );
  }

  function openExternalUrlSync(url: string): boolean {
    if (!state.connected || state.standalone) return false;
    try {
      const popup = window.open(url, "_blank", "noopener,noreferrer");
      // Antigravity's Electron plugin:// host delegates external URLs to the system browser
      // in setWindowOpenHandler and returns `{ action: 'deny' }` (`popup === null`).
      return popup !== null || isPluginHost;
    } catch {
      return false;
    }
  }

  function handleOpenPendingCodexUrlSync(): void {
    const url = state.codexAuthorizeUrl;
    if (!url) return;
    if (!openExternalUrlSync(url)) {
      void copyTextWithFallback(url).then((copied) => {
        showToast(
          copied
            ? "Browser blocked pop-up \u2014 sign-in link copied"
            : "Copy the sign-in link and open it in your browser",
        );
      });
    }
  }

  async function handleCopyPendingCodexUrl(): Promise<void> {
    const url = state.codexAuthorizeUrl;
    if (!url) return;
    const copied = await copyTextWithFallback(url);
    showToast(copied ? "Copied OpenAI sign-in link" : "Unable to copy sign-in link");
  }

  async function handleStartCodexLogin(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.codexBusy = true;
    setCodexFeedback(null);
    state.codexSignOutConfirmOpen = false;
    settingsView.update(state);

    const outcome = await callTool("start_codex_login", {}, parseStartCodexLoginPayload);
    state.codexBusy = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.codexAuthorizeUrl = outcome.data.authorize_url;
      state.codexManualFallbackOpen = outcome.data.manual_fallback;
      state.codexManualInputDraft = "";
      settingsView.clearCodexManualInputDom();
      if (state.snapshot) {
        state.snapshot = { ...state.snapshot, codex_login_pending: true };
      }

      const opened = openExternalUrlSync(outcome.data.authorize_url);
      if (outcome.data.manual_fallback) {
        setCodexFeedback({
          tone: "warn",
          text: "Local callback port busy \u2014 paste the redirect URL below after signing in.",
        });
      } else if (!opened) {
        const copied = await copyTextWithFallback(outcome.data.authorize_url);
        setCodexFeedback({
          tone: "info",
          text: copied
            ? "Pop-up blocked \u2014 sign-in link copied, or click Open sign-in page."
            : "Click Open sign-in page to continue in your browser.",
        });
      }
      renderAll();
      scheduleNextPoll();
    } else {
      setCodexFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleCancelCodexLogin(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.codexBusy = true;
    setCodexFeedback(null);
    settingsView.update(state);

    const outcome = await callTool("cancel_codex_login", {}, parseSettingsSnapshot);
    state.codexBusy = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.codexAuthorizeUrl = null;
      state.codexManualFallbackOpen = false;
      state.codexManualInputDraft = "";
      settingsView.clearCodexManualInputDom();
      setCodexFeedback({ tone: "info", text: "Sign-in canceled" }, FEEDBACK_AUTO_DISMISS_MS);
      applySnapshot(outcome.data);
      scheduleNextPoll();
    } else {
      setCodexFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleCompleteCodexLogin(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    const trimmed = state.codexManualInputDraft.trim();
    if (!trimmed) {
      setCodexFeedback({ tone: "err", text: "Paste the callback URL or authorization code first." });
      settingsView.update(state);
      return;
    }

    state.snapshotEpoch += 1;
    state.codexBusy = true;
    setCodexFeedback({ tone: "info", text: "Completing OpenAI Codex sign-in\u2026" });
    settingsView.update(state);

    const outcome = await callTool(
      "complete_codex_login",
      { callback_input: trimmed },
      parseSettingsSnapshot,
    );
    state.codexBusy = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.codexAuthorizeUrl = null;
      state.codexManualFallbackOpen = false;
      state.codexManualInputDraft = "";
      settingsView.clearCodexManualInputDom();
      setCodexFeedback({ tone: "ok", text: "Signed in" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
      scheduleNextPoll();
    } else {
      setCodexFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleTestCodexConnection(): Promise<void> {
    if (!state.connected || state.standalone || state.codexTesting || isWriteInFlight()) return;
    const startEpoch = state.snapshotEpoch;
    const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing connection\u2026" };
    state.codexTesting = true;
    setCodexFeedback(pendingFeedback);
    settingsView.update(state);

    const outcome = await callTool(
      "test_connection",
      { provider: "codex" },
      parseTestConnectionPayload,
    );
    state.codexTesting = false;
    if (destroyed) return;

    if (state.codexFeedback === pendingFeedback) {
      if (outcome.ok) {
        setCodexFeedback(
          {
            tone: outcome.data.ok ? "ok" : "err",
            text: outcome.data.message,
          },
          outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
        );
      } else {
        setCodexFeedback({ tone: "err", text: outcome.error });
      }
    }
    settingsView.update(state);

    if (
      !outcome.ok ||
      state.sidecarStatus === "session_expired" ||
      !shouldApplyRefresh(startEpoch, state.snapshotEpoch, isWriteInFlight())
    ) {
      return;
    }

    // Invalidate any older in-flight poll that started before test_connection persisted quota.
    state.snapshotEpoch += 1;
    const refreshEpoch = state.snapshotEpoch;
    const snapOutcome = await callTool("get_settings", {}, parseSettingsSnapshot);
    lastPollCompletedAt = Date.now();
    if (destroyed || !shouldApplyRefresh(refreshEpoch, state.snapshotEpoch, isWriteInFlight())) {
      return;
    }

    if (snapOutcome.ok) {
      recordSidecarSuccess();
      applySnapshot(snapOutcome.data);
    } else {
      recordSidecarFailure(snapOutcome);
      state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
      renderAll();
    }
    scheduleNextPoll();
  }

  async function handleDisconnectCodex(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.codexBusy = true;
    clearCodexUsageLimits();
    setCodexFeedback(null);
    settingsView.update(state);

    const outcome = await callTool("disconnect_codex", {}, parseSettingsSnapshot);
    // Even on error, sign-out may have committed before the response was lost.
    state.snapshotEpoch += 1;
    state.codexBusy = false;

    if (outcome.ok) {
      state.codexSignOutConfirmOpen = false;
      state.codexAuthorizeUrl = null;
      state.codexManualFallbackOpen = false;
      state.codexManualInputDraft = "";
      settingsView.clearCodexManualInputDom();
      setCodexFeedback({ tone: "warn", text: "Signed out" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
    } else {
      setCodexFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
    if (!state.refreshing) scheduleNextPoll();
  }

  async function saveEnabledCodexModels(
    nextModels: string[],
    successText: string | null,
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.codexBusy = true;
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        codex: {
          enabled_models: nextModels,
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.codexBusy = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      const count = outcome.data.config.providers.codex.enabled_models.length;
      setModelFeedback(
        "codexModelFeedback",
        count > 0
          ? {
              tone: "ok",
              text:
                successText ??
                `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled`,
            }
          : null,
      );
      if (outcome.data.config.providers.codex.authenticated) {
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
      }
      applySnapshot(outcome.data);
    } else {
      setModelFeedback("codexModelFeedback", { tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleToggleCodexModel(modelId: string): Promise<void> {
    const current =
      state.snapshot?.config.providers.codex.enabled_models ?? [...DEFAULT_ENABLED_CODEX_MODELS];
    await saveEnabledCodexModels(
      toggleEnabledModel(current, modelId, CURATED_CODEX_MODEL_CATALOG),
      null,
    );
  }

  async function handleRestoreDefaultCodexModels(): Promise<void> {
    await saveEnabledCodexModels(
      [...DEFAULT_ENABLED_CODEX_MODELS],
      `Restored default Codex models (${DEFAULT_ENABLED_CODEX_MODELS.length} enabled)`,
    );
  }

  async function handleSaveOllamaKey(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    const validationErr = validateApiKey(state.ollamaApiKeyDraft, "ollama");
    if (validationErr) {
      setOllamaKeyFeedback({ tone: "err", text: validationErr });
      settingsView.update(state);
      return;
    }

    const trimmed = state.ollamaApiKeyDraft.trim();
    state.snapshotEpoch += 1;
    state.ollamaSaving = true;
    setOllamaKeyFeedback(null);
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        ollama: {
          api_key: { set: trimmed },
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.ollamaSaving = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.ollamaApiKeyDraft = "";
      state.ollamaKeyEditOpen = false;
      state.ollamaClearConfirmOpen = false;
      settingsView.clearOllamaKeyInputDom();
      setOllamaKeyFeedback({ tone: "ok", text: "Key saved" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
    } else {
      setOllamaKeyFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleClearOllamaKey(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.ollamaClearing = true;
    clearOllamaBalance();
    setOllamaKeyFeedback(null);
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        ollama: {
          api_key: "clear",
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.ollamaClearing = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.ollamaKeyEditOpen = false;
      state.ollamaClearConfirmOpen = false;
      setOllamaKeyFeedback({ tone: "warn", text: "Key cleared" }, FEEDBACK_AUTO_DISMISS_MS);
      state.catalogRefreshReminder = createCatalogRefreshReminder(
        state.snapshot,
        outcome.data,
        Date.now(),
      );
      applySnapshot(outcome.data);
    } else {
      setOllamaKeyFeedback({ tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleTestOllamaConnection(): Promise<void> {
    if (!state.connected || state.standalone || state.ollamaTesting || isWriteInFlight()) return;
    const startEpoch = state.snapshotEpoch;
    const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing connection\u2026" };
    state.ollamaTesting = true;
    setOllamaKeyFeedback(pendingFeedback);
    settingsView.update(state);

    const outcome = await callTool(
      "test_connection",
      { provider: "ollama" },
      parseTestConnectionPayload,
    );
    state.ollamaTesting = false;
    if (destroyed) return;

    if (state.ollamaKeyFeedback === pendingFeedback) {
      if (outcome.ok) {
        setOllamaKeyFeedback(
          {
            tone: outcome.data.ok ? "ok" : "err",
            text: outcome.data.message,
          },
          outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
        );
      } else {
        setOllamaKeyFeedback({ tone: "err", text: outcome.error });
      }
    }
    settingsView.update(state);

    if (
      !outcome.ok ||
      state.sidecarStatus === "session_expired" ||
      !shouldApplyRefresh(startEpoch, state.snapshotEpoch, isWriteInFlight())
    ) {
      return;
    }

    // Invalidate any older in-flight poll that started before test_connection persisted balance.
    state.snapshotEpoch += 1;
    const refreshEpoch = state.snapshotEpoch;
    const snapOutcome = await callTool("get_settings", {}, parseSettingsSnapshot);
    lastPollCompletedAt = Date.now();
    if (destroyed || !shouldApplyRefresh(refreshEpoch, state.snapshotEpoch, isWriteInFlight())) {
      return;
    }

    if (snapOutcome.ok) {
      recordSidecarSuccess();
      applySnapshot(snapOutcome.data);
    } else {
      recordSidecarFailure(snapOutcome);
      state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
      renderAll();
    }
    scheduleNextPoll();
  }

  async function saveEnabledOllamaModels(
    nextModels: string[],
    successText: string | null,
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.ollamaSaving = true;
    settingsView.update(state);

    const args: SaveSettingsArgs = {
      providers: {
        ollama: {
          enabled_models: nextModels,
        },
      },
    };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.ollamaSaving = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      const count = outcome.data.config.providers.ollama.enabled_models.length;
      setModelFeedback(
        "ollamaModelFeedback",
        count > 0
          ? {
              tone: "ok",
              text:
                successText ??
                `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled`,
            }
          : null,
      );
      if (outcome.data.config.providers.ollama.api_key_configured) {
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
      }
      applySnapshot(outcome.data);
    } else {
      setModelFeedback("ollamaModelFeedback", { tone: "err", text: outcome.error });
      renderAll();
    }
  }

  async function handleToggleOllamaModel(modelId: string): Promise<void> {
    const current =
      state.snapshot?.config.providers.ollama.enabled_models ?? [...DEFAULT_ENABLED_OLLAMA_MODELS];
    await saveEnabledOllamaModels(
      toggleEnabledModel(current, modelId, CURATED_OLLAMA_MODEL_CATALOG),
      null,
    );
  }

  async function handleRestoreDefaultOllamaModels(): Promise<void> {
    await saveEnabledOllamaModels(
      [...DEFAULT_ENABLED_OLLAMA_MODELS],
      `Restored default Ollama models (${DEFAULT_ENABLED_OLLAMA_MODELS.length} enabled)`,
    );
  }

  async function handleSelectAccountPlan(plan: AccountPlanChoice): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.saving = true;
    state.advFeedback = null;
    settingsView.update(state);

    const args: SaveSettingsArgs = { account_plan: plan };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.saving = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      const label =
        plan === "auto"
          ? "Auto"
          : plan === "personal"
            ? "Personal"
            : "Organization";
      state.advFeedback = { tone: "ok", text: `Saved \u00b7 Antigravity plan set to ${label}` };
      applySnapshot(outcome.data);
    } else {
      recordSidecarFailure(outcome);
      state.advFeedback = { tone: "err", text: outcome.error };
      renderAll();
    }
  }

  async function handleToggleAutoCheckUpdates(enabled: boolean): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      isWriteInFlight() ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    state.snapshotEpoch += 1;
    state.saving = true;
    state.advFeedback = null;
    settingsView.update(state);

    const args: SaveSettingsArgs = { check_for_updates: enabled };
    const outcome = await callTool(
      "save_settings",
      args as unknown as Record<string, unknown>,
      parseSettingsSnapshot,
    );
    state.saving = false;

    if (outcome.ok) {
      recordSidecarSuccess();
      state.snapshotEpoch += 1;
      showToast(enabled ? "Hourly auto-check enabled" : "Hourly auto-check off");
      applySnapshot(outcome.data);
    } else {
      recordSidecarFailure(outcome);
      state.advFeedback = { tone: "err", text: outcome.error };
      renderAll();
    }
  }

  async function handleSetLauncherIntegration(enabled: boolean): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.updatingIntegration = true;
    state.advFeedback = null;
    renderBanner();
    settingsView.update(state);

    const outcome = await callTool(
      "set_launcher_integration",
      { enabled },
      parseSettingsSnapshot,
    );
    state.updatingIntegration = false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.disableProxyConfirmOpen = false;
      const platform = outcome.data.platform;
      const reopen = quitReopenSentence(platform);
      state.advFeedback = enabled
        ? { tone: "warn", text: `Proxy re-enabled \u2014 ${reopen}` }
        : {
            tone: "warn",
            text: `Proxy disabled \u00b7 Re-enable and ${reopen} to restore models`,
          };
      applySnapshot(outcome.data);
    } else {
      state.advFeedback = { tone: "err", text: outcome.error };
      renderAll();
    }
  }

  async function handleReopenWithCompanion(
    tool: "reopen_with_companion" | "cancel_reopen_with_companion",
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight()) return;
    state.snapshotEpoch += 1;
    state.reopenBusy = true;
    renderBanner();
    settingsView.update(state);

    const outcome = await callTool(tool, {}, parseSettingsSnapshot);
    state.reopenBusy = false;

    if (outcome.ok) {
      recordSidecarSuccess();
      state.snapshotEpoch += 1;
      applySnapshot(outcome.data);
    } else {
      recordSidecarFailure(outcome);
      showToast(outcome.error);
      renderAll();
    }
  }

  /* =========================================================================
   * VISIBILITY-AWARE BACKGROUND POLLING
   * ========================================================================= */
  function clearPollTimer(): void {
    if (pollTimer !== null) {
      window.clearTimeout(pollTimer);
      pollTimer = null;
    }
  }

  function scheduleNextPoll(): void {
    clearPollTimer();
    if (
      destroyed ||
      !state.connected ||
      state.standalone ||
      document.hidden ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    const reachable = state.snapshot?.proxy.reachable ?? true;
    const codexPending =
      state.snapshot?.codex_login_pending === true ||
      (state.codexAuthorizeUrl !== null &&
        state.snapshot?.config.providers.codex.authenticated !== true);
    const delayMs = nextPollDelayMs(reachable, state.unhealthyStreak, codexPending);
    const scheduledAtMs = Date.now();
    pollTimer = window.setTimeout(() => {
      pollTimer = null;
      if (!document.hidden && state.sidecarStatus !== "session_expired") {
        const drifted = detectTimerDriftWake(scheduledAtMs, delayMs, Date.now());
        void refreshSettings(true, drifted ? { wake: true } : undefined);
      }
    }, delayMs);
  }

  function triggerWakeRecheck(online = false): void {
    if (
      !state.connected ||
      state.standalone ||
      document.hidden ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    upgradePoller.onWake();
    if (online || Date.now() - lastPollCompletedAt >= FOCUS_RECHECK_MIN_GAP_MS) {
      void refreshSettings(true, online ? { wake: true, online: true } : { wake: true });
    } else {
      scheduleNextPoll();
    }
  }

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      clearPollTimer();
    } else {
      triggerWakeRecheck(false);
    }
  });

  window.addEventListener("focus", () => {
    triggerWakeRecheck(false);
  });

  window.addEventListener("online", () => {
    triggerWakeRecheck(true);
  });

  window.addEventListener("pagehide", (event: PageTransitionEvent) => {
    clearPollTimer();
    clearUsageRefreshDim();
    if (event.persisted) {
      return;
    }
    destroyed = true;
    upgradePoller.destroy();
    keyFeedbackTimer.cancel();
    codexFeedbackTimer.cancel();
    ollamaKeyFeedbackTimer.cancel();
    for (const timer of Object.values(modelFeedbackTimers)) timer.cancel();
    toastCtrl.destroy();
    themeCtrl.destroy();
    monitorCtrl.destroy();
    tooltip.destroy();
    destroyQuotaPopover();
    updateHeaderCtrl.destroy();
    footerCtrl.destroy();
  });

  window.addEventListener("pageshow", (event: PageTransitionEvent) => {
    if (event.persisted) {
      triggerWakeRecheck(false);
    }
  });

  document.addEventListener("keydown", (e: KeyboardEvent) => {
    if (e.key === "Escape") {
      tooltip.hideNow();
      hideQuotaPopover();
      if (updateHeaderCtrl.isAnyPopoverOpen()) {
        updateHeaderCtrl.closePopovers();
      }
      if (footerCtrl.isPopoverOpen()) {
        footerCtrl.closePopover();
      }
    }
  });

  /* =========================================================================
   * CONNECT TO SIDECAR WEB UI HOST
   * ========================================================================= */
  if (!sidecarCtx) {
    state.connected = false;
    state.standalone = true;
    renderAll();
    return;
  }

  window.addEventListener("message", (event: MessageEvent) => {
    const msg = event.data as
      | { type?: unknown; payload?: { cssVariables?: Record<string, string> } }
      | null
      | undefined;
    if (!msg) return;
    if (msg.type === "theme-change") {
      const vars = msg.payload?.cssVariables;
      if (!vars || typeof vars !== "object") return;
      for (const [key, value] of Object.entries(vars)) {
        if (key.startsWith("--") && typeof value === "string") {
          document.documentElement.style.setProperty(key, value);
        }
      }
      const theme = inferThemeFromCssVars(vars);
      if (theme) {
        themeCtrl.applyHostTheme(theme);
      }
    } else if (msg.type === "companion-refresh") {
      invalidateUsageCache();
      void refreshSettings(false);
    }
  });

  state.connected = true;
  state.standalone = false;
  renderAll();
  void refreshSettings(false);
}

void main();
