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
import {
  createCodexSettingsCard,
  type CodexSettingsActions,
} from "./codex_settings.ts";
import { createIcon, el, type TooltipController } from "./dom.ts";
import {
  createOpenRouterSettingsCard,
  type OpenRouterSettingsActions,
} from "./openrouter_settings.ts";
import { isWriteInFlight } from "./state.ts";
import type { AppState, CuratedModelInfo } from "./types.ts";

export interface SettingsViewActions
  extends OpenRouterSettingsActions,
    CodexSettingsActions,
    AdvancedSettingsActions {
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onDraftChange: (draft: string) => void;
  onOpenGeminiKeyEdit: () => void;
  onCancelGeminiKeyEdit: () => void;
  onSaveKey: () => void;
  onTestConnection: () => void;
  onToggleClearConfirm: () => void;
  onCancelClear: () => void;
  onClearKey: () => void;
  onToggleModel: (modelId: string) => void;
  onRestoreDefaultModels: () => void;
  onOllamaDraftChange: (draft: string) => void;
  onOpenOllamaKeyEdit: () => void;
  onCancelOllamaKeyEdit: () => void;
  onSaveOllamaKey: () => void;
  onTestOllamaConnection: () => void;
  onToggleOllamaClearConfirm: () => void;
  onCancelOllamaClear: () => void;
  onClearOllamaKey: () => void;
  onToggleOllamaModel: (modelId: string) => void;
  onRestoreDefaultOllamaModels: () => void;
}

export interface SettingsViewController {
  root: HTMLElement;
  providerStack: HTMLElement;
  update: (state: AppState) => void;
  clearKeyInputDom: () => void;
  focusKeyInput: () => void;
  clearCodexManualInputDom: () => void;
  clearOllamaKeyInputDom: () => void;
  focusOllamaKeyInput: () => void;
  clearOpenRouterKeyInputDom: () => void;
  focusOpenRouterKeyInput: () => void;
  closeOpenRouterTray: () => void;
  destroy: () => void;
}

export function createSettingsView(
  actions: SettingsViewActions,
  tooltip: TooltipController,
): SettingsViewController {
  const root = el("div", "settings-panel");

  // Section A: Model providers
  root.append(el("h2", "sec-kicker", "Model providers"));
  const providerStack = el("div", "provider-stack");
  const antigravityCard = createAntigravityCard();
  providerStack.append(antigravityCard.root);

  // Render live providers from typed registry (Google AI Studio today)
  const geminiProvider = LIVE_PROVIDERS[0];

  const card = el("section", "card prov-card");
  card.setAttribute("data-provider", "gemini");

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  provId.append(el("h3", "prov-title", geminiProvider.title));

  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot ok");
  const statusText = el("span", null, "Not set");
  statusTag.append(statusDot, statusText);
  const keyInlineFeedbackEl = el("span", "prov-inline-status");
  keyInlineFeedbackEl.setAttribute("role", "status");
  keyInlineFeedbackEl.hidden = true;
  provId.append(statusTag, keyInlineFeedbackEl);

  const geminiActions = el("div", "prov-actions");
  const getKeyBtn = el("button", "lnk", "Get API key \u2197");
  getKeyBtn.type = "button";
  getKeyBtn.title = geminiProvider.keyPortalUrl;
  getKeyBtn.addEventListener("click", () => {
    actions.onOpenExternalUrl(
      geminiProvider.keyPortalUrl,
      geminiProvider.keyPortalDisplay,
    );
  });

  const testBtn = el("button", "btn btn-sm", "Test");
  testBtn.type = "button";
  testBtn.hidden = true;
  testBtn.disabled = true;

  const replaceBtn = el("button", "lnk", "Replace");
  replaceBtn.type = "button";
  replaceBtn.hidden = true;

  const clearBtn = el("button", "lnk-danger", "Clear");
  clearBtn.type = "button";
  clearBtn.hidden = true;

  geminiActions.append(getKeyBtn, testBtn, replaceBtn, clearBtn);
  hdr.append(provId, geminiActions);
  card.append(hdr);

  // Compact write-only API key row (shown when unconfigured or when Replace is open)
  const keyRow = el("div", "key-row");
  const keyLabel = el("label", "visually-hidden", "Google AI Studio API key");
  keyLabel.setAttribute("for", "gemini-api-key");
  const keyInput = el("input", "inp mono");
  keyInput.id = "gemini-api-key";
  keyInput.type = "password";
  keyInput.autocomplete = "off";
  keyInput.spellcheck = false;
  keyInput.placeholder = "Paste Google AI Studio API key";

  const keyActRow = el("div", "act-row key-act-row");
  const saveBtn = el("button", "btn btn-primary btn-sm", "Save");
  saveBtn.type = "button";
  saveBtn.disabled = true;

  const cancelKeyEditBtn = el("button", "btn btn-sm", "Cancel");
  cancelKeyEditBtn.type = "button";
  cancelKeyEditBtn.hidden = true;

  keyInput.addEventListener("input", () => {
    actions.onDraftChange(keyInput.value);
  });
  keyInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!saveBtn.disabled) {
        actions.onSaveKey();
      }
    } else if (event.key === "Escape" && !cancelKeyEditBtn.hidden) {
      event.preventDefault();
      event.stopPropagation();
      actions.onCancelGeminiKeyEdit();
    }
  });
  saveBtn.addEventListener("click", () => actions.onSaveKey());
  cancelKeyEditBtn.addEventListener("click", () => actions.onCancelGeminiKeyEdit());
  testBtn.addEventListener("click", () => actions.onTestConnection());
  replaceBtn.addEventListener("click", () => actions.onOpenGeminiKeyEdit());
  clearBtn.addEventListener("click", () => actions.onToggleClearConfirm());

  keyActRow.append(saveBtn, cancelKeyEditBtn);
  keyRow.append(keyLabel, keyInput, keyActRow);
  card.append(keyRow);

  // Inline 2-click Clear confirm row
  const clearConfirmRow = el("div", "confirm-row");
  clearConfirmRow.hidden = true;
  clearConfirmRow.append(el("span", null, "Remove stored Google AI Studio key?"));
  const confirmClearBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm clear");
  confirmClearBtn.type = "button";
  confirmClearBtn.addEventListener("click", () => actions.onClearKey());
  const cancelClearBtn = el("button", "btn btn-sm", "Cancel");
  cancelClearBtn.type = "button";
  cancelClearBtn.addEventListener("click", () => actions.onCancelClear());
  clearConfirmRow.append(confirmClearBtn, cancelClearBtn);
  card.append(clearConfirmRow);

  // Key feedback status line
  const keyFeedbackEl = el("div", "status-line");
  keyFeedbackEl.setAttribute("role", "status");
  keyFeedbackEl.hidden = true;
  card.append(keyFeedbackEl);

  // Divider + Multi-select Enabled models
  const modSec = el("div", "divider");
  const mh = el("div", "sec-h");
  mh.append(el("h4", "sec-t", "Enabled models"));
  const modelCountEl = el("span", "sec-right sec-count num", `${DEFAULT_ENABLED_MODELS.length} enabled`);
  modelCountEl.setAttribute("role", "status");
  mh.append(modelCountEl);
  modSec.append(mh);

  const chipStrip = el("div", "chip-strip");
  chipStrip.setAttribute("role", "group");
  chipStrip.setAttribute("aria-label", "Enabled Google AI Studio models");

  const chipMap = new Map<string, { btn: HTMLButtonElement; info: CuratedModelInfo }>();
  for (const model of geminiProvider.models) {
    const chip = el("button", "m-chip");
    chip.type = "button";
    chip.setAttribute("role", "checkbox");
    chip.setAttribute("aria-checked", String(model.defaultOn));

    const chk = el("span", "chk");
    chk.append(createIcon("check"));
    chip.append(chk, el("span", null, model.label));

    chip.addEventListener("mouseenter", () => tooltip.show(chip, model));
    chip.addEventListener("mouseleave", () => tooltip.scheduleHide());
    chip.addEventListener("focus", () => tooltip.show(chip, model));
    chip.addEventListener("blur", () => tooltip.hideNow());
    chip.addEventListener("click", () => {
      tooltip.hideNow();
      actions.onToggleModel(model.id);
    });

    chipMap.set(model.id, { btn: chip, info: model });
    chipStrip.append(chip);
  }
  modSec.append(chipStrip);

  // 0-models inline notice + Restore defaults
  const zeroModelsBox = el("div", "zero-models-note");
  zeroModelsBox.hidden = true;
  zeroModelsBox.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const restoreDefaultsBtn = el("button", "lnk", "Restore defaults");
  restoreDefaultsBtn.type = "button";
  restoreDefaultsBtn.addEventListener("click", () => actions.onRestoreDefaultModels());
  zeroModelsBox.append(restoreDefaultsBtn);
  modSec.append(zeroModelsBox);

  const modelFeedbackEl = el("div", "status-line");
  modelFeedbackEl.setAttribute("role", "status");
  modelFeedbackEl.hidden = true;
  modSec.append(modelFeedbackEl);

  card.append(modSec);
  providerStack.append(card);

  // Provider 2: OpenAI Codex (ChatGPT OAuth)
  const codexCard = createCodexSettingsCard(actions, tooltip);
  providerStack.append(codexCard.root);

  // Provider 3: Ollama Cloud
  const OLLAMA_KEY_PORTAL_URL = "https://ollama.com/settings/keys";
  const OLLAMA_KEY_PORTAL_DISPLAY = "ollama.com/settings/keys";

  const ollamaCard = el("section", "card prov-card");
  ollamaCard.setAttribute("data-provider", "ollama");

  const ollamaHdr = el("div", "prov-hdr");
  const ollamaProvId = el("div", "prov-id");
  ollamaProvId.append(el("h3", "prov-title", "Ollama"));

  const ollamaStatusTag = el("span", "tag");
  const ollamaStatusDot = el("span", "sdot ok");
  const ollamaStatusText = el("span", null, "Not set");
  ollamaStatusTag.append(ollamaStatusDot, ollamaStatusText);
  const ollamaKeyInlineFeedbackEl = el("span", "prov-inline-status");
  ollamaKeyInlineFeedbackEl.setAttribute("role", "status");
  ollamaKeyInlineFeedbackEl.hidden = true;
  ollamaProvId.append(ollamaStatusTag, ollamaKeyInlineFeedbackEl);

  const ollamaActions = el("div", "prov-actions");
  const ollamaGetKeyBtn = el("button", "lnk", "Get API key \u2197");
  ollamaGetKeyBtn.type = "button";
  ollamaGetKeyBtn.title = OLLAMA_KEY_PORTAL_URL;
  ollamaGetKeyBtn.addEventListener("click", () => {
    actions.onOpenExternalUrl(OLLAMA_KEY_PORTAL_URL, OLLAMA_KEY_PORTAL_DISPLAY);
  });

  const ollamaTestBtn = el("button", "btn btn-sm", "Test");
  ollamaTestBtn.type = "button";
  ollamaTestBtn.hidden = true;
  ollamaTestBtn.disabled = true;

  const ollamaReplaceBtn = el("button", "lnk", "Replace");
  ollamaReplaceBtn.type = "button";
  ollamaReplaceBtn.hidden = true;

  const ollamaClearBtn = el("button", "lnk-danger", "Clear");
  ollamaClearBtn.type = "button";
  ollamaClearBtn.hidden = true;

  ollamaActions.append(ollamaGetKeyBtn, ollamaTestBtn, ollamaReplaceBtn, ollamaClearBtn);
  ollamaHdr.append(ollamaProvId, ollamaActions);
  ollamaCard.append(ollamaHdr);

  const ollamaKeyRow = el("div", "key-row");
  const ollamaKeyLabel = el("label", "visually-hidden", "Ollama API key");
  ollamaKeyLabel.setAttribute("for", "ollama-api-key");
  const ollamaKeyInput = el("input", "inp mono");
  ollamaKeyInput.id = "ollama-api-key";
  ollamaKeyInput.type = "password";
  ollamaKeyInput.autocomplete = "off";
  ollamaKeyInput.spellcheck = false;
  ollamaKeyInput.placeholder = "Paste Ollama API key";

  const ollamaKeyActRow = el("div", "act-row key-act-row");
  const ollamaSaveBtn = el("button", "btn btn-primary btn-sm", "Save");
  ollamaSaveBtn.type = "button";
  ollamaSaveBtn.disabled = true;

  const ollamaCancelKeyEditBtn = el("button", "btn btn-sm", "Cancel");
  ollamaCancelKeyEditBtn.type = "button";
  ollamaCancelKeyEditBtn.hidden = true;

  ollamaKeyInput.addEventListener("input", () => {
    actions.onOllamaDraftChange(ollamaKeyInput.value);
  });
  ollamaKeyInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!ollamaSaveBtn.disabled) {
        actions.onSaveOllamaKey();
      }
    } else if (event.key === "Escape" && !ollamaCancelKeyEditBtn.hidden) {
      event.preventDefault();
      event.stopPropagation();
      actions.onCancelOllamaKeyEdit();
    }
  });
  ollamaSaveBtn.addEventListener("click", () => actions.onSaveOllamaKey());
  ollamaCancelKeyEditBtn.addEventListener("click", () => actions.onCancelOllamaKeyEdit());
  ollamaTestBtn.addEventListener("click", () => actions.onTestOllamaConnection());
  ollamaReplaceBtn.addEventListener("click", () => actions.onOpenOllamaKeyEdit());
  ollamaClearBtn.addEventListener("click", () => actions.onToggleOllamaClearConfirm());

  ollamaKeyActRow.append(ollamaSaveBtn, ollamaCancelKeyEditBtn);
  ollamaKeyRow.append(ollamaKeyLabel, ollamaKeyInput, ollamaKeyActRow);
  ollamaCard.append(ollamaKeyRow);

  const ollamaClearConfirmRow = el("div", "confirm-row");
  ollamaClearConfirmRow.hidden = true;
  ollamaClearConfirmRow.append(el("span", null, "Remove stored Ollama API key?"));
  const ollamaConfirmClearBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm clear");
  ollamaConfirmClearBtn.type = "button";
  ollamaConfirmClearBtn.addEventListener("click", () => actions.onClearOllamaKey());
  const ollamaCancelClearBtn = el("button", "btn btn-sm", "Cancel");
  ollamaCancelClearBtn.type = "button";
  ollamaCancelClearBtn.addEventListener("click", () => actions.onCancelOllamaClear());
  ollamaClearConfirmRow.append(ollamaConfirmClearBtn, ollamaCancelClearBtn);
  ollamaCard.append(ollamaClearConfirmRow);

  const ollamaKeyFeedbackEl = el("div", "status-line");
  ollamaKeyFeedbackEl.setAttribute("role", "status");
  ollamaKeyFeedbackEl.hidden = true;
  ollamaCard.append(ollamaKeyFeedbackEl);

  const ollamaModSec = el("div", "divider");
  const ollamaMh = el("div", "sec-h");
  ollamaMh.append(el("h4", "sec-t", "Enabled models"));
  const ollamaModelCountEl = el(
    "span",
    "sec-right sec-count num",
    `${DEFAULT_ENABLED_OLLAMA_MODELS.length} enabled`,
  );
  ollamaModelCountEl.setAttribute("role", "status");
  ollamaMh.append(ollamaModelCountEl);
  ollamaModSec.append(ollamaMh);

  const ollamaChipStrip = el("div", "chip-strip");
  ollamaChipStrip.setAttribute("role", "group");
  ollamaChipStrip.setAttribute("aria-label", "Enabled Ollama models");

  const ollamaChipMap = new Map<string, { btn: HTMLButtonElement; info: CuratedModelInfo }>();
  for (const model of CURATED_OLLAMA_MODEL_CATALOG) {
    const chip = el("button", "m-chip");
    chip.type = "button";
    chip.setAttribute("role", "checkbox");
    chip.setAttribute("aria-checked", String(model.defaultOn));

    const chk = el("span", "chk");
    chk.append(createIcon("check"));
    chip.append(chk, el("span", null, model.label));

    chip.addEventListener("mouseenter", () => tooltip.show(chip, model));
    chip.addEventListener("mouseleave", () => tooltip.scheduleHide());
    chip.addEventListener("focus", () => tooltip.show(chip, model));
    chip.addEventListener("blur", () => tooltip.hideNow());
    chip.addEventListener("click", () => {
      tooltip.hideNow();
      actions.onToggleOllamaModel(model.id);
    });

    ollamaChipMap.set(model.id, { btn: chip, info: model });
    ollamaChipStrip.append(chip);
  }
  ollamaModSec.append(ollamaChipStrip);

  const ollamaZeroModelsBox = el("div", "zero-models-note");
  ollamaZeroModelsBox.hidden = true;
  ollamaZeroModelsBox.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const ollamaRestoreDefaultsBtn = el("button", "lnk", "Restore defaults");
  ollamaRestoreDefaultsBtn.type = "button";
  ollamaRestoreDefaultsBtn.addEventListener("click", () =>
    actions.onRestoreDefaultOllamaModels(),
  );
  ollamaZeroModelsBox.append(ollamaRestoreDefaultsBtn);
  ollamaModSec.append(ollamaZeroModelsBox);

  const ollamaModelFeedbackEl = el("div", "status-line");
  ollamaModelFeedbackEl.setAttribute("role", "status");
  ollamaModelFeedbackEl.hidden = true;
  ollamaModSec.append(ollamaModelFeedbackEl);

  const ollamaLimitsView = createOllamaLimitsView();
  ollamaCard.append(ollamaModSec, ollamaLimitsView.root);
  providerStack.append(ollamaCard);

  // Provider 4: OpenRouter
  const openRouterCard = createOpenRouterSettingsCard(actions, tooltip);
  providerStack.append(openRouterCard.root);

  root.append(providerStack);

  // Section B: Collapsed Advanced Disclosure (Antigravity plan + Auto-check updates + Unix-only Local proxy)
  const advSection = createAdvancedSettingsSection(actions);
  root.append(advSection.root);

  const update = (state: AppState) => {
    const snap = state.snapshot;
    const gemini = snap?.config.providers.gemini;
    const apiKeyConfigured = gemini?.api_key_configured === true;
    const apiKeyHint = gemini?.api_key_hint ?? null;
    const enabledSet = new Set(gemini?.enabled_models ?? DEFAULT_ENABLED_MODELS);
    const canCall = state.connected && !state.standalone;
    const writeBusy = isWriteInFlight(state);
    const hasDraft = state.apiKeyDraft.trim().length > 0;

    // Status pill & symmetric header actions
    const geminiKeyEditVisible = !apiKeyConfigured || state.geminiKeyEditOpen;
    if (apiKeyConfigured) {
      statusTag.className = "tag tag-ok mono";
      statusDot.hidden = false;
      statusText.textContent = apiKeyHint || "Configured";
    } else {
      statusTag.className = "tag";
      statusDot.hidden = true;
      statusText.textContent = "Not set";
    }

    getKeyBtn.hidden = !geminiKeyEditVisible;
    testBtn.hidden = geminiKeyEditVisible;
    replaceBtn.hidden = geminiKeyEditVisible;
    clearBtn.hidden = geminiKeyEditVisible;

    // Compact inline key row (visible when unconfigured or replacing key)
    keyRow.hidden = !geminiKeyEditVisible;
    keyInput.placeholder = apiKeyConfigured
      ? "Paste new key to replace"
      : "Paste Google AI Studio API key";
    keyInput.disabled = !canCall || state.saving || state.clearing;
    if (document.activeElement !== keyInput && keyInput.value !== state.apiKeyDraft) {
      keyInput.value = state.apiKeyDraft;
    }

    saveBtn.textContent = state.saving ? "Saving\u2026" : "Save";
    saveBtn.disabled = !canCall || !hasDraft || writeBusy;
    cancelKeyEditBtn.hidden = !(apiKeyConfigured && state.geminiKeyEditOpen);
    cancelKeyEditBtn.disabled = writeBusy;

    testBtn.textContent = state.testing ? "Testing\u2026" : "Test";
    testBtn.disabled = !canCall || !apiKeyConfigured || hasDraft || writeBusy || state.testing;

    replaceBtn.disabled = !canCall || writeBusy;
    clearBtn.disabled = !canCall || writeBusy;

    clearConfirmRow.hidden = !(
      state.clearConfirmOpen &&
      apiKeyConfigured &&
      !state.geminiKeyEditOpen
    );
    confirmClearBtn.textContent = state.clearing ? "Clearing\u2026" : "Confirm clear";
    confirmClearBtn.disabled = !canCall || writeBusy;
    cancelClearBtn.disabled = writeBusy;

    if (state.keyFeedback) {
      if (state.keyFeedback.tone === "err") {
        keyInlineFeedbackEl.hidden = true;
        keyFeedbackEl.className = `status-line ${state.keyFeedback.tone}`;
        keyFeedbackEl.textContent = state.keyFeedback.text;
        keyFeedbackEl.hidden = false;
      } else {
        keyInlineFeedbackEl.className = `prov-inline-status ${state.keyFeedback.tone}`;
        keyInlineFeedbackEl.textContent = state.keyFeedback.text;
        keyInlineFeedbackEl.hidden = false;
        keyFeedbackEl.hidden = true;
      }
    } else {
      keyInlineFeedbackEl.hidden = true;
      keyFeedbackEl.hidden = true;
    }

    // Enabled models chips (hidden until configured, symmetric with OpenAI Codex)
    modSec.hidden = !apiKeyConfigured;
    const enabledCount = enabledSet.size;
    modelCountEl.classList.toggle(
      "ok",
      enabledCount > 0 && state.modelFeedback?.tone === "ok",
    );
    modelCountEl.textContent =
      enabledCount > 0 && state.modelFeedback?.tone === "ok"
        ? state.modelFeedback.text
        : `${enabledCount} enabled`;
    for (const [id, entry] of chipMap.entries()) {
      entry.btn.setAttribute("aria-checked", String(enabledSet.has(id)));
      entry.btn.disabled = !canCall || writeBusy;
    }

    zeroModelsBox.hidden = enabledCount > 0;
    restoreDefaultsBtn.disabled = !canCall || writeBusy;

    if (enabledCount > 0 && state.modelFeedback && state.modelFeedback.tone !== "ok") {
      modelFeedbackEl.className = `status-line ${state.modelFeedback.tone}`;
      modelFeedbackEl.textContent = state.modelFeedback.text;
      modelFeedbackEl.hidden = false;
    } else {
      modelFeedbackEl.hidden = true;
    }

    antigravityCard.update(snap?.antigravity_subscription);
    codexCard.update(state, writeBusy);

    // Ollama Cloud card
    const ollama = snap?.config.providers.ollama;
    const ollamaConfigured = ollama?.api_key_configured === true;
    const ollamaHint = ollama?.api_key_hint ?? null;
    const ollamaEnabledSet = new Set(ollama?.enabled_models ?? DEFAULT_ENABLED_OLLAMA_MODELS);
    const hasOllamaDraft = state.ollamaApiKeyDraft.trim().length > 0;
    const ollamaKeyEditVisible = !ollamaConfigured || state.ollamaKeyEditOpen;

    if (ollamaConfigured) {
      ollamaStatusTag.className = "tag tag-ok mono";
      ollamaStatusDot.hidden = false;
      ollamaStatusText.textContent = ollamaHint || "Configured";
    } else {
      ollamaStatusTag.className = "tag";
      ollamaStatusDot.hidden = true;
      ollamaStatusText.textContent = "Not set";
    }

    ollamaGetKeyBtn.hidden = !ollamaKeyEditVisible;
    ollamaTestBtn.hidden = ollamaKeyEditVisible;
    ollamaReplaceBtn.hidden = ollamaKeyEditVisible;
    ollamaClearBtn.hidden = ollamaKeyEditVisible;

    ollamaKeyRow.hidden = !ollamaKeyEditVisible;
    ollamaKeyInput.placeholder = ollamaConfigured
      ? "Paste new key to replace"
      : "Paste Ollama API key";
    ollamaKeyInput.disabled = !canCall || state.ollamaSaving || state.ollamaClearing;
    if (document.activeElement !== ollamaKeyInput && ollamaKeyInput.value !== state.ollamaApiKeyDraft) {
      ollamaKeyInput.value = state.ollamaApiKeyDraft;
    }

    ollamaSaveBtn.textContent = state.ollamaSaving ? "Saving\u2026" : "Save";
    ollamaSaveBtn.disabled = !canCall || !hasOllamaDraft || writeBusy;
    ollamaCancelKeyEditBtn.hidden = !(ollamaConfigured && state.ollamaKeyEditOpen);
    ollamaCancelKeyEditBtn.disabled = writeBusy;

    ollamaTestBtn.textContent = state.ollamaTesting ? "Testing\u2026" : "Test";
    ollamaTestBtn.disabled =
      !canCall || !ollamaConfigured || hasOllamaDraft || writeBusy || state.ollamaTesting;

    ollamaReplaceBtn.disabled = !canCall || writeBusy;
    ollamaClearBtn.disabled = !canCall || writeBusy;

    ollamaClearConfirmRow.hidden = !(
      state.ollamaClearConfirmOpen &&
      ollamaConfigured &&
      !state.ollamaKeyEditOpen
    );
    ollamaConfirmClearBtn.textContent = state.ollamaClearing ? "Clearing\u2026" : "Confirm clear";
    ollamaConfirmClearBtn.disabled = !canCall || writeBusy;
    ollamaCancelClearBtn.disabled = writeBusy;

    if (state.ollamaKeyFeedback) {
      if (state.ollamaKeyFeedback.tone === "err") {
        ollamaKeyInlineFeedbackEl.hidden = true;
        ollamaKeyFeedbackEl.className = `status-line ${state.ollamaKeyFeedback.tone}`;
        ollamaKeyFeedbackEl.textContent = state.ollamaKeyFeedback.text;
        ollamaKeyFeedbackEl.hidden = false;
      } else {
        ollamaKeyInlineFeedbackEl.className = `prov-inline-status ${state.ollamaKeyFeedback.tone}`;
        ollamaKeyInlineFeedbackEl.textContent = state.ollamaKeyFeedback.text;
        ollamaKeyInlineFeedbackEl.hidden = false;
        ollamaKeyFeedbackEl.hidden = true;
      }
    } else {
      ollamaKeyInlineFeedbackEl.hidden = true;
      ollamaKeyFeedbackEl.hidden = true;
    }

    ollamaModSec.hidden = !ollamaConfigured;
    const ollamaEnabledCount = ollamaEnabledSet.size;
    ollamaModelCountEl.classList.toggle(
      "ok",
      ollamaEnabledCount > 0 && state.ollamaModelFeedback?.tone === "ok",
    );
    ollamaModelCountEl.textContent =
      ollamaEnabledCount > 0 && state.ollamaModelFeedback?.tone === "ok"
        ? state.ollamaModelFeedback.text
        : `${ollamaEnabledCount} enabled`;
    for (const [id, entry] of ollamaChipMap.entries()) {
      entry.btn.setAttribute("aria-checked", String(ollamaEnabledSet.has(id)));
      entry.btn.disabled = !canCall || writeBusy;
    }
    ollamaZeroModelsBox.hidden = ollamaEnabledCount > 0;
    ollamaRestoreDefaultsBtn.disabled = !canCall || writeBusy;

    if (
      ollamaEnabledCount > 0 &&
      state.ollamaModelFeedback &&
      state.ollamaModelFeedback.tone !== "ok"
    ) {
      ollamaModelFeedbackEl.className = `status-line ${state.ollamaModelFeedback.tone}`;
      ollamaModelFeedbackEl.textContent = state.ollamaModelFeedback.text;
      ollamaModelFeedbackEl.hidden = false;
    } else {
      ollamaModelFeedbackEl.hidden = true;
    }

    ollamaLimitsView.update(
      ollamaConfigured &&
        state.sidecarStatus !== "session_expired" &&
        state.sidecarStatus !== "disconnected",
      snap?.ollama_balance,
    );

    openRouterCard.update(state, writeBusy);
    advSection.update(state, writeBusy);
  };

  const clearKeyInputDom = () => {
    keyInput.value = "";
  };

  const focusKeyInput = () => {
    keyInput.focus();
  };

  const clearCodexManualInputDom = () => {
    codexCard.clearManualInputDom();
  };

  const clearOllamaKeyInputDom = () => {
    ollamaKeyInput.value = "";
  };

  const focusOllamaKeyInput = () => {
    ollamaKeyInput.focus();
  };

  const clearOpenRouterKeyInputDom = () => {
    openRouterCard.clearKeyInputDom();
  };

  const focusOpenRouterKeyInput = () => {
    openRouterCard.focusKeyInput();
  };

  const closeOpenRouterTray = () => {
    openRouterCard.closeTray();
  };

  const destroy = () => {
    antigravityCard.destroy();
    codexCard.destroy();
    ollamaLimitsView.destroy();
    openRouterCard.destroy();
  };

  return {
    root,
    providerStack,
    update,
    clearKeyInputDom,
    focusKeyInput,
    clearCodexManualInputDom,
    clearOllamaKeyInputDom,
    focusOllamaKeyInput,
    clearOpenRouterKeyInputDom,
    focusOpenRouterKeyInput,
    closeOpenRouterTray,
    destroy,
  };
}
