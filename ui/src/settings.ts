import {
  createAdvancedSettingsSection,
  type AdvancedSettingsActions,
} from "./advanced_settings.ts";
import { createAntigravityCard } from "./antigravity_quota.ts";
import {
  CURATED_OLLAMA_MODEL_CATALOG,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  LIVE_PROVIDERS,
} from "./catalogs.ts";
import { createOllamaLimitsView } from "./codex_limits.ts";
import { createCodexSettingsCard } from "./codex_settings.ts";
import { createCustomEndpointsSection } from "./custom_endpoints.ts";
import { el, type TooltipController } from "./dom.ts";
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
import { isWriteInFlight } from "./state.ts";
import type { AppState } from "./types.ts";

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
  clearKeyInputDom: () => void;
  focusKeyInput: () => void;
  clearCodexManualInputDom: () => void;
  clearOllamaKeyInputDom: () => void;
  focusOllamaKeyInput: () => void;
  clearOpenRouterKeyInputDom: () => void;
  focusOpenRouterKeyInput: () => void;
  closeOpenRouterTray: () => void;
  clearCustomEndpointKeyInputDom: () => void;
  hydrateCustomEndpoints: (state: AppState) => void;
  handleCustomEndpointsEscape: () => boolean;
  destroy: () => void;
}

const OLLAMA_KEY_PORTAL_URL = "https://ollama.com/settings/keys";
const OLLAMA_KEY_PORTAL_DISPLAY = "ollama.com/settings/keys";

export function createSettingsView(deps: SettingsViewDeps): SettingsViewController {
  const { advanced, providers, openCodeGo, tooltip } = deps;
  const root = el("div", "settings-panel");

  // Section A: Model providers
  root.append(el("h2", "sec-kicker", "Model providers"));
  const providerStack = el("div", "provider-stack");

  const antigravityCard = createAntigravityCard();
  providerStack.append(antigravityCard.root);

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

  // Provider 3: Ollama Cloud
  const ollamaKeySection = createApiKeySection({
    provider: "ollama",
    title: "Ollama",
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

  // Provider 4: OpenRouter
  const openRouterCard = createOpenRouterSettingsCard(providers.openrouter, tooltip);
  providerStack.append(openRouterCard.root);

  // Provider 5: OpenCode Go
  const openCodeGoCard = createOpenCodeGoCard(openCodeGo);
  providerStack.append(openCodeGoCard.root);

  // Provider 6: Ollama Local
  const ollamaLocalCard = createOllamaLocalSettingsCard(providers.ollamaLocal, tooltip);
  providerStack.append(ollamaLocalCard.root);

  let latestState: AppState | null = null;
  // Provider 7: Custom OpenAI-compatible Endpoints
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

  root.append(providerStack);

  // Section B: Collapsed Advanced Disclosure
  const advSection = createAdvancedSettingsSection(advanced);
  root.append(advSection.root);

  const update = (state: AppState): void => {
    latestState = state;
    const snap = state.snapshot;
    setLiveCustomEndpointsMeta(snap?.config.providers.custom_endpoints ?? []);
    const canCall = state.connected && !state.standalone;
    const writeBusy = isWriteInFlight(state);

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
    antigravityCard.update(
      snap?.antigravity_subscription,
      sidecarHealthy ? snap?.antigravity_subscription_state : null,
    );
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
      ollamaConfigured &&
        state.sidecarStatus !== "session_expired" &&
        state.sidecarStatus !== "disconnected",
      snap?.ollama_balance,
    );

    openRouterCard.update(state, writeBusy);
    openCodeGoCard.update(isWriteInFlight(state, true));
    ollamaLocalCard.update(state, writeBusy);
    customEndpointsCard.update(state, writeBusy);
    advSection.update(state, writeBusy);
  };

  return {
    root,
    providerStack,
    openCodeGo: openCodeGoCard,
    update,
    clearKeyInputDom: () => geminiKeySection.clearKeyInputDom(),
    focusKeyInput: () => geminiKeySection.focusKeyInput(),
    clearCodexManualInputDom: () => codexCard.clearManualInputDom(),
    clearOllamaKeyInputDom: () => ollamaKeySection.clearKeyInputDom(),
    focusOllamaKeyInput: () => ollamaKeySection.focusKeyInput(),
    clearOpenRouterKeyInputDom: () => openRouterCard.clearKeyInputDom(),
    focusOpenRouterKeyInput: () => openRouterCard.focusKeyInput(),
    closeOpenRouterTray: () => openRouterCard.closeTray(),
    clearCustomEndpointKeyInputDom: () => customEndpointsCard.clearDraftKeyInputDom(),
    hydrateCustomEndpoints: (state) => {
      const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
      customEndpointsCard.hydrateEnabledEndpoints(endpoints);
    },
    handleCustomEndpointsEscape: () => customEndpointsCard.handleEscape(),
    destroy: () => {
      antigravityCard.destroy();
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
