import {
  createAdvancedSettingsSection,
  type AdvancedSettingsActions,
} from "./advanced_settings.ts";
import {
  CURATED_OLLAMA_MODEL_CATALOG,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  LIVE_PROVIDERS,
} from "./catalogs.ts";
import { createOllamaLimitsView } from "./codex_limits.ts";
import { createCodexSettingsCard } from "./codex_settings.ts";
import { createCustomEndpointsSection } from "./custom_endpoints.ts";
import { createIcon, el, svgEl, type TooltipController } from "./dom.ts";
import { createOllamaLocalSettingsCard } from "./ollama_local_settings.ts";
import {
  createOpenCodeGoCard,
  type OpenCodeGoCardController,
  type OpenCodeGoCardDeps,
} from "./opencode_go.ts";
import { createOpenRouterSettingsCard } from "./openrouter_settings.ts";
import { setLiveCustomEndpointsMeta } from "./pricing.ts";
import type { ProviderActionSet } from "./provider_actions.ts";
import {
  createApiKeySection,
  createModelChipStrip,
  type ModelChipItem,
} from "./provider_card.ts";
import {
  createProviderLogoSvg,
  type KnownProviderLogoId,
} from "./provider_logos.ts";
import {
  createSettingsMasterView,
  findPromotedDeepSeekEndpoint,
  type SettingsDetailRoute,
} from "./settings_master.ts";
import { isWriteInFlight } from "./state.ts";
import type { AppState } from "./types.ts";

export type { SettingsDetailRoute } from "./settings_master.ts";
export type SettingsViewActions = AdvancedSettingsActions;

export interface SettingsViewDeps {
  advanced: SettingsViewActions;
  providers: ProviderActionSet;
  openCodeGo: OpenCodeGoCardDeps;
  tooltip: TooltipController;
}

export interface SettingsViewController {
  root: HTMLElement;
  providerStack: HTMLElement;
  openCodeGo: OpenCodeGoCardController;
  update: (state: AppState) => void;
  navigate: (route: SettingsDetailRoute) => void;
  getActiveRoute: () => SettingsDetailRoute;
  popToMaster: () => void;
  handleEscape: () => boolean;
  clearKeyInputDom: () => void;
  focusKeyInput: () => void;
  clearCodexManualInputDom: () => void;
  clearOllamaKeyInputDom: () => void;
  focusOllamaKeyInput: () => void;
  clearOpenRouterKeyInputDom: () => void;
  focusOpenRouterKeyInput: () => void;
  closeOpenRouterTray: () => void;
  isOpenRouterTrayOpen: () => boolean;
  clearCustomEndpointKeyInputDom: () => void;
  hydrateCustomEndpoints: (state: AppState) => void;
  handleCustomEndpointsEscape: () => boolean;
  destroy: () => void;
}

const OLLAMA_KEY_PORTAL_URL = "https://ollama.com/settings/keys";
const OLLAMA_KEY_PORTAL_DISPLAY = "ollama.com/settings/keys";

function createBackChevronSvg(): SVGElement {
  const svg = svgEl("svg", {
    viewBox: "0 0 16 16",
    "aria-hidden": "true",
    focusable: "false",
  });
  svg.append(svgEl("path", { d: "M10 3.5 L5.5 8 L10 12.5" }));
  return svg;
}

export function createSettingsView(deps: SettingsViewDeps): SettingsViewController {
  const { advanced, providers, openCodeGo, tooltip } = deps;
  const root = el("div", "settings-panel");

  let activeRoute: SettingsDetailRoute = { kind: "master" };
  let latestState: AppState | null = null;
  let knownCustomIdsOnAdd = new Set<string>();
  let deepseekWasConfigured = false;
  let lastHeaderBrandSig = "";

  // Level 1: Master View
  const masterView = createSettingsMasterView({
    onNavigate: (route) => {
      navigate(route);
    },
    onToggleAutoCheckUpdates: (enabled) => {
      advanced.onToggleAutoCheckUpdates(enabled);
    },
  });

  // Level 2: Sticky Detail Header + Persistent Provider Stack
  const detailWrap = el("div", "settings-detail-wrap");
  detailWrap.hidden = true;

  const stickyHdr = el("div", "detail-sticky-hdr");
  const backBtn = el("button", "back-btn");
  backBtn.type = "button";
  backBtn.dataset.settingsBack = "true";
  backBtn.append(createBackChevronSvg(), el("span", null, "Settings"));
  backBtn.addEventListener("click", () => {
    popToMaster();
  });
  const hdrSep = el("span", "detail-hdr-sep");
  const hdrIconSlot = el("span", "detail-hdr-icon");
  const hdrTitleEl = el("h2", "detail-hdr-title", "");
  stickyHdr.append(backBtn, hdrSep, hdrIconSlot, hdrTitleEl);

  const providerStack = el("div", "provider-stack detail-body");

  // Provider 1: Google AI Studio (Gemini)
  const geminiProvider = LIVE_PROVIDERS[0];
  const geminiKeySection = createApiKeySection({
    provider: "gemini",
    title: geminiProvider.title,
    inputId: "gemini-api-key",
    inputLabel: "Google AI Studio API key",
    unconfiguredPlaceholder: "Paste Google AI Studio API key",
    replacePlaceholder: "Paste new key to replace",
    confirmClearPrompt: "Remove stored Google AI Studio key?",
    configuredFallbackText: "Configured",
    keyPortalUrl: geminiProvider.keyPortalUrl,
    keyPortalDisplay: geminiProvider.keyPortalDisplay,
    getKeyVisibility: "when-editing",
    feedbackTarget: "split-inline-and-line",
    ...providers.gemini,
  });
  const geminiChipItems: ReadonlyArray<ModelChipItem> = geminiProvider.models.map((model) => ({
    id: model.id,
    label: model.label,
    tooltip: { kind: "model", model },
  }));
  const geminiChipStrip = createModelChipStrip({
    ariaLabel: "Enabled Google AI Studio models",
    tooltip,
    initialCountText: `${DEFAULT_ENABLED_MODELS.length} enabled`,
    feedbackPlacement: "count",
    onToggleModel: providers.gemini.onToggleModel,
    onRestoreDefaultModels: providers.gemini.onRestoreDefaultModels,
  });
  geminiKeySection.root.append(geminiChipStrip.root);
  providerStack.append(geminiKeySection.root);

  // Provider 2: OpenAI Codex (ChatGPT OAuth)
  const codexCard = createCodexSettingsCard(providers.codex, tooltip);
  providerStack.append(codexCard.root);

  // Provider 3: Ollama Cloud + Local (unified inside "ollama" detail view)
  const ollamaKeySection = createApiKeySection({
    provider: "ollama",
    title: "Ollama Cloud",
    inputId: "ollama-api-key",
    inputLabel: "Ollama API key",
    unconfiguredPlaceholder: "Paste Ollama API key",
    replacePlaceholder: "Paste new key to replace",
    confirmClearPrompt: "Remove stored Ollama API key?",
    configuredFallbackText: "Configured",
    keyPortalUrl: OLLAMA_KEY_PORTAL_URL,
    keyPortalDisplay: OLLAMA_KEY_PORTAL_DISPLAY,
    getKeyVisibility: "when-editing",
    feedbackTarget: "split-inline-and-line",
    ...providers.ollama,
  });
  const ollamaChipItems: ReadonlyArray<ModelChipItem> = CURATED_OLLAMA_MODEL_CATALOG.map(
    (model) => ({
      id: model.id,
      label: model.label,
      tooltip: { kind: "model", model },
    }),
  );
  const ollamaChipStrip = createModelChipStrip({
    ariaLabel: "Enabled Ollama models",
    tooltip,
    initialCountText: `${DEFAULT_ENABLED_OLLAMA_MODELS.length} enabled`,
    feedbackPlacement: "count",
    onToggleModel: providers.ollama.onToggleModel,
    onRestoreDefaultModels: providers.ollama.onRestoreDefaultModels,
  });
  const ollamaLimitsView = createOllamaLimitsView();
  ollamaKeySection.root.append(ollamaChipStrip.root, ollamaLimitsView.root);
  providerStack.append(ollamaKeySection.root);

  const ollamaLocalCard = createOllamaLocalSettingsCard(providers.ollamaLocal, tooltip);
  providerStack.append(ollamaLocalCard.root);

  // Provider 4: OpenRouter
  const openRouterCard = createOpenRouterSettingsCard(providers.openrouter, tooltip);
  providerStack.append(openRouterCard.root);

  // Provider 5: OpenCode Go
  const openCodeGoCard = createOpenCodeGoCard(openCodeGo);
  providerStack.append(openCodeGoCard.root);

  // Provider 6: Custom OpenAI-compatible Endpoints
  const customEndpointsCard = createCustomEndpointsSection({
    callTool: openCodeGo.callTool,
    onOpenExternalUrl: openCodeGo.onOpenExternalUrl,
    tooltip,
    canCall: openCodeGo.canCall,
    onCatalogMutated: openCodeGo.onCatalogMutated,
    bumpSnapshotEpoch: openCodeGo.bumpSnapshotEpoch,
    onRequestRender: () => {
      if (latestState) {
        update(latestState);
      }
    },
  });
  providerStack.append(customEndpointsCard.root);

  // General & Advanced Detail
  const advSection = createAdvancedSettingsSection(advanced);
  advSection.setForceOpen(true);
  providerStack.append(advSection.root);

  detailWrap.append(stickyHdr, providerStack);
  root.append(masterView.root, detailWrap);

  const setHeaderBrand = (
    title: string,
    logoId: Exclude<KnownProviderLogoId, "antigravity"> | "gear",
    customHint?: string,
    baseUrl?: string,
  ): void => {
    hdrTitleEl.textContent = title;
    const sig = `${logoId}:${baseUrl ?? ""}:${customHint ?? ""}`;
    if (sig === lastHeaderBrandSig) return;
    lastHeaderBrandSig = sig;
    if (logoId === "gear") {
      hdrIconSlot.className = "detail-hdr-icon ic-gear";
      hdrIconSlot.replaceChildren(createIcon("gear"));
    } else {
      hdrIconSlot.className = "detail-hdr-icon";
      hdrIconSlot.replaceChildren(
        createProviderLogoSvg(logoId, { size: 13, baseUrl, customHint }),
      );
    }
  };

  const syncRouteDom = (state: AppState | null): void => {
    const isMaster = activeRoute.kind === "master";
    masterView.root.hidden = !isMaster;
    detailWrap.hidden = isMaster;
    root.classList.toggle("is-detail-mode", !isMaster);

    if (isMaster) {
      customEndpointsCard.setDetailFilter({ kind: "all" });
      return;
    }

    const kind = activeRoute.kind;
    const allCustom = state?.snapshot?.config.providers.custom_endpoints ?? [];
    const deepseekEp = kind === "deepseek" ? findPromotedDeepSeekEndpoint(allCustom) : null;
    const isSingleProvider =
      kind === "gemini" ||
      kind === "codex" ||
      kind === "openrouter" ||
      kind === "opencode-go" ||
      kind === "custom" ||
      kind === "custom-add" ||
      kind === "deepseek";
    providerStack.classList.toggle("is-single-provider-detail", isSingleProvider);

    geminiKeySection.root.hidden = kind !== "gemini";
    codexCard.root.hidden = kind !== "codex";
    ollamaKeySection.root.hidden = kind !== "ollama";
    ollamaLocalCard.root.hidden = kind !== "ollama";
    openRouterCard.root.hidden = kind !== "openrouter";
    openCodeGoCard.root.hidden = kind !== "opencode-go";
    customEndpointsCard.root.hidden =
      kind !== "custom" && kind !== "custom-add" && kind !== "deepseek";
    advSection.root.hidden = kind !== "advanced";

    const editingForm = state?.customEndpointForm?.mode === "edit" ? state.customEndpointForm : null;

    if (kind === "gemini") {
      setHeaderBrand("Google AI Studio", "gemini");
    } else if (kind === "codex") {
      setHeaderBrand("OpenAI Codex", "codex");
    } else if (kind === "ollama") {
      setHeaderBrand("Ollama", "ollama");
    } else if (kind === "openrouter") {
      setHeaderBrand("OpenRouter", "openrouter");
    } else if (kind === "opencode-go") {
      setHeaderBrand("OpenCode Go", "opencode-go");
    } else if (kind === "deepseek") {
      if (deepseekEp) {
        const isEditing = editingForm?.editingId === deepseekEp.id;
        setHeaderBrand(isEditing ? `Edit ${deepseekEp.name}` : "DeepSeek", "deepseek");
        customEndpointsCard.setDetailFilter({
          kind: "endpoint",
          id: deepseekEp.id,
          promotedPreset: "deepseek",
        });
      } else {
        setHeaderBrand("DeepSeek", "deepseek");
        customEndpointsCard.setDetailFilter({ kind: "form", promotedPreset: "deepseek" });
      }
    } else if (activeRoute.kind === "custom") {
      const targetId = activeRoute.id;
      const ep = state?.snapshot?.config.providers.custom_endpoints?.find(
        (e) => e.id === targetId,
      );
      const hint = ep ? `${ep.preset ?? ""} ${ep.name}`.trim() : "";
      const displayName = ep?.name ?? targetId;
      const isEditing = editingForm?.editingId === targetId;
      setHeaderBrand(
        isEditing ? `Edit ${displayName}` : displayName,
        "custom",
        hint,
        ep?.base_url,
      );
      customEndpointsCard.setDetailFilter({ kind: "endpoint", id: targetId });
    } else if (kind === "custom-add") {
      setHeaderBrand("Add custom endpoint", "custom");
      customEndpointsCard.setDetailFilter({ kind: "form", promotedPreset: null });
    } else if (kind === "advanced") {
      setHeaderBrand("Advanced", "gear");
    }
  };

  const navigate = (route: SettingsDetailRoute): void => {
    tooltip.hideNow();
    if (activeRoute.kind === "openrouter" && route.kind !== "openrouter") {
      openRouterCard.closeTray();
    }
    if (route.kind === "custom-add") {
      const existing = latestState?.snapshot?.config.providers.custom_endpoints ?? [];
      knownCustomIdsOnAdd = new Set(existing.map((e) => e.id));
      activeRoute = route;
      if (latestState && !latestState.customEndpointForm) {
        customEndpointsCard.actions.openAddForm(null);
      }
    } else if (route.kind === "deepseek") {
      const existing = latestState?.snapshot?.config.providers.custom_endpoints ?? [];
      const ep = findPromotedDeepSeekEndpoint(existing);
      deepseekWasConfigured = ep !== null;
      activeRoute = route;
      if (!ep && latestState && !latestState.customEndpointForm) {
        customEndpointsCard.actions.openAddForm("deepseek");
      }
    } else {
      activeRoute = route;
    }
    syncRouteDom(latestState);
    if (latestState) {
      update(latestState);
    }
    const scroller = root.closest(".pane-scroll");
    if (scroller) {
      scroller.scrollTop = 0;
    }
  };

  const popToMaster = (): void => {
    if (activeRoute.kind === "master") return;
    openRouterCard.closeTray();
    if (latestState?.customEndpointForm && !isWriteInFlight(latestState)) {
      customEndpointsCard.actions.cancelForm();
    }
    activeRoute = { kind: "master" };
    syncRouteDom(latestState);
    if (latestState) {
      update(latestState);
    }
    const scroller = root.closest(".pane-scroll");
    if (scroller) {
      scroller.scrollTop = 0;
    }
  };

  const handleAltBack = (event: KeyboardEvent): void => {
    if (root.hidden || activeRoute.kind === "master") return;
    if (event.altKey && event.key === "ArrowLeft" && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      popToMaster();
    }
  };
  if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
    document.addEventListener("keydown", handleAltBack);
  }

  const update = (state: AppState): void => {
    latestState = state;
    const snap = state.snapshot;
    const customEndpoints = snap?.config.providers.custom_endpoints ?? [];
    setLiveCustomEndpointsMeta(customEndpoints);

    // Reconcile dynamic custom endpoint & promoted DeepSeek routes
    if (activeRoute.kind === "custom") {
      const targetId = activeRoute.id;
      const stillExists = customEndpoints.some((e) => e.id === targetId);
      if (!stillExists) {
        activeRoute = { kind: "master" };
      }
    } else if (activeRoute.kind === "custom-add" && !state.customEndpointForm) {
      const newlyAdded = customEndpoints.find((e) => !knownCustomIdsOnAdd.has(e.id));
      if (newlyAdded) {
        const promoted = findPromotedDeepSeekEndpoint(customEndpoints);
        if (promoted && promoted.id === newlyAdded.id) {
          deepseekWasConfigured = true;
          activeRoute = { kind: "deepseek" };
        } else {
          activeRoute = { kind: "custom", id: newlyAdded.id };
        }
      } else {
        activeRoute = { kind: "master" };
      }
    } else if (activeRoute.kind === "deepseek") {
      const deepseekEp = findPromotedDeepSeekEndpoint(customEndpoints);
      if (deepseekEp) {
        deepseekWasConfigured = true;
      } else if (deepseekWasConfigured || !state.customEndpointForm) {
        deepseekWasConfigured = false;
        activeRoute = { kind: "master" };
      }
    }

    const canCall = state.connected && !state.standalone;
    const writeBusy = isWriteInFlight(state);

    masterView.update(state, writeBusy);
    syncRouteDom(state);

    const gemini = snap?.config.providers.gemini;
    const geminiConfigured = gemini?.api_key_configured === true;
    const geminiEnabledSet = new Set(gemini?.enabled_models ?? DEFAULT_ENABLED_MODELS);

    geminiKeySection.update({
      configured: geminiConfigured,
      apiKeyHint: gemini?.api_key_hint ?? null,
      keyEditOpen: state.geminiKeyEditOpen,
      clearConfirmOpen: state.clearConfirmOpen,
      canCall,
      writeBusy,
      saving: state.saving,
      testing: state.testing,
      clearing: state.clearing,
      draft: state.apiKeyDraft,
      feedback: state.keyFeedback,
    });
    geminiChipStrip.update({
      visible: geminiConfigured,
      items: geminiChipItems,
      enabledIds: geminiEnabledSet,
      canCall,
      writeBusy,
      feedback: state.modelFeedback,
    });

    const sidecarHealthy =
      state.sidecarStatus !== "session_expired" &&
      state.sidecarStatus !== "disconnected";

    codexCard.update(state, writeBusy);

    const ollama = snap?.config.providers.ollama;
    const ollamaConfigured = ollama?.api_key_configured === true;
    const ollamaEnabledSet = new Set(ollama?.enabled_models ?? DEFAULT_ENABLED_OLLAMA_MODELS);

    ollamaKeySection.update({
      configured: ollamaConfigured,
      apiKeyHint: ollama?.api_key_hint ?? null,
      keyEditOpen: state.ollamaKeyEditOpen,
      clearConfirmOpen: state.ollamaClearConfirmOpen,
      canCall,
      writeBusy,
      saving: state.ollamaSaving,
      testing: state.ollamaTesting,
      clearing: state.ollamaClearing,
      draft: state.ollamaApiKeyDraft,
      feedback: state.ollamaKeyFeedback,
    });
    ollamaChipStrip.update({
      visible: ollamaConfigured,
      items: ollamaChipItems,
      enabledIds: ollamaEnabledSet,
      canCall,
      writeBusy,
      feedback: state.ollamaModelFeedback,
    });

    ollamaLimitsView.update(
      ollamaConfigured && sidecarHealthy,
      snap?.ollama_balance,
    );

    openRouterCard.update(state, writeBusy);
    openCodeGoCard.update(isWriteInFlight(state, true));
    ollamaLocalCard.update(state, writeBusy);
    customEndpointsCard.update(state, writeBusy);
    advSection.update(state, writeBusy);
  };

  const handleEscape = (): boolean => {
    if (openRouterCard.isTrayOpen()) {
      openRouterCard.closeTray();
      return true;
    }
    if (customEndpointsCard.handleEscape()) {
      const customEndpoints = latestState?.snapshot?.config.providers.custom_endpoints ?? [];
      if (
        (activeRoute.kind === "custom-add" ||
          (activeRoute.kind === "deepseek" && !findPromotedDeepSeekEndpoint(customEndpoints))) &&
        !latestState?.customEndpointForm
      ) {
        popToMaster();
      }
      return true;
    }
    if (activeRoute.kind !== "master") {
      popToMaster();
      return true;
    }
    return false;
  };

  return {
    root,
    providerStack,
    openCodeGo: openCodeGoCard,
    update,
    navigate,
    getActiveRoute: () => activeRoute,
    popToMaster,
    handleEscape,
    clearKeyInputDom: () => geminiKeySection.clearKeyInputDom(),
    focusKeyInput: () => {
      if (activeRoute.kind !== "gemini") navigate({ kind: "gemini" });
      geminiKeySection.focusKeyInput();
    },
    clearCodexManualInputDom: () => codexCard.clearManualInputDom(),
    clearOllamaKeyInputDom: () => ollamaKeySection.clearKeyInputDom(),
    focusOllamaKeyInput: () => {
      if (activeRoute.kind !== "ollama") navigate({ kind: "ollama" });
      ollamaKeySection.focusKeyInput();
    },
    clearOpenRouterKeyInputDom: () => openRouterCard.clearKeyInputDom(),
    focusOpenRouterKeyInput: () => {
      if (activeRoute.kind !== "openrouter") navigate({ kind: "openrouter" });
      openRouterCard.focusKeyInput();
    },
    closeOpenRouterTray: () => openRouterCard.closeTray(),
    isOpenRouterTrayOpen: () => openRouterCard.isTrayOpen(),
    clearCustomEndpointKeyInputDom: () => customEndpointsCard.clearDraftKeyInputDom(),
    hydrateCustomEndpoints: (state) => {
      const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
      customEndpointsCard.hydrateEnabledEndpoints(endpoints);
    },
    handleCustomEndpointsEscape: () => customEndpointsCard.handleEscape(),
    destroy: () => {
      if (typeof document !== "undefined" && typeof document.removeEventListener === "function") {
        document.removeEventListener("keydown", handleAltBack);
      }
      geminiChipStrip.destroy();
      codexCard.destroy();
      ollamaChipStrip.destroy();
      ollamaLimitsView.destroy();
      openRouterCard.destroy();
      openCodeGoCard.destroy();
      ollamaLocalCard.destroy();
      customEndpointsCard.destroy();
    },
  };
}
