import {
  CURATED_OPENROUTER_MODEL_CATALOG,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
} from "./catalogs.ts";
import {
  attachFloatingPopoverEvents,
  hideQuotaPopover,
  hideQuotaPopoverIfInside,
} from "./codex_limits.ts";
import { createIcon, el, type TooltipController } from "./dom.ts";
import {
  buildOpenRouterChipTooltip,
  buildPopoverNodes,
  computeCatalogSig,
  findCatalogModel,
  getZdrPolicyPopoverLines,
  hasColonModifier,
  shortLabelFromSlug,
} from "./openrouter_catalog.ts";
import { createOpenRouterLimitsView } from "./openrouter_limits.ts";
import { createOpenRouterSearchTray } from "./openrouter_search_tray.ts";
import type { AppState, OpenRouterModelInfo } from "./types.ts";

export const OPENROUTER_KEY_PORTAL_URL = "https://openrouter.ai/keys";
export const OPENROUTER_KEY_PORTAL_DISPLAY = "openrouter.ai/keys";

export const ZDR_SUBTITLE_OFF = "Standard & ZDR endpoints";
export const ZDR_SUBTITLE_ON = "Enforces ZDR on requests \u00b7 blocks non-ZDR models";

export interface OpenRouterSettingsActions {
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onOpenRouterDraftChange: (draft: string) => void;
  onOpenOpenRouterKeyEdit: () => void;
  onCancelOpenRouterKeyEdit: () => void;
  onSaveOpenRouterKey: () => void;
  onTestOpenRouterConnection: () => void;
  onToggleOpenRouterClearConfirm: () => void;
  onCancelOpenRouterClear: () => void;
  onClearOpenRouterKey: () => void;
  onToggleOpenRouterZdr: (enabled: boolean) => void;
  onToggleOpenRouterModel: (modelId: string) => void;
  onRestoreDefaultOpenRouterModels: () => void;
  onRefreshOpenRouterCatalog: () => void;
}

export interface OpenRouterSettingsController {
  root: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
  clearKeyInputDom: () => void;
  focusKeyInput: () => void;
  closeTray: () => void;
  destroy: () => void;
}

export function createOpenRouterSettingsCard(
  actions: OpenRouterSettingsActions,
  tooltip: TooltipController,
): OpenRouterSettingsController {
  const card = el("section", "card prov-card");
  card.setAttribute("data-provider", "openrouter");

  // Header
  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  provId.append(el("h3", "prov-title", "OpenRouter"));

  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot ok");
  statusDot.hidden = true;
  const statusText = el("span", null, "Not set");
  statusTag.append(statusDot, statusText);

  const freeTierTag = el("span", "tag tag-brand tag-xs");
  freeTierTag.hidden = true;

  const keyInlineFeedbackEl = el("span", "prov-inline-status");
  keyInlineFeedbackEl.setAttribute("role", "status");
  keyInlineFeedbackEl.hidden = true;

  provId.append(statusTag, freeTierTag, keyInlineFeedbackEl);

  const provActions = el("div", "prov-actions");
  const getKeyBtn = el("button", "lnk", "Get API key \u2197");
  getKeyBtn.type = "button";
  getKeyBtn.title = OPENROUTER_KEY_PORTAL_URL;
  getKeyBtn.addEventListener("click", () => {
    actions.onOpenExternalUrl(OPENROUTER_KEY_PORTAL_URL, OPENROUTER_KEY_PORTAL_DISPLAY);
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

  // Write-only API key row
  const keyRow = el("div", "key-row");
  const keyLabel = el("label", "visually-hidden", "OpenRouter API key");
  keyLabel.setAttribute("for", "openrouter-api-key");
  const keyInput = el("input", "inp mono");
  keyInput.id = "openrouter-api-key";
  keyInput.type = "password";
  keyInput.autocomplete = "off";
  keyInput.spellcheck = false;
  keyInput.placeholder = "Paste OpenRouter API key (sk-or-v1-\u2026)";

  const keyActRow = el("div", "act-row key-act-row");
  const saveBtn = el("button", "btn btn-primary btn-sm", "Save");
  saveBtn.type = "button";
  saveBtn.disabled = true;

  const cancelKeyEditBtn = el("button", "btn btn-sm", "Cancel");
  cancelKeyEditBtn.type = "button";
  cancelKeyEditBtn.hidden = true;

  keyInput.addEventListener("input", () => {
    actions.onOpenRouterDraftChange(keyInput.value);
  });
  keyInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!saveBtn.disabled) {
        actions.onSaveOpenRouterKey();
      }
    } else if (event.key === "Escape" && !cancelKeyEditBtn.hidden) {
      event.preventDefault();
      event.stopPropagation();
      actions.onCancelOpenRouterKeyEdit();
    }
  });
  saveBtn.addEventListener("click", () => actions.onSaveOpenRouterKey());
  cancelKeyEditBtn.addEventListener("click", () => actions.onCancelOpenRouterKeyEdit());
  testBtn.addEventListener("click", () => actions.onTestOpenRouterConnection());
  replaceBtn.addEventListener("click", () => actions.onOpenOpenRouterKeyEdit());
  clearBtn.addEventListener("click", () => actions.onToggleOpenRouterClearConfirm());

  keyActRow.append(saveBtn, cancelKeyEditBtn);
  keyRow.append(keyLabel, keyInput, keyActRow);
  card.append(keyRow);

  // Inline 2-click Clear confirm row
  const clearConfirmRow = el("div", "confirm-row");
  clearConfirmRow.hidden = true;
  clearConfirmRow.append(el("span", null, "Remove stored OpenRouter API key?"));
  const confirmClearBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm clear");
  confirmClearBtn.type = "button";
  confirmClearBtn.addEventListener("click", () => actions.onClearOpenRouterKey());
  const cancelClearBtn = el("button", "btn btn-sm", "Cancel");
  cancelClearBtn.type = "button";
  cancelClearBtn.addEventListener("click", () => actions.onCancelOpenRouterClear());
  clearConfirmRow.append(confirmClearBtn, cancelClearBtn);
  card.append(clearConfirmRow);

  // Key error feedback line
  const keyFeedbackEl = el("div", "status-line");
  keyFeedbackEl.setAttribute("role", "status");
  keyFeedbackEl.hidden = true;
  card.append(keyFeedbackEl);

  // Unconfigured helper note
  const unconfiguredNoteEl = el(
    "div",
    "status-line",
    "Save an OpenRouter API key to activate 6 curated frontier coding models and browse coding-ready models.",
  );
  card.append(unconfiguredNoteEl);

  // 6-State Spend & Credit Limit Strip
  const limitsView = createOpenRouterLimitsView();
  card.append(limitsView.root);

  // Tier 3 Zero Data Retention (ZDR) Switch Section
  const zdrSec = el("section", "divider");
  zdrSec.hidden = true;

  const zdrRow = el("div", "or-zdr-row");
  const zdrCopy = el("div", "or-zdr-copy");
  const zdrHead = el("div", "or-zdr-head");
  const zdrLabel = el("span", "or-zdr-label", "Zero Data Retention (ZDR)");
  zdrLabel.id = "or-zdr-label";

  const zdrInfoBtn = el("button", "or-info-btn", "i");
  zdrInfoBtn.type = "button";
  zdrInfoBtn.setAttribute("aria-label", "Zero Data Retention routing details");

  zdrHead.append(zdrLabel, zdrInfoBtn);
  const zdrSub = el("span", "or-zdr-sub", ZDR_SUBTITLE_OFF);
  zdrCopy.append(zdrHead, zdrSub);

  const zdrSwitch = el("button", "ui-switch is-ok");
  zdrSwitch.id = "or-zdr-switch";
  zdrSwitch.type = "button";
  zdrSwitch.setAttribute("role", "switch");
  zdrSwitch.setAttribute("aria-labelledby", "or-zdr-label");
  zdrSwitch.setAttribute("aria-checked", "false");
  zdrSwitch.append(el("span", "ui-switch-thumb"));

  zdrRow.append(zdrCopy, zdrSwitch);
  zdrSec.append(zdrRow);

  const zdrBanner = el("div", "or-zdr-banner");
  zdrBanner.hidden = true;
  const zdrBannerText = el("span", "or-zdr-banner-text");
  zdrBannerText.append(
    el("strong", null, "\u26a0 "),
    "ZDR endpoint list unavailable \u2014 outbound requests still enforce ZDR",
  );
  const zdrBannerRetryBtn = el("button", "btn btn-sm", "Retry");
  zdrBannerRetryBtn.type = "button";
  zdrBannerRetryBtn.addEventListener("click", () => {
    actions.onRefreshOpenRouterCatalog();
  });
  zdrBanner.append(zdrBannerText, zdrBannerRetryBtn);
  zdrSec.append(zdrBanner);

  const zdrStaleNote = el(
    "div",
    "status-line warn",
    "ZDR endpoint list stale \u2014 outbound requests still enforce ZDR",
  );
  zdrStaleNote.hidden = true;
  zdrSec.append(zdrStaleNote);
  card.append(zdrSec);

  // Enabled Models & Option A+ Inline Search Section
  const modSec = el("div", "divider");
  modSec.hidden = true;

  const mh = el("div", "sec-h");
  mh.append(el("h4", "sec-t", "Enabled models"));
  const mhRight = el("span", "sec-right");
  const modelCountEl = el(
    "span",
    "sec-count num",
    `${DEFAULT_ENABLED_OPENROUTER_MODELS.length} enabled`,
  );
  modelCountEl.setAttribute("role", "status");

  const catalogSyncBtn = el("button", "or-refresh-btn", "\u21bb");
  catalogSyncBtn.type = "button";
  catalogSyncBtn.title = "Refresh OpenRouter model catalog & ZDR endpoints";
  catalogSyncBtn.setAttribute("aria-label", "Refresh OpenRouter model catalog");
  catalogSyncBtn.addEventListener("click", () => {
    actions.onRefreshOpenRouterCatalog();
  });

  mhRight.append(modelCountEl, catalogSyncBtn);
  mh.append(mhRight);
  modSec.append(mh);

  const chipStrip = el("div", "chip-strip");
  chipStrip.setAttribute("role", "group");
  chipStrip.setAttribute("aria-label", "Enabled OpenRouter models");
  modSec.append(chipStrip);

  const zdrChipWarnEl = el("div", "status-line warn");
  zdrChipWarnEl.setAttribute("role", "status");
  zdrChipWarnEl.hidden = true;
  modSec.append(zdrChipWarnEl);

  const zeroModelsBox = el("div", "zero-models-note");
  zeroModelsBox.hidden = true;
  zeroModelsBox.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const restoreDefaultsBtn = el("button", "lnk", "Restore defaults");
  restoreDefaultsBtn.type = "button";
  restoreDefaultsBtn.addEventListener("click", () => {
    actions.onRestoreDefaultOpenRouterModels();
  });
  zeroModelsBox.append(restoreDefaultsBtn);
  modSec.append(zeroModelsBox);

  const modelFeedbackEl = el("div", "status-line");
  modelFeedbackEl.setAttribute("role", "status");
  modelFeedbackEl.hidden = true;
  modSec.append(modelFeedbackEl);

  const catalogNoteEl = el("div", "status-line");
  catalogNoteEl.setAttribute("role", "status");
  catalogNoteEl.hidden = true;
  modSec.append(catalogNoteEl);

  const searchTray = createOpenRouterSearchTray({
    scrollRoot: card,
    onToggleModel: (modelId) => actions.onToggleOpenRouterModel(modelId),
    onEnableZdr: () => actions.onToggleOpenRouterZdr(true),
    onRefreshCatalog: () => actions.onRefreshOpenRouterCatalog(),
  });
  modSec.append(searchTray.root);
  card.append(modSec);

  // Local controller state (preserved across 10s snapshot polls)
  let currentZdrOnly = false;
  let currentZdrFetched = false;
  let currentCanCall = false;
  let currentWriteBusy = false;
  let currentCatalog: ReadonlyArray<OpenRouterModelInfo> | null = null;
  let currentEnabledIds = new Set<string>(DEFAULT_ENABLED_OPENROUTER_MODELS);
  let currentEnabledList: string[] = [...DEFAULT_ENABLED_OPENROUTER_MODELS];
  const chipButtons = new Map<string, HTMLButtonElement>();
  let lastChipSig = "";

  // Attach ZDR switch & (i) popovers once (reads live `currentZdrOnly` on open)
  attachFloatingPopoverEvents(zdrInfoBtn, () =>
    buildPopoverNodes(
      "Zero Data Retention (ZDR)",
      currentZdrOnly ? "ON" : "Optional",
      currentZdrOnly ? "" : "is-disabled",
      getZdrPolicyPopoverLines(),
    ),
  );
  attachFloatingPopoverEvents(zdrSwitch, () =>
    buildPopoverNodes(
      "Zero Data Retention (ZDR)",
      currentZdrOnly ? "ON" : "Optional",
      currentZdrOnly ? "" : "is-disabled",
      getZdrPolicyPopoverLines(),
    ),
  );

  zdrSwitch.addEventListener("click", () => {
    if (zdrSwitch.disabled) return;
    hideQuotaPopover();
    const nextZdr = !currentZdrOnly;
    if (nextZdr) {
      searchTray.resetFreeFilter();
    }
    actions.onToggleOpenRouterZdr(nextZdr);
  });

  const curatedCatalogIds = new Set(CURATED_OPENROUTER_MODEL_CATALOG.map((m) => m.id));

  const chipBadgeKind = (
    id: string,
    checked: boolean,
  ): "" | "no-zdr" | "unverified-zdr" | "non-coding" | "zdr-star" => {
    if (!checked) return "";
    const catalogMatch = findCatalogModel(currentCatalog, id);
    if (currentZdrFetched && currentZdrOnly) {
      const isCustom = !curatedCatalogIds.has(id);
      if (catalogMatch) {
        if (!catalogMatch.zdr_supported) return "no-zdr";
      } else if (isCustom) {
        return hasColonModifier(id, "free") ? "no-zdr" : "unverified-zdr";
      }
    }
    if (catalogMatch !== null && !catalogMatch.coding_ready) {
      return "non-coding";
    }
    if (
      currentZdrFetched &&
      currentZdrOnly &&
      catalogMatch &&
      catalogMatch.zdr_supported &&
      !catalogMatch.zdr_strict
    ) {
      return "zdr-star";
    }
    return "";
  };

  const syncChipStates = (): void => {
    const chipDisabled = !currentCanCall || currentWriteBusy;
    for (const [id, chip] of chipButtons.entries()) {
      chip.setAttribute("aria-checked", String(currentEnabledIds.has(id)));
      chip.disabled = chipDisabled;
    }
  };

  const renderChipStrip = (): void => {
    const activeEl = typeof document !== "undefined" ? document.activeElement : null;
    const focusedModelId =
      activeEl !== null && chipStrip.contains(activeEl)
        ? (activeEl as HTMLElement).dataset?.modelId ?? null
        : null;

    hideQuotaPopoverIfInside(chipStrip);
    tooltip.hideIfInside(chipStrip);
    chipStrip.replaceChildren();
    chipButtons.clear();

    const extraPinned = currentEnabledList.filter((id) => !curatedCatalogIds.has(id));

    const noZdrEnabledIds: string[] = [];
    const unverifiedZdrEnabledIds: string[] = [];
    const zdrKnown = currentZdrFetched;
    const chipDisabled = !currentCanCall || currentWriteBusy;

    const appendChip = (id: string, label: string, isCustom: boolean) => {
      const checked = currentEnabledIds.has(id);
      const catalogMatch = findCatalogModel(currentCatalog, id);
      const isFreeSlug = hasColonModifier(id, "free");
      const isNonCoding = catalogMatch !== null && !catalogMatch.coding_ready;

      let isNoZdr = false;
      let isUnverifiedZdr = false;
      let isZdrStar = false;

      if (zdrKnown && currentZdrOnly) {
        if (catalogMatch) {
          if (!catalogMatch.zdr_supported) {
            isNoZdr = true;
          } else if (!catalogMatch.zdr_strict) {
            isZdrStar = true;
          }
        } else if (isCustom) {
          if (isFreeSlug) {
            isNoZdr = true;
          } else {
            isUnverifiedZdr = true;
          }
        }
      }

      if (checked && isNoZdr) noZdrEnabledIds.push(id);
      if (checked && isUnverifiedZdr) unverifiedZdrEnabledIds.push(id);

      let chipCls = "m-chip";
      if (isCustom) chipCls += " is-custom";
      if (isNonCoding) chipCls += " is-noncoding";
      if (isNoZdr || isUnverifiedZdr) chipCls += " is-zdr-warn";

      const chip = el("button", chipCls);
      chip.type = "button";
      chip.dataset.modelId = id;
      chip.setAttribute("role", "checkbox");
      chip.setAttribute("aria-checked", String(checked));
      chip.disabled = chipDisabled;

      const chk = el("span", "chk");
      chk.append(createIcon("check"));
      chip.append(chk, el("span", null, label));

      if (checked && isNoZdr) {
        chip.append(el("span", "m-chip-warn", "\u26a0 No ZDR"));
      } else if (checked && isUnverifiedZdr) {
        chip.append(el("span", "m-chip-warn", "\u26a0 ZDR unverified"));
      } else if (checked && isNonCoding) {
        chip.append(el("span", "m-chip-warn", "\u26a0"));
      } else if (checked && isZdrStar) {
        chip.append(el("span", "m-chip-zdr-star", "ZDR*"));
      }

      const tooltipContent = buildOpenRouterChipTooltip(id, label, catalogMatch, zdrKnown);
      chip.addEventListener("mouseenter", () => tooltip.showInfo(chip, tooltipContent));
      chip.addEventListener("mouseleave", () => tooltip.scheduleHide());
      chip.addEventListener("focus", () => tooltip.showInfo(chip, tooltipContent));
      chip.addEventListener("blur", () => tooltip.hideNow());
      chip.addEventListener("click", () => {
        tooltip.hideNow();
        actions.onToggleOpenRouterModel(id);
      });

      chipStrip.append(chip);
      chipButtons.set(id, chip);
    };

    for (const curated of CURATED_OPENROUTER_MODEL_CATALOG) {
      appendChip(curated.id, curated.label, false);
    }
    for (const customId of extraPinned) {
      const match = findCatalogModel(currentCatalog, customId);
      appendChip(customId, match ? shortLabelFromSlug(match.id) : shortLabelFromSlug(customId), true);
    }

    if (focusedModelId) {
      const restored = chipButtons.get(focusedModelId);
      if (restored && typeof document !== "undefined" && document.activeElement !== restored) {
        restored.focus();
      }
    }

    // Concise amber warning below chips if any enabled chip lacks ZDR / is unverified
    const warnParts: string[] = [];
    if (noZdrEnabledIds.length > 0) {
      warnParts.push(
        `${noZdrEnabledIds.length} enabled ${noZdrEnabledIds.length === 1 ? "model has" : "models have"} no ZDR (${noZdrEnabledIds.join(", ")})`,
      );
    }
    if (unverifiedZdrEnabledIds.length > 0) {
      warnParts.push(
        `${unverifiedZdrEnabledIds.length} unverified for ZDR (${unverifiedZdrEnabledIds.join(", ")})`,
      );
    }
    if (currentZdrOnly && zdrKnown && warnParts.length > 0) {
      zdrChipWarnEl.textContent = `${warnParts.join(" \u00b7 ")} \u2014 outbound requests return HTTP 404 while ZDR is on.`;
      zdrChipWarnEl.hidden = false;
    } else {
      zdrChipWarnEl.hidden = true;
    }
  };

  const update = (state: AppState, writeBusy: boolean): void => {
    const snap = state.snapshot;
    const orCfg = snap?.config.providers.openrouter;
    const configured = orCfg?.api_key_configured === true;
    const apiKeyHint = orCfg?.api_key_hint ?? null;
    const zdrOnly = orCfg?.zdr_only === true;
    const enabledList = orCfg?.enabled_models ?? [...DEFAULT_ENABLED_OPENROUTER_MODELS];
    const enabledSet = new Set(enabledList);

    const draft = state.openrouterApiKeyDraft ?? "";
    const keyEditOpen = state.openrouterKeyEditOpen === true;
    const clearConfirmOpen = state.openrouterClearConfirmOpen === true;
    const saving = state.openrouterSaving === true;
    const testing = state.openrouterTesting === true;
    const clearing = state.openrouterClearing === true;
    const zdrSaving = state.openrouterZdrSaving === true;
    const keyFeedback = state.openrouterKeyFeedback ?? null;
    const modelFeedback = state.openrouterModelFeedback ?? null;
    const keyStatus = state.openrouterKeyStatus ?? snap?.openrouter_key_status ?? null;
    const keyStaleError = state.openrouterKeyStaleError ?? null;
    const catalog = state.openrouterCatalog ?? null;
    const catalogLoading = state.openrouterCatalogLoading === true;
    const catalogError = state.openrouterCatalogError ?? null;
    const catalogNote = state.openrouterCatalogNote ?? null;
    const zdrFetched = state.openrouterZdrFetched === true;
    const zdrError = state.openrouterZdrError ?? null;

    const canCall = state.connected && !state.standalone;
    const hasDraft = draft.trim().length > 0;
    const keyEditVisible = !configured || keyEditOpen;

    currentZdrOnly = zdrOnly;
    currentZdrFetched = zdrFetched;
    currentCanCall = canCall;
    currentWriteBusy = writeBusy;
    currentCatalog = catalog;
    currentEnabledList = enabledList;
    currentEnabledIds = enabledSet;

    // Header status tag
    if (configured) {
      statusTag.className = "tag tag-ok mono";
      statusDot.hidden = false;
      statusText.textContent = apiKeyHint || "Key saved";
    } else {
      statusTag.className = "tag";
      statusDot.hidden = true;
      statusText.textContent = "Not set";
    }

    // Free-tier badge
    if (configured && keyStatus?.is_free_tier === true) {
      const dailyCap = keyStatus.free_model_daily_requests;
      freeTierTag.textContent =
        dailyCap !== null && Number.isFinite(dailyCap)
          ? `Free tier \u00b7 ${dailyCap}/day`
          : "Free tier";
      freeTierTag.hidden = false;
    } else {
      freeTierTag.hidden = true;
    }

    getKeyBtn.hidden = !keyEditVisible;
    testBtn.hidden = keyEditVisible;
    replaceBtn.hidden = keyEditVisible;
    clearBtn.hidden = keyEditVisible;

    // Key row
    keyRow.hidden = !keyEditVisible;
    keyInput.placeholder = configured
      ? "Paste new OpenRouter API key"
      : "Paste OpenRouter API key (sk-or-v1-\u2026)";
    keyInput.disabled = !canCall || saving || clearing;
    if (document.activeElement !== keyInput && keyInput.value !== draft) {
      keyInput.value = draft;
    }

    saveBtn.textContent = saving ? "Saving\u2026" : "Save";
    saveBtn.disabled = !canCall || !hasDraft || writeBusy;
    cancelKeyEditBtn.hidden = !(configured && keyEditOpen);
    cancelKeyEditBtn.disabled = writeBusy;

    testBtn.textContent = testing ? "Testing\u2026" : "Test";
    testBtn.disabled = !canCall || !configured || hasDraft || writeBusy || testing;
    replaceBtn.disabled = !canCall || writeBusy;
    clearBtn.disabled = !canCall || writeBusy;

    clearConfirmRow.hidden = !(clearConfirmOpen && configured && !keyEditOpen);
    confirmClearBtn.textContent = clearing ? "Clearing\u2026" : "Confirm clear";
    confirmClearBtn.disabled = !canCall || writeBusy;
    cancelClearBtn.disabled = writeBusy;

    if (keyFeedback) {
      if (keyFeedback.tone === "err") {
        keyInlineFeedbackEl.hidden = true;
        keyFeedbackEl.className = `status-line ${keyFeedback.tone}`;
        keyFeedbackEl.textContent = keyFeedback.text;
        keyFeedbackEl.hidden = false;
      } else {
        keyInlineFeedbackEl.className = `prov-inline-status ${keyFeedback.tone}`;
        keyInlineFeedbackEl.textContent = keyFeedback.text;
        keyInlineFeedbackEl.hidden = false;
        keyFeedbackEl.hidden = true;
      }
    } else {
      keyInlineFeedbackEl.hidden = true;
      keyFeedbackEl.hidden = true;
    }

    unconfiguredNoteEl.hidden = configured;

    // Spend & credit limit strip
    limitsView.update(
      configured &&
        state.sidecarStatus !== "session_expired" &&
        state.sidecarStatus !== "disconnected",
      keyStatus,
      keyStaleError,
    );

    // Tier 3 ZDR switch section
    zdrSec.hidden = !configured;
    if (configured) {
      zdrSub.className = zdrOnly ? "or-zdr-sub is-active" : "or-zdr-sub";
      zdrSub.textContent = zdrOnly ? ZDR_SUBTITLE_ON : ZDR_SUBTITLE_OFF;
      zdrSwitch.setAttribute("aria-checked", String(zdrOnly));
      zdrSwitch.disabled = !canCall || writeBusy || zdrSaving;

      const coldStartOutage = zdrOnly && catalog !== null && !zdrFetched;
      zdrBanner.hidden = !coldStartOutage;
      zdrBannerRetryBtn.disabled = !canCall || catalogLoading;

      const warmStale = zdrOnly && zdrFetched && Boolean(zdrError);
      zdrStaleNote.hidden = !warmStale;
    } else {
      zdrBanner.hidden = true;
      zdrStaleNote.hidden = true;
      searchTray.close();
    }

    // Enabled models section
    modSec.hidden = !configured;
    if (!configured) {
      tooltip.hideIfInside(chipStrip);
      chipButtons.clear();
      lastChipSig = "";
      return;
    }

    const enabledCount = enabledSet.size;
    modelCountEl.classList.toggle("ok", enabledCount > 0 && modelFeedback?.tone === "ok");
    modelCountEl.textContent =
      enabledCount > 0 && modelFeedback?.tone === "ok"
        ? modelFeedback.text
        : `${enabledCount} enabled`;
    catalogSyncBtn.disabled = !canCall || catalogLoading;

    const catalogSig = computeCatalogSig(catalog);
    const extraPinnedIds = enabledList.filter((id) => !curatedCatalogIds.has(id));
    const chipIds = [
      ...CURATED_OPENROUTER_MODEL_CATALOG.map((m) => m.id),
      ...extraPinnedIds,
    ];
    const chipSig = JSON.stringify([
      chipIds,
      chipIds.map((id) => chipBadgeKind(id, enabledSet.has(id))),
      zdrOnly,
      zdrFetched,
      catalogSig,
    ]);
    if (chipSig !== lastChipSig) {
      lastChipSig = chipSig;
      renderChipStrip();
    } else {
      syncChipStates();
    }

    zeroModelsBox.hidden = enabledCount > 0;
    restoreDefaultsBtn.disabled = !canCall || writeBusy;

    if (enabledCount > 0 && modelFeedback && modelFeedback.tone !== "ok") {
      modelFeedbackEl.className = `status-line ${modelFeedback.tone}`;
      modelFeedbackEl.textContent = modelFeedback.text;
      modelFeedbackEl.hidden = false;
    } else {
      modelFeedbackEl.hidden = true;
    }

    if (catalogError && !searchTray.isOpen()) {
      catalogNoteEl.className = "status-line warn";
      catalogNoteEl.textContent = catalogError;
      catalogNoteEl.hidden = false;
    } else if (catalogNote) {
      catalogNoteEl.className = "status-line";
      catalogNoteEl.textContent = catalogNote;
      catalogNoteEl.hidden = false;
    } else {
      catalogNoteEl.hidden = true;
    }

    searchTray.update({
      canCall,
      writeBusy,
      zdrOnly,
      zdrFetched,
      zdrError,
      catalog,
      catalogLoading,
      catalogError,
      totalCount: state.openrouterCatalogTotalCount ?? 0,
      codingReadyCount: state.openrouterCatalogCodingReadyCount ?? 0,
      enabledIds: enabledSet,
      enabledList,
      catalogSig,
    });
  };

  return {
    root: card,
    update,
    clearKeyInputDom: () => {
      keyInput.value = "";
    },
    focusKeyInput: () => {
      keyInput.focus();
    },
    closeTray: () => searchTray.close(),
    destroy: () => {
      limitsView.destroy();
      searchTray.destroy();
      chipButtons.clear();
      hideQuotaPopoverIfInside(card);
      tooltip.hideIfInside(card);
    },
  };
}
