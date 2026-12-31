/// <reference path="./vite-env.d.ts" />
import { buildBannerNode, computeBannerSignature } from "./banners.ts";
import {
  destroyQuotaPopover,
  hideQuotaPopover,
  isQuotaPopoverOpenInside,
} from "./codex_limits.ts";
import {
  mountDevDebugFooterControl,
  type DevDebugFooterControl,
} from "./dev_debug/bridge.ts";
import {
  createBrandMarkSvg,
  createIcon,
  createThemeController,
  createToastController,
  createTooltipController,
  el,
  quitReopenSentence,
} from "./dom.ts";
import { createFooterController } from "./footer.ts";
import { createLifecycleController } from "./lifecycle.ts";
import { createMonitorController } from "./monitor.ts";
import {
  setLiveCustomEndpointsMeta,
  setLiveOllamaLocalNumCtxOverride,
} from "./pricing.ts";
import { createProviderActions } from "./provider_actions.ts";
import { createSettingsView } from "./settings.ts";
import {
  FEEDBACK_AUTO_DISMISS_MS,
  UNHEALTHY_BACKOFF_MS,
  chooseInitialTab,
  createCatalogRefreshReminder,
  createInitialAppState,
  isWriteInFlight,
  needsSettingsAttention,
  nextSidecarFailureState,
  nextTabForKey,
  reconcileCatalogRefreshReminder,
  shouldApplyRefresh,
  shouldInvalidateUsageOnSnapshot,
} from "./state.ts";
import {
  parseSettingsSnapshot,
  parseUpdateStatusSnapshot,
} from "./decoders.ts";
import type {
  AccountPlanChoice,
  ActiveTab,
  SaveSettingsArgs,
  SettingsSnapshot,
  UpdateStatusSnapshot,
} from "./types.ts";
import { parseUsageSummary } from "./usage_decoders.ts";
import {
  bootstrapBrowserAuth,
  callSidecarApi,
  callSidecarDynamic,
  detectSidecarContext,
  isBrowserAuthMode,
  isPluginHostProtocol,
  type AllowedSidecarTool,
  type SidecarApiOutcome,
  type SidecarToolArgsMap,
} from "./transport.ts";
import {
  buildUpdateHeaderRenderState,
  createUpdateHeaderController,
} from "./update_header.ts";
import { createUpgradePoller } from "./upgrade_poller.ts";
import { createUsageController } from "./usage.ts";
import { createUsageLoader } from "./usage_loader.ts";

type ToolOutcome<T> = SidecarApiOutcome<T>;

export interface MountAppOptions {
  root?: HTMLElement | null;
  devDebug?: boolean;
}

export interface MountedApp {
  destroy: () => void;
}

export function mountApp(options?: MountAppOptions): MountedApp | null {
  const root = options?.root === undefined ? document.getElementById("app") : options.root;
  if (!root) return null;

  const browserAuth = isBrowserAuthMode(document);
  const urlCtx = detectSidecarContext(window.location.search, window.location.protocol);
  let sidecarCtx = browserAuth ? null : urlCtx;
  const isPluginHost = isPluginHostProtocol(window.location.protocol);
  const devDebug =
    options?.devDebug ?? (typeof __AGY_DEV_DEBUG__ !== "undefined" && __AGY_DEV_DEBUG__);

  const state = createInitialAppState();
  if (browserAuth) {
    state.activeTab = "settings";
  }
  let lastBannerSig: string | null = null;
  let checkingUpdate = false;
  let optimisticUpdate: UpdateStatusSnapshot | null = null;
  let pendingHostRefresh = false;
  let initialOpenCodeGoTabEvaluated = false;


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

  root.replaceChildren(hdr, scroll);

  const tooltip = createTooltipController(root);
  const monitorCtrl = createMonitorController(monitorPanel, tooltip);
  const usageCtrl = createUsageController(usagePanel, tooltip);
  const usageLoader = createUsageLoader({
    state,
    usagePanel,
    isDestroyed: () => lifecycle.isDestroyed(),
    callGetUsage: (range) => callTool("get_usage", { range }, parseUsageSummary),
    renderActiveTab,
  });
  const hideTooltipOnViewportChange = (): void => {
    tooltip.hideNow();
  };
  scroll.addEventListener("scroll", hideTooltipOnViewportChange, { passive: true });
  if (typeof window.addEventListener === "function") {
    window.addEventListener("resize", hideTooltipOnViewportChange);
  }
  const providerActions = createProviderActions({
    state,
    isDestroyed: () => lifecycle.isDestroyed(),
    isPluginHost,
    callTool,
    applySnapshot,
    recordSidecarSuccess,
    recordSidecarFailure,
    markPollCompleted: () => lifecycle.markPollCompleted(),
    scheduleNextPoll: () => lifecycle.scheduleNextPoll(),
    updateSettingsViews,
    renderActiveTab,
    renderAll,
    showToast,
    clearKeyInputDom: (provider) => {
      if (provider === "gemini") settingsView.clearKeyInputDom();
      else if (provider === "ollama") settingsView.clearOllamaKeyInputDom();
      else if (provider === "openrouter") settingsView.clearOpenRouterKeyInputDom();
      else settingsView.clearCodexManualInputDom();
    },
    focusKeyInput: (provider) => {
      if (provider === "gemini") settingsView.focusKeyInput();
      else if (provider === "ollama") settingsView.focusOllamaKeyInput();
      else settingsView.focusOpenRouterKeyInput();
    },
  });
  const settingsView = createSettingsView({
    advanced: {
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
        updateSettingsViews();
      },
      onCancelDisableProxy: () => {
        state.disableProxyConfirmOpen = false;
        updateSettingsViews();
      },
      onDisableProxy: () => {
        void handleSetLauncherIntegration(false);
      },
      onEnableProxy: () => {
        void handleSetLauncherIntegration(true);
      },
    },
    providers: providerActions,
    openCodeGo: {
      callTool: (name, args, parser) => callTool(name, args, parser),
      onOpenExternalUrl: (url, displayUrl) => {
        void providerActions.openExternalUrl(url, displayUrl);
      },
      tooltip,
      canCall: () => state.connected && !state.standalone && state.sidecarStatus !== "session_expired",
      onCatalogMutated: (lsCacheWarmed) => {
        if (lifecycle.isDestroyed()) return;
        state.catalogRefreshReminder = {
          baselineCatalogRefreshAtMs: state.snapshot?.last_catalog_refresh_at_ms ?? null,
          changedAtMs: Date.now(),
          lsCacheWarmed,
        };
        renderBanner();
      },
      isExternalWriteBusy: () => isWriteInFlight(state, true),
      onBusyChange: (busy) => {
        if (lifecycle.isDestroyed()) return;
        state.opencodeGoBusy = busy;
        renderBanner();
        settingsView.update(state);
      },
      bumpSnapshotEpoch: () => {
        state.snapshotEpoch += 1;
      },
      onStatusChange: (configured, hasEnabledModels) => {
        if (lifecycle.isDestroyed()) return;
        state.openCodeGoConfigured = configured;
        state.openCodeGoEnabled = configured && hasEnabledModels;
        if (!configured) {
          state.openCodeGoUsage = null;
          state.openCodeGoUsageError = null;
          state.openCodeGoUsageLoading = false;
        }
        if (!initialOpenCodeGoTabEvaluated) {
          initialOpenCodeGoTabEvaluated = true;
          if (
            configured &&
            !state.tabPinnedByUser &&
            state.activeTab === "settings" &&
            state.snapshot &&
            chooseInitialTab(state.snapshot, true) === "monitor"
          ) {
            selectTab("monitor", false);
            return;
          }
        }
        renderHeader();
        renderBanner();
        if (state.activeTab === "monitor" || state.activeTab === "usage") {
          renderActiveTab();
        }
      },
      onUsageChange: (usage, error, loading) => {
        if (lifecycle.isDestroyed()) return;
        state.openCodeGoUsage = usage;
        state.openCodeGoUsageError = error;
        state.openCodeGoUsageLoading = loading;
        if (state.activeTab === "monitor" || state.activeTab === "settings") {
          renderActiveTab();
        }
      },
    },
    tooltip,
  });
  function updateSettingsViews(): void {
    settingsView.update(state);
  }
  settingsView.root.id = "panel-settings";
  settingsView.root.setAttribute("role", "tabpanel");
  settingsView.root.setAttribute("aria-labelledby", "tab-settings");

  contentWrap.append(bannerSlot, monitorPanel, usagePanel, settingsView.root);
  scroll.append(contentWrap);

  const footerCtrl = createFooterController(root, {
    onOpenExternalUrl: (url, displayUrl) => {
      void providerActions.openExternalUrl(url, displayUrl);
    },
  });
  const devDebugCtrl: DevDebugFooterControl | null = devDebug
    ? mountDevDebugFooterControl({
        footer: footerCtrl.footer,
        insertBefore: footerCtrl.ramEl,
        tooltip,
        callTool: callDynamicTool,
        isSidecarInteractive: () =>
          state.connected &&
          !state.standalone &&
          state.sidecarStatus !== "session_expired" &&
          state.sidecarStatus !== "disconnected",
        onToast: showToast,
      })
    : null;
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
      void providerActions.openExternalUrl(url, displayUrl);
    },
    onToast: showToast,
  });
  const upgradePoller = createUpgradePoller({
    pollUpdateStatus: () => callTool("get_update_status", {}, parseUpdateStatusSnapshot),
    getPlatform: () => state.snapshot?.platform ?? "macos",
    getHostSurface: () => state.snapshot?.host_surface ?? "desktop_sidecar",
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
    !browserAuth && typeof window.matchMedia === "function" ? (q) => window.matchMedia(q) : null,
  );
  if (urlCtx?.initialTheme) {
    themeCtrl.applyHostTheme(urlCtx.initialTheme);
  }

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
      needsSettingsAttention(state.snapshot, state.openCodeGoConfigured === true) &&
      state.activeTab !== "settings"
    );
  }

  function renderBanner(): void {
    const nowMs = Date.now();
    const sig = computeBannerSignature(state, nowMs, browserAuth);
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
      browserAuth,
    );
    if (node) {
      bannerSlot.replaceChildren(node);
    } else {
      bannerSlot.replaceChildren();
    }
  }

  function renderActiveTab(immediate = false): void {
    monitorPanel.hidden = state.activeTab !== "monitor";
    usagePanel.hidden = state.activeTab !== "usage";
    settingsView.root.hidden = state.activeTab !== "settings";

    if (state.activeTab === "monitor") {
      monitorCtrl.update(state, sidecarCtx?.conversationId != null);
    } else if (state.activeTab === "usage") {
      usageCtrl.update(state, usageLoader.actions, immediate);
    } else {
      updateSettingsViews();
    }
  }

  function renderAll(): void {
    renderHeader();
    renderBanner();
    renderActiveTab();
    footerCtrl.update(state);
    devDebugCtrl?.syncInteractive();
  }

  function selectTab(tab: ActiveTab, fromUser: boolean): void {
    if (fromUser) {
      state.tabPinnedByUser = true;
    }
    if (state.activeTab === tab) {
      if (fromUser && tab === "settings") {
        settingsView.popToMaster();
      }
    } else {
      if (state.activeTab === "monitor") {
        monitorCtrl.clearPending();
      } else if (state.activeTab === "usage") {
        usageLoader.clearRefreshDim();
        usageCtrl.clearPending();
      } else if (state.activeTab === "settings") {
        settingsView.closeOpenRouterTray();
      }
      tooltip.hideNow();
      hideQuotaPopover();
      state.activeTab = tab;
      scroll.scrollTop = 0;
    }
    if (tab === "usage") {
      usageLoader.applyCachedIfValid();
    }
    renderAll();
    if (
      (tab === "settings" ||
        (tab === "monitor" && state.openCodeGoConfigured === true && state.openCodeGoEnabled === true)) &&
      state.connected &&
      !state.standalone
    ) {
      void settingsView.openCodeGo.refreshUsage();
    }
    if (tab === "usage" && state.connected && !state.standalone) {
      const silent =
        state.usageSummary !== null && state.usageSummary.range === state.usageRange;
      void usageLoader.load(state.usageRange, silent);
    }
  }

  function applySnapshot(snap: SettingsSnapshot): void {
    const prevSnap = state.snapshot;
    if (shouldInvalidateUsageOnSnapshot(prevSnap, snap)) {
      usageLoader.markCacheStale();
    }
    const wasGeminiConfigured =
      prevSnap?.config.providers.gemini.api_key_configured === true;
    const wasOllamaConfigured =
      prevSnap?.config.providers.ollama.api_key_configured === true;
    const wasCodexAuthed = prevSnap?.config.providers.codex.authenticated === true;
    const wasCodexPending =
      prevSnap?.codex_login_pending === true || state.codexAuthorizeUrl !== null;
    const wasOpenRouterConfigured =
      prevSnap?.config.providers.openrouter.api_key_configured === true;
    const wasOllamaLocalEnabled =
      prevSnap?.config.providers.ollama_local?.enabled === true;

    state.snapshot = snap;
    state.loadError = null;
    if (!snap.config.providers.gemini.api_key_configured) {
      state.geminiKeyEditOpen = false;
      if (wasGeminiConfigured) {
        state.apiKeyDraft = "";
        settingsView.clearKeyInputDom();
      }
    }
    if (!snap.config.providers.ollama.api_key_configured) {
      state.ollamaKeyEditOpen = false;
      state.ollamaClearConfirmOpen = false;
      if (wasOllamaConfigured) {
        state.ollamaApiKeyDraft = "";
        settingsView.clearOllamaKeyInputDom();
      }
    }
    const isOpenRouterConfigured = snap.config.providers.openrouter.api_key_configured === true;
    if (!isOpenRouterConfigured) {
      state.openrouterKeyEditOpen = false;
      state.openrouterClearConfirmOpen = false;
      if (wasOpenRouterConfigured) {
        state.openrouterApiKeyDraft = "";
        settingsView.clearOpenRouterKeyInputDom();
      }
    }
    const isOllamaLocalEnabled = snap.config.providers.ollama_local?.enabled === true;
    setLiveOllamaLocalNumCtxOverride(snap.config.providers.ollama_local?.num_ctx ?? null);
    const customEndpoints = snap.config.providers.custom_endpoints ?? [];
    setLiveCustomEndpointsMeta(customEndpoints);
    if (
      state.customEndpointForm?.mode === "edit" &&
      state.customEndpointForm.editingId &&
      !customEndpoints.some((ep) => ep.id === state.customEndpointForm?.editingId)
    ) {
      // C3: wipe secret draft and close edit form if endpoint was removed externally.
      state.customEndpointForm.apiKey = "";
      state.customEndpointForm = null;
      settingsView.clearCustomEndpointKeyInputDom();
    }
    if (!isOllamaLocalEnabled) {
      state.ollamaLocalCatalogError = null;
      state.ollamaLocalReachable = null;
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

    if (!snap.config.providers.codex.authenticated) {
      state.codexCompactionFeedback = null;
    }
    if (!snap.codex_login_pending) {
      if (state.codexAuthorizeUrl !== null) {
        state.codexAuthorizeUrl = null;
        state.codexManualFallbackOpen = false;
        state.codexManualInputDraft = "";
        settingsView.clearCodexManualInputDom();
      }
      if (!wasCodexAuthed && snap.config.providers.codex.authenticated && wasCodexPending) {
        providerActions.setCodexFeedback({ tone: "ok", text: "Signed in" }, FEEDBACK_AUTO_DISMISS_MS);
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          prevSnap,
          snap,
          Date.now(),
        );
      }
    }

    if (!state.initialTabApplied && !state.tabPinnedByUser) {
      state.activeTab = chooseInitialTab(snap, state.openCodeGoConfigured === true);
      state.initialTabApplied = true;
    }

    if (snap.update !== undefined && snap.update !== null) {
      if (
        !(
          optimisticUpdate?.state === "failed" &&
          snap.update.state === "available"
        )
      ) {
        optimisticUpdate = null;
      }
    }
    if (prevSnap === null && state.connected && !state.standalone) {
      void settingsView.openCodeGo.refresh();
    } else if (
      state.activeTab === "monitor" &&
      state.openCodeGoConfigured === true &&
      state.openCodeGoEnabled === true &&
      state.connected &&
      !state.standalone
    ) {
      void settingsView.openCodeGo.refreshUsage();
    }
    upgradePoller.syncSettingsSnapshot(snap);

    renderAll();

    // Lazy polling hygiene: fetch OpenRouter catalog & key status ONLY when transitioning
    // into configured state — never on every 10s get_settings background poll.
    if (!wasOpenRouterConfigured && isOpenRouterConfigured && state.connected && !state.standalone) {
      void providerActions.loadOpenRouterCatalog(false);
      void providerActions.loadOpenRouterKeyStatus(false);
    }
    if (!wasOllamaLocalEnabled && isOllamaLocalEnabled && state.connected && !state.standalone) {
      void providerActions.loadOllamaLocalModels(false);
    }
    if (
      customEndpoints.some((ep) => ep.enabled) &&
      state.connected &&
      !state.standalone &&
      state.sidecarStatus !== "session_expired"
    ) {
      settingsView.hydrateCustomEndpoints(state);
    }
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
      lifecycle.clearPollTimer();
      usageLoader.clearRefreshDim();
      usageLoader.invalidateCache();
      upgradePoller.destroy();
    }
  }

  function applyUpdateStatus(status: UpdateStatusSnapshot): void {
    state.snapshotEpoch += 1;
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
    if (lifecycle.isDestroyed()) return;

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
    if (lifecycle.isDestroyed()) return;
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
  async function callDynamicTool(
    name: string,
    args: unknown,
  ): Promise<ToolOutcome<unknown>> {
    if (!sidecarCtx) {
      return { ok: false, error: "Sidecar Web UI transport unavailable." };
    }
    const outcome = await callSidecarDynamic(sidecarCtx, name, args, (raw) => raw);
    if (lifecycle.isDestroyed()) return outcome;
    if (!outcome.ok && outcome.status === 401) {
      recordSidecarFailure(outcome);
      renderAll();
    }
    return outcome;
  }

  async function callTool<K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ): Promise<ToolOutcome<T>> {
    if (!sidecarCtx) {
      return { ok: false, error: "Sidecar Web UI transport unavailable." };
    }
    const outcome = await callSidecarApi(sidecarCtx, name, args, parser);
    if (lifecycle.isDestroyed()) return outcome;
    if (!outcome.ok && outcome.status === 401) {
      recordSidecarFailure(outcome);
      renderAll();
    }
    return outcome;
  }

  async function refreshSettings(
    isBackgroundPoll: boolean,
    wakeOpts?: { wake?: boolean; online?: boolean },
  ): Promise<void> {
    if (!state.connected || state.standalone || state.refreshing) return;
    if (isBackgroundPoll && state.sidecarStatus === "session_expired") return;
    if (isBackgroundPoll && isWriteInFlight(state)) return;

    const epoch = state.snapshotEpoch;
    state.refreshing = true;
    if (!isBackgroundPoll) {
      renderBanner();
      updateSettingsViews();
    }

    const args: SidecarToolArgsMap["get_settings"] = {};
    if (wakeOpts?.wake) {
      args.wake = true;
    }
    if (wakeOpts?.online) {
      args.online = true;
    }

    const outcome = await callTool("get_settings", args, parseSettingsSnapshot);
    state.refreshing = false;
    if (lifecycle.isDestroyed()) return;
    lifecycle.markPollCompleted();

    if (shouldApplyRefresh(epoch, state.snapshotEpoch, isWriteInFlight(state))) {
      if (outcome.ok) {
        recordSidecarSuccess();
        applySnapshot(outcome.data);
        if (state.activeTab === "usage" && !state.usageLoading) {
          void usageLoader.load(state.usageRange, true);
        }
      } else {
        recordSidecarFailure(outcome);
        state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
        if (!state.snapshot) {
          state.loadError = outcome.error;
        }
        renderAll();
      }
    }

    if (
      pendingHostRefresh &&
      !lifecycle.isDestroyed() &&
      state.connected &&
      !state.standalone &&
      state.sidecarStatus !== "session_expired"
    ) {
      pendingHostRefresh = false;
      void refreshSettings(false);
      return;
    }

    if (!lifecycle.isDestroyed() && state.sidecarStatus !== "session_expired") {
      lifecycle.scheduleNextPoll();
    }
  }

  async function handleSelectAccountPlan(plan: AccountPlanChoice): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.saving = true;
    state.advFeedback = null;
    updateSettingsViews();

    const args: SaveSettingsArgs = { account_plan: plan };
    const outcome = await callTool(
      "save_settings",
      args,
      parseSettingsSnapshot,
    );
    state.saving = false;
    if (lifecycle.isDestroyed()) return;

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
      isWriteInFlight(state) ||
      state.sidecarStatus === "session_expired"
    ) {
      return;
    }
    state.snapshotEpoch += 1;
    state.saving = true;
    state.advFeedback = null;
    updateSettingsViews();

    const args: SaveSettingsArgs = { check_for_updates: enabled };
    const outcome = await callTool(
      "save_settings",
      args,
      parseSettingsSnapshot,
    );
    state.saving = false;
    if (lifecycle.isDestroyed()) return;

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
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.updatingIntegration = true;
    state.advFeedback = null;
    renderBanner();
    updateSettingsViews();

    const outcome = await callTool(
      "set_launcher_integration",
      { enabled },
      parseSettingsSnapshot,
    );
    state.updatingIntegration = false;
    if (lifecycle.isDestroyed()) return;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      state.disableProxyConfirmOpen = false;
      const platform = outcome.data.platform;
      const reopen = quitReopenSentence(platform, outcome.data.host_surface ?? "desktop_sidecar");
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
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.reopenBusy = true;
    renderBanner();
    updateSettingsViews();

    const outcome = await callTool(tool, {}, parseSettingsSnapshot);
    state.reopenBusy = false;
    if (lifecycle.isDestroyed()) return;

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
   * VISIBILITY-AWARE BACKGROUND POLLING & LIFECYCLE CONTROLLER
   * ========================================================================= */
  const lifecycle = createLifecycleController({
    state,
    enableHostMessages: sidecarCtx !== null,
    onRefresh: (isBackgroundPoll, wakeOpts) => {
      void refreshSettings(isBackgroundPoll, wakeOpts);
    },
    onWake: () => {
      upgradePoller.onWake();
    },
    onPageHide: () => {
      usageLoader.clearRefreshDim();
      tooltip.hideNow();
    },
    onDestroy: () => {
      pendingHostRefresh = false;
      usageLoader.destroy();
      upgradePoller.destroy();
      providerActions.clearTimers();
      scroll.removeEventListener("scroll", hideTooltipOnViewportChange);
      if (typeof window.removeEventListener === "function") {
        window.removeEventListener("resize", hideTooltipOnViewportChange);
      }
      settingsView.destroy();
      toastCtrl.destroy();
      themeCtrl.destroy();
      monitorCtrl.destroy();
      usageCtrl.destroy();
      tooltip.destroy();
      destroyQuotaPopover();
      updateHeaderCtrl.destroy();
      devDebugCtrl?.destroy();
      footerCtrl.destroy();
    },
    onEscapeKey: () => {
      let consumed = false;
      if (tooltip.isOpenInside(root)) {
        tooltip.hideNow();
        consumed = true;
      }
      if (isQuotaPopoverOpenInside(root)) {
        hideQuotaPopover();
        consumed = true;
      }
      if (updateHeaderCtrl.isAnyPopoverOpen()) {
        updateHeaderCtrl.closePopovers();
        consumed = true;
      }
      if (footerCtrl.isPopoverOpen()) {
        footerCtrl.closePopover();
        consumed = true;
      }
      if (settingsView.isOpenRouterTrayOpen()) {
        settingsView.closeOpenRouterTray();
        consumed = true;
      }
      if (consumed) return;
      if (state.activeTab === "settings") {
        settingsView.handleEscape();
      } else {
        settingsView.handleCustomEndpointsEscape();
      }
    },
    onHostTheme: (theme) => {
      themeCtrl.applyHostTheme(theme);
    },
    onHostRefresh: () => {
      usageLoader.invalidateCache();
      void devDebugCtrl?.refresh();
      if (state.refreshing) {
        pendingHostRefresh = true;
        return;
      }
      void refreshSettings(false);
    },
  });

  /* =========================================================================
   * CONNECT TO SIDECAR WEB UI HOST
   * ========================================================================= */
  if (browserAuth) {
    state.connected = false;
    state.standalone = false;
    renderAll();
    void (async () => {
      const auth = await bootstrapBrowserAuth();
      if (lifecycle.isDestroyed()) return;
      if (auth.ok) {
        sidecarCtx = {
          token: auth.token,
          conversationId: null,
          initialTheme: urlCtx?.initialTheme ?? null,
        };
        state.connected = true;
        state.sidecarStatus = "connected";
        renderAll();
        void refreshSettings(false);
        void devDebugCtrl?.refresh();
      } else {
        state.connected = false;
        state.standalone = false;
        state.sidecarStatus = "session_expired";
        state.loadError = auth.error;
        renderAll();
      }
    })();
  } else if (!sidecarCtx) {
    state.connected = false;
    state.standalone = true;
    renderAll();
  } else {
    state.connected = true;
    state.standalone = false;
    renderAll();
    void refreshSettings(false);
    void devDebugCtrl?.refresh();
  }

  return {
    destroy: () => {
      lifecycle.destroy();
    },
  };
}
