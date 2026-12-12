import { hideQuotaPopoverIfInside } from "./codex_limits.ts";
import { createIcon, el, type TooltipContent, type TooltipController } from "./dom.ts";
import type { CuratedModelInfo, InlineFeedback } from "./types.ts";

export type ApiKeyVisibilityMode = "when-editing" | "when-unconfigured";
export type ApiKeyFeedbackTarget = "split-inline-and-line" | "status-line";
export type ChipFeedbackPlacement = "count" | "status-line";

export interface ApiKeyProviderActions {
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onDraftChange: (draft: string) => void;
  onOpenKeyEdit: () => void;
  onCancelKeyEdit: () => void;
  onSaveKey: () => void;
  onTestConnection: () => void;
  onToggleClearConfirm: () => void;
  onCancelClear: () => void;
  onClearKey: () => void;
  onToggleModel: (modelId: string) => void;
  onRestoreDefaultModels: () => void;
}

export interface ApiKeySectionConfig {
  provider: string;
  title: string;
  inputId: string;
  inputLabel: string;
  unconfiguredPlaceholder: string;
  replacePlaceholder: string;
  confirmClearPrompt: string;
  configuredFallbackText: string;
  keyPortalUrl: string;
  keyPortalDisplay: string;
  getKeyVisibility: ApiKeyVisibilityMode;
  feedbackTarget: ApiKeyFeedbackTarget;
  headerExtras?: HTMLElement[];
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onDraftChange: (draft: string) => void;
  onOpenKeyEdit: () => void;
  onCancelKeyEdit: () => void;
  onSaveKey: () => void;
  onTestConnection: () => void;
  onToggleClearConfirm: () => void;
  onCancelClear: () => void;
  onClearKey: () => void;
}

export interface ApiKeySectionState {
  configured: boolean;
  apiKeyHint: string | null;
  keyEditOpen: boolean;
  clearConfirmOpen: boolean;
  canCall: boolean;
  writeBusy: boolean;
  saving: boolean;
  testing: boolean;
  clearing: boolean;
  draft: string;
  syncInputValue?: boolean;
  feedback?: InlineFeedback | null;
  inputDisabled?: boolean;
  cancelEditDisabled?: boolean;
  cancelClearDisabled?: boolean;
  testDisabled?: boolean;
}

export interface ApiKeySectionController {
  root: HTMLElement;
  update: (next: ApiKeySectionState) => void;
  setFeedbackDom: (feedback: InlineFeedback | null) => void;
  getDraftValue: () => string;
  setDraftValue: (value: string) => void;
  clearKeyInputDom: () => void;
  focusKeyInput: () => void;
  setSaveAndTestDisabled: (saveDisabled: boolean, testDisabled: boolean) => void;
}

export function createApiKeySection(config: ApiKeySectionConfig): ApiKeySectionController {
  const card = el("section", "card prov-card");
  card.setAttribute("data-provider", config.provider);

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  provId.append(el("h3", "prov-title", config.title));

  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot ok");
  if (config.getKeyVisibility === "when-editing") {
    statusDot.hidden = true;
  }
  const statusText = el("span", null, "Not set");
  statusTag.append(statusDot, statusText);
  provId.append(statusTag);

  if (config.headerExtras) {
    for (const extra of config.headerExtras) {
      provId.append(extra);
    }
  }

  let keyInlineFeedbackEl: HTMLElement | null = null;
  if (config.feedbackTarget === "split-inline-and-line") {
    keyInlineFeedbackEl = el("span", "prov-inline-status");
    keyInlineFeedbackEl.setAttribute("role", "status");
    keyInlineFeedbackEl.hidden = true;
    provId.append(keyInlineFeedbackEl);
  }

  const provActions = el("div", "prov-actions");
  const getKeyBtn = el("button", "lnk", "Get API key \u2197");
  getKeyBtn.type = "button";
  getKeyBtn.title = config.keyPortalUrl;
  getKeyBtn.addEventListener("click", () => {
    config.onOpenExternalUrl(config.keyPortalUrl, config.keyPortalDisplay);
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

  provActions.append(getKeyBtn, testBtn, replaceBtn, clearBtn);
  hdr.append(provId, provActions);
  card.append(hdr);

  const keyRow = el("div", "key-row");
  const keyLabel = el("label", "visually-hidden", config.inputLabel);
  keyLabel.setAttribute("for", config.inputId);
  const keyInput = el("input", "inp mono");
  keyInput.id = config.inputId;
  keyInput.type = "password";
  keyInput.autocomplete = "off";
  keyInput.spellcheck = false;
  keyInput.placeholder = config.unconfiguredPlaceholder;

  const keyActRow = el("div", "act-row key-act-row");
  const saveBtn = el("button", "btn btn-primary btn-sm", "Save");
  saveBtn.type = "button";
  saveBtn.disabled = true;

  const cancelKeyEditBtn = el("button", "btn btn-sm", "Cancel");
  cancelKeyEditBtn.type = "button";
  cancelKeyEditBtn.hidden = true;

  keyInput.addEventListener("input", () => {
    config.onDraftChange(keyInput.value);
  });
  keyInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!saveBtn.disabled) {
        config.onSaveKey();
      }
    } else if (event.key === "Escape" && !cancelKeyEditBtn.hidden) {
      event.preventDefault();
      event.stopPropagation();
      config.onCancelKeyEdit();
    }
  });
  saveBtn.addEventListener("click", () => config.onSaveKey());
  cancelKeyEditBtn.addEventListener("click", () => config.onCancelKeyEdit());
  testBtn.addEventListener("click", () => config.onTestConnection());
  replaceBtn.addEventListener("click", () => config.onOpenKeyEdit());
  clearBtn.addEventListener("click", () => config.onToggleClearConfirm());

  keyActRow.append(saveBtn, cancelKeyEditBtn);
  keyRow.append(keyLabel, keyInput, keyActRow);
  card.append(keyRow);

  const clearConfirmRow = el("div", "confirm-row");
  clearConfirmRow.hidden = true;
  clearConfirmRow.append(el("span", null, config.confirmClearPrompt));
  const confirmClearBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm clear");
  confirmClearBtn.type = "button";
  confirmClearBtn.addEventListener("click", () => config.onClearKey());
  const cancelClearBtn = el("button", "btn btn-sm", "Cancel");
  cancelClearBtn.type = "button";
  cancelClearBtn.addEventListener("click", () => config.onCancelClear());
  clearConfirmRow.append(confirmClearBtn, cancelClearBtn);
  card.append(clearConfirmRow);

  const keyFeedbackEl = el("div", "status-line");
  keyFeedbackEl.setAttribute("role", "status");
  keyFeedbackEl.hidden = true;
  card.append(keyFeedbackEl);

  const setFeedbackDom = (feedback: InlineFeedback | null): void => {
    if (config.feedbackTarget === "status-line") {
      if (feedback && feedback.text.length > 0) {
        keyFeedbackEl.className = `status-line ${feedback.tone}`;
        keyFeedbackEl.textContent = feedback.text;
        keyFeedbackEl.hidden = false;
      } else {
        keyFeedbackEl.textContent = "";
        keyFeedbackEl.hidden = true;
      }
      return;
    }

    if (feedback) {
      if (feedback.tone === "err") {
        if (keyInlineFeedbackEl) keyInlineFeedbackEl.hidden = true;
        keyFeedbackEl.className = `status-line ${feedback.tone}`;
        keyFeedbackEl.textContent = feedback.text;
        keyFeedbackEl.hidden = false;
      } else {
        if (keyInlineFeedbackEl) {
          keyInlineFeedbackEl.className = `prov-inline-status ${feedback.tone}`;
          keyInlineFeedbackEl.textContent = feedback.text;
          keyInlineFeedbackEl.hidden = false;
        }
        keyFeedbackEl.hidden = true;
      }
    } else {
      if (keyInlineFeedbackEl) keyInlineFeedbackEl.hidden = true;
      keyFeedbackEl.hidden = true;
    }
  };

  const update = (next: ApiKeySectionState): void => {
    const hasDraft = next.draft.trim().length > 0;
    const keyEditVisible = !next.configured || next.keyEditOpen;

    if (config.getKeyVisibility === "when-unconfigured") {
      statusDot.className = next.configured ? "sdot ok" : "sdot";
      statusText.textContent = next.configured
        ? next.apiKeyHint || config.configuredFallbackText
        : "Not set";
      getKeyBtn.hidden = next.configured;
      testBtn.hidden = !next.configured;
      replaceBtn.hidden = !next.configured || next.keyEditOpen;
      clearBtn.hidden = !next.configured;
      cancelKeyEditBtn.hidden = !next.configured;
      clearConfirmRow.hidden = !next.configured || !next.clearConfirmOpen;
    } else {
      if (next.configured) {
        statusTag.className = "tag tag-ok mono";
        statusDot.hidden = false;
        statusText.textContent = next.apiKeyHint || config.configuredFallbackText;
      } else {
        statusTag.className = "tag";
        statusDot.hidden = true;
        statusText.textContent = "Not set";
      }
      getKeyBtn.hidden = !keyEditVisible;
      testBtn.hidden = keyEditVisible;
      replaceBtn.hidden = keyEditVisible;
      clearBtn.hidden = keyEditVisible;
      cancelKeyEditBtn.hidden = !(next.configured && next.keyEditOpen);
      clearConfirmRow.hidden = !(
        next.clearConfirmOpen &&
        next.configured &&
        !next.keyEditOpen
      );
    }

    keyRow.hidden = !keyEditVisible;
    keyInput.placeholder = next.configured
      ? config.replacePlaceholder
      : config.unconfiguredPlaceholder;
    keyInput.disabled = next.inputDisabled ?? (!next.canCall || next.saving || next.clearing);
    if (
      next.syncInputValue !== false &&
      document.activeElement !== keyInput &&
      keyInput.value !== next.draft
    ) {
      keyInput.value = next.draft;
    }

    saveBtn.textContent = next.saving ? "Saving\u2026" : "Save";
    saveBtn.disabled = !next.canCall || !hasDraft || next.writeBusy;
    cancelKeyEditBtn.disabled = next.cancelEditDisabled ?? next.writeBusy;

    testBtn.textContent = next.testing ? "Testing\u2026" : "Test";
    testBtn.disabled =
      next.testDisabled ??
      (!next.canCall || !next.configured || hasDraft || next.writeBusy || next.testing);

    replaceBtn.disabled = !next.canCall || next.writeBusy;
    clearBtn.disabled = !next.canCall || next.writeBusy;

    confirmClearBtn.textContent = next.clearing ? "Clearing\u2026" : "Confirm clear";
    confirmClearBtn.disabled = !next.canCall || next.writeBusy;
    cancelClearBtn.disabled = next.cancelClearDisabled ?? next.writeBusy;

    if (next.feedback !== undefined) {
      setFeedbackDom(next.feedback);
    }
  };

  return {
    root: card,
    update,
    setFeedbackDom,
    getDraftValue: () => keyInput.value,
    setDraftValue: (value: string) => {
      keyInput.value = value;
    },
    clearKeyInputDom: () => {
      keyInput.value = "";
    },
    focusKeyInput: () => {
      keyInput.focus();
    },
    setSaveAndTestDisabled: (saveDisabled: boolean, testDisabled: boolean) => {
      saveBtn.disabled = saveDisabled;
      testBtn.disabled = testDisabled;
    },
  };
}

export interface ModelChipItem {
  id: string;
  label: string;
  extraClass?: string;
  badge?: { className: string; text: string } | null;
  tooltip:
    | { kind: "model"; model: CuratedModelInfo }
    | { kind: "info"; content: TooltipContent };
}

export interface ModelChipStripConfig {
  ariaLabel: string;
  tooltip: TooltipController;
  dividerBefore?: boolean;
  countClass?: string;
  initialCountText?: string;
  feedbackPlacement: ChipFeedbackPlacement;
  headerRightExtras?: HTMLElement[];
  belowChipsSlot?: HTMLElement | ReadonlyArray<HTMLElement>;
  footerSlot?: HTMLElement | ReadonlyArray<HTMLElement>;
  onToggleModel: (modelId: string) => void;
  onRestoreDefaultModels: () => void;
}

export interface ModelChipStripUpdate {
  visible: boolean;
  items: ReadonlyArray<ModelChipItem>;
  enabledIds: ReadonlySet<string>;
  canCall: boolean;
  writeBusy: boolean;
  feedback?: InlineFeedback | null;
  structuralSig?: string;
  zeroNoticeHidden?: boolean;
}

export interface ModelChipStripController {
  root: HTMLElement;
  chipStrip: HTMLElement;
  update: (next: ModelChipStripUpdate) => void;
  destroy: () => void;
}

export function createModelChipStrip(config: ModelChipStripConfig): ModelChipStripController {
  const modSec = el("div", config.dividerBefore === false ? "" : "divider");
  const mh = el("div", "sec-h");
  mh.append(el("h4", "sec-t", "Enabled models"));

  const modelCountEl = el(
    "span",
    config.countClass ?? "sec-right sec-count num",
    config.initialCountText ?? "",
  );
  modelCountEl.setAttribute("role", "status");

  if (config.headerRightExtras && config.headerRightExtras.length > 0) {
    const mhRight = el("span", "sec-right");
    mhRight.append(modelCountEl, ...config.headerRightExtras);
    mh.append(mhRight);
  } else {
    mh.append(modelCountEl);
  }
  modSec.append(mh);

  const chipStrip = el("div", "chip-strip");
  chipStrip.setAttribute("role", "group");
  chipStrip.setAttribute("aria-label", config.ariaLabel);
  modSec.append(chipStrip);

  if (config.belowChipsSlot) {
    if (Array.isArray(config.belowChipsSlot)) {
      modSec.append(...config.belowChipsSlot);
    } else {
      modSec.append(config.belowChipsSlot as HTMLElement);
    }
  }

  const zeroModelsBox = el("div", "zero-models-note");
  zeroModelsBox.hidden = true;
  zeroModelsBox.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const restoreDefaultsBtn = el("button", "lnk", "Restore defaults");
  restoreDefaultsBtn.type = "button";
  restoreDefaultsBtn.addEventListener("click", () => config.onRestoreDefaultModels());
  zeroModelsBox.append(restoreDefaultsBtn);
  modSec.append(zeroModelsBox);

  let modelFeedbackEl: HTMLElement | null = null;
  if (config.feedbackPlacement === "count") {
    modelFeedbackEl = el("div", "status-line");
    modelFeedbackEl.setAttribute("role", "status");
    modelFeedbackEl.hidden = true;
    modSec.append(modelFeedbackEl);
  }

  if (config.footerSlot) {
    if (Array.isArray(config.footerSlot)) {
      modSec.append(...config.footerSlot);
    } else {
      modSec.append(config.footerSlot as HTMLElement);
    }
  }

  const chipEntries = new Map<
    string,
    { btn: HTMLButtonElement; labelEl: HTMLSpanElement; item: ModelChipItem }
  >();
  let lastStructuralSig = "";

  const renderAllChips = (next: ModelChipStripUpdate): void => {
    const activeEl = typeof document !== "undefined" ? document.activeElement : null;
    const focusedModelId =
      activeEl !== null && chipStrip.contains(activeEl)
        ? (activeEl as HTMLElement).dataset?.modelId ?? null
        : null;

    hideQuotaPopoverIfInside(chipStrip);
    config.tooltip.hideIfInside(chipStrip);
    chipEntries.clear();

    const chipDisabled = !next.canCall || next.writeBusy;
    const nodes: HTMLButtonElement[] = [];

    for (const item of next.items) {
      const checked = next.enabledIds.has(item.id);
      const cls = item.extraClass ? `m-chip ${item.extraClass}` : "m-chip";
      const chip = el("button", cls);
      chip.type = "button";
      chip.dataset.modelId = item.id;
      chip.setAttribute("role", "checkbox");
      chip.setAttribute("aria-checked", String(checked));
      chip.disabled = chipDisabled;

      const chk = el("span", "chk");
      chk.append(createIcon("check"));
      const labelEl = el("span", null, item.label);
      chip.append(chk, labelEl);
      if (item.badge) {
        chip.append(el("span", item.badge.className, item.badge.text));
      }

      const entry = { btn: chip, labelEl, item };
      const showTip = (): void => {
        if (entry.item.tooltip.kind === "model") {
          config.tooltip.show(chip, entry.item.tooltip.model);
        } else {
          config.tooltip.showInfo(chip, entry.item.tooltip.content);
        }
      };
      chip.addEventListener("mouseenter", showTip);
      chip.addEventListener("mouseleave", () => config.tooltip.scheduleHide());
      chip.addEventListener("focus", showTip);
      chip.addEventListener("blur", () => config.tooltip.hideNow());
      chip.addEventListener("click", () => {
        config.tooltip.hideNow();
        config.onToggleModel(entry.item.id);
      });

      chipEntries.set(item.id, entry);
      nodes.push(chip);
    }

    chipStrip.replaceChildren(...nodes);

    if (focusedModelId) {
      const restored = chipEntries.get(focusedModelId)?.btn;
      if (restored && typeof document !== "undefined" && document.activeElement !== restored) {
        restored.focus();
      }
    }
  };

  const update = (next: ModelChipStripUpdate): void => {
    modSec.hidden = !next.visible;
    if (!next.visible) {
      config.tooltip.hideIfInside(chipStrip);
      hideQuotaPopoverIfInside(chipStrip);
      chipEntries.clear();
      lastStructuralSig = "";
      return;
    }

    const enabledCount = next.enabledIds.size;
    if (config.feedbackPlacement === "count") {
      const showOk = enabledCount > 0 && next.feedback?.tone === "ok";
      modelCountEl.classList.toggle("ok", showOk);
      modelCountEl.textContent = showOk
        ? (next.feedback?.text ?? `${enabledCount} enabled`)
        : `${enabledCount} enabled`;
      if (modelFeedbackEl) {
        if (enabledCount > 0 && next.feedback && next.feedback.tone !== "ok") {
          modelFeedbackEl.className = `status-line ${next.feedback.tone}`;
          modelFeedbackEl.textContent = next.feedback.text;
          modelFeedbackEl.hidden = false;
        } else {
          modelFeedbackEl.hidden = true;
        }
      }
    } else {
      modelCountEl.textContent = `${enabledCount} enabled`;
    }

    const sig =
      next.structuralSig ??
      JSON.stringify(
        next.items.map((item) => [
          item.id,
          item.label,
          item.extraClass ?? "",
          item.badge?.className ?? "",
          item.badge?.text ?? "",
        ]),
      );

    if (sig !== lastStructuralSig) {
      lastStructuralSig = sig;
      renderAllChips(next);
    } else {
      const chipDisabled = !next.canCall || next.writeBusy;
      for (const item of next.items) {
        const entry = chipEntries.get(item.id);
        if (!entry) continue;
        entry.item = item;
        entry.btn.setAttribute("aria-checked", String(next.enabledIds.has(item.id)));
        entry.btn.disabled = chipDisabled;
        if (entry.labelEl.textContent !== item.label) {
          entry.labelEl.textContent = item.label;
        }
      }
    }

    zeroModelsBox.hidden = next.zeroNoticeHidden ?? enabledCount > 0;
    restoreDefaultsBtn.disabled = !next.canCall || next.writeBusy;
  };

  return {
    root: modSec,
    chipStrip,
    update,
    destroy: () => {
      config.tooltip.hideIfInside(chipStrip);
      hideQuotaPopoverIfInside(chipStrip);
      chipEntries.clear();
    },
  };
}
