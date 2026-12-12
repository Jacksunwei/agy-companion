import {
  attachFloatingPopoverEvents,
  hideQuotaPopover,
  hideQuotaPopoverIfInside,
} from "./codex_limits.ts";
import {
  createIcon,
  el,
  svgEl,
  type TooltipContent,
  type TooltipController,
} from "./dom.ts";
import { createOpenRouterLimitsView } from "./openrouter_limits.ts";
import { getModelListPrice } from "./pricing.ts";
import {
  CURATED_OPENROUTER_MODEL_CATALOG,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
} from "./catalogs.ts";
import type {
  AppState,
  CodingFilterReason,
  OpenRouterModelInfo,
} from "./types.ts";

export const OPENROUTER_KEY_PORTAL_URL = "https://openrouter.ai/keys";
export const OPENROUTER_KEY_PORTAL_DISPLAY = "openrouter.ai/keys";

export const ZDR_SUBTITLE_OFF = "Standard & ZDR endpoints";
export const ZDR_SUBTITLE_ON = "Enforces ZDR on requests \u00b7 blocks non-ZDR models";

export type OpenRouterCatalogScopeUi = "coding" | "all";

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

const MAX_TRAY_RESULTS = 40;

const CODING_REASON_LABELS: Readonly<Record<CodingFilterReason, string>> = {
  non_text_input: "No text in",
  non_text_output: "Image/Audio/Video out",
  no_tools: "No tools",
  low_context: "<64k ctx",
  low_max_output: "<8k out",
  dynamic_router: "Meta-router",
  batch_only: "Batch queue",
  web_search_surcharge: "Web search $",
  non_coding_specialty: "Utility",
};

export function formatOpenRouterCodingReason(reason: CodingFilterReason): string {
  return CODING_REASON_LABELS[reason];
}

export function hasColonModifier(id: string, modifier: string): boolean {
  const target = modifier.toLowerCase();
  return id
    .split(":")
    .slice(1)
    .some((part) => part.toLowerCase() === target);
}

/** Matches `crates/companion-core/src/models/openrouter.rs::validate_openrouter_model_id`. */
export function isValidOpenRouterSlug(raw: string): boolean {
  const s = raw.trim();
  if (s.length < 3 || s.length > 160) return false;
  if (s.includes("..") || !/^[a-zA-Z0-9._:/-]+$/.test(s)) return false;
  const parts = s.split("/");
  if (parts.length !== 2) return false;
  const [org, model] = parts;
  if (!/^[a-zA-Z0-9](?:[a-zA-Z0-9._-]*[a-zA-Z0-9])?$/.test(org)) return false;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._:-]*$/.test(model)) return false;
  if (model.endsWith(":") || model.includes("::")) return false;
  return true;
}

export function isFreeOpenRouterModel(model: OpenRouterModelInfo): boolean {
  return model.pricing.prompt === 0 && model.pricing.completion === 0;
}

export function hasCacheReadDiscount(model: OpenRouterModelInfo): boolean {
  return (
    model.pricing.input_cache_read !== null &&
    model.pricing.prompt !== null &&
    model.pricing.input_cache_read < model.pricing.prompt
  );
}

export interface OpenRouterFilterOptions {
  vision: boolean;
  zdr: boolean;
  free: boolean;
  zdrFetched: boolean;
}

export interface FilteredOpenRouterCatalog {
  visible: OpenRouterModelInfo[];
  hiddenCount: number;
  totalMatches: number;
}

export function filterOpenRouterCatalog(
  catalog: ReadonlyArray<OpenRouterModelInfo>,
  query: string,
  scope: OpenRouterCatalogScopeUi,
  filters: OpenRouterFilterOptions,
): FilteredOpenRouterCatalog {
  const q = query.trim().toLowerCase();
  const matchesQuery = (m: OpenRouterModelInfo): boolean => {
    if (!q) return true;
    const isFree = isFreeOpenRouterModel(m);
    const isTee = hasColonModifier(m.id, "tee");
    return (
      m.id.toLowerCase().includes(q) ||
      m.name.toLowerCase().includes(q) ||
      (q === ":free" && isFree) ||
      (q === "free" && isFree) ||
      (q === ":tee" && isTee)
    );
  };

  const matchesExtra = (m: OpenRouterModelInfo): boolean => {
    if (filters.vision && !m.supports_vision) return false;
    if (filters.zdr && filters.zdrFetched && !m.zdr_supported) return false;
    if (filters.free && !isFreeOpenRouterModel(m)) return false;
    return true;
  };

  const allMatches = catalog.filter((m) => matchesQuery(m) && matchesExtra(m));
  const visible =
    scope === "coding" ? allMatches.filter((m) => m.coding_ready) : allMatches;
  const hiddenCount = scope === "coding" ? allMatches.length - visible.length : 0;
  return {
    visible,
    hiddenCount,
    totalMatches: allMatches.length,
  };
}

function createSearchSvg(): SVGElement {
  const s = svgEl("svg", { viewBox: "0 0 16 16", "aria-hidden": "true", focusable: "false" });
  s.append(
    svgEl("circle", { cx: 7, cy: 7, r: 4.5 }),
    svgEl("line", { x1: 10.6, y1: 10.6, x2: 14, y2: 14 }),
  );
  return s;
}

function formatCtx(ctx: number | null | undefined): string {
  if (!ctx || !Number.isFinite(ctx) || ctx <= 0) return "\u2014";
  if (ctx >= 1_000_000) {
    const m = ctx / 1_000_000;
    return `${m % 1 === 0 ? m.toFixed(0) : m.toFixed(2).replace(/0$/, "")}M`;
  }
  return `${Math.round(ctx / 1000)}k`;
}

function formatRatePerM(perTokenUsd: number): string {
  const perM = perTokenUsd * 1_000_000;
  if (perM < 0.01 && perM > 0) return "<$0.01";
  if (perM < 1) return `$${perM.toFixed(2)}`;
  return `$${Number.isInteger(perM) ? perM.toFixed(0) : perM.toFixed(2)}`;
}

function formatModelPriceSummary(model: OpenRouterModelInfo): string {
  if (isFreeOpenRouterModel(model)) return "Free";
  if (model.pricing.prompt === null || model.pricing.completion === null) {
    return "Dynamic";
  }
  return `${formatRatePerM(model.pricing.prompt)}/${formatRatePerM(model.pricing.completion)}`;
}

function shortLabelFromSlug(slug: string): string {
  const idx = slug.indexOf("/");
  return idx >= 0 ? slug.slice(idx + 1) : slug;
}

function buildPopoverNodes(
  title: string,
  badge: string,
  tone: "" | "is-warn" | "is-danger" | "is-disabled",
  lines: ReadonlyArray<string>,
): HTMLElement[] {
  const hdr = el("div", "quota-pop-hdr");
  hdr.append(
    el("span", null, title),
    el("span", tone ? `quota-pop-pct ${tone}` : "quota-pop-pct", badge),
  );
  const nodes: HTMLElement[] = [hdr];
  for (const line of lines) {
    if (line.trim().length > 0) {
      nodes.push(el("p", "quota-pop-detail", line));
    }
  }
  return nodes;
}

function getZdrPolicyPopoverLines(): string[] {
  return [
    "Routes only to zero-retention endpoints and blocks non-ZDR or :free models.",
    "ZDR = zero storage; ZDR* = abuse checks only (no training). BYOK requires enabling ZDR on your key in OpenRouter.",
  ];
}

function getZdrStarPopoverLines(): string[] {
  return [
    "Safety-retention only: no training, but abuse-prevention checks may retain prompts.",
    "Allowed on standard OpenRouter accounts; Enterprise strict-ZDR accounts block it.",
  ];
}

const OPENROUTER_PUBLISHER_MAP: Readonly<Record<string, string>> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
  google: "Google",
  deepseek: "DeepSeek",
  moonshotai: "Moonshot AI",
  "z-ai": "Z.ai",
  qwen: "Qwen",
  "x-ai": "xAI",
  "meta-llama": "Meta",
  mistralai: "Mistral",
  minimax: "MiniMax",
};

export function deriveOpenRouterPublisher(modelId: string): string | null {
  const slashIdx = modelId.indexOf("/");
  if (slashIdx <= 0) return null;
  const org = modelId.slice(0, slashIdx).trim().toLowerCase();
  if (!org) return null;
  const mapped = OPENROUTER_PUBLISHER_MAP[org];
  if (mapped) return mapped;
  const titled = org
    .split(/[-_.]+/)
    .filter((part) => part.length > 0)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
  return titled || null;
}

function formatContextLabel(ctx: number | null | undefined): string | null {
  if (!ctx || !Number.isFinite(ctx) || ctx <= 0) return null;
  if (ctx >= 1_000_000) {
    const m = (ctx / 1_000_000).toFixed(2).replace(/\.?0+$/, "");
    return `${m}M context`;
  }
  if (ctx >= 1_000) {
    return `${Math.round(ctx / 1_000)}K context`;
  }
  return `${Math.round(ctx)} context`;
}

function resolveOpenRouterTooltipPrice(
  id: string,
  catalogMatch: OpenRouterModelInfo | null,
): TooltipContent["price"] {
  const priced = getModelListPrice(id);
  if (priced) return priced;
  if (!catalogMatch) return null;
  const { prompt, completion, input_cache_read } = catalogMatch.pricing;
  if (
    prompt === null ||
    completion === null ||
    !Number.isFinite(prompt) ||
    !Number.isFinite(completion) ||
    prompt < 0 ||
    completion < 0
  ) {
    return null;
  }
  const inputPerM = prompt * 1_000_000;
  const outputPerM = completion * 1_000_000;
  const cachedPerM =
    input_cache_read !== null && Number.isFinite(input_cache_read) && input_cache_read >= 0
      ? input_cache_read * 1_000_000
      : inputPerM;
  return { inputPerM, cachedPerM, outputPerM };
}

function buildOpenRouterChipTooltip(
  id: string,
  label: string,
  catalogMatch: OpenRouterModelInfo | null,
  zdrKnown: boolean,
): TooltipContent {
  const curated = CURATED_OPENROUTER_MODEL_CATALOG.find((c) => c.id === id) ?? null;
  const publisher = curated?.publisher ?? deriveOpenRouterPublisher(id);
  const desc = curated?.desc ?? "Served via OpenRouter.";
  const isFreeSlug = hasColonModifier(id, "free");
  const price = resolveOpenRouterTooltipPrice(id, catalogMatch);

  let meta: string;
  if (catalogMatch) {
    const parts: string[] = [];
    const ctxLabel = formatContextLabel(
      catalogMatch.context_length ?? getModelListPrice(id)?.contextWindow,
    );
    if (ctxLabel) parts.push(ctxLabel);
    if (catalogMatch.supports_vision) parts.push("Vision");
    if (catalogMatch.supports_reasoning) parts.push("Thinking");
    if (zdrKnown && catalogMatch.zdr_supported) {
      parts.push(catalogMatch.zdr_strict ? "ZDR" : "ZDR*");
    }
    if (isFreeSlug || isFreeOpenRouterModel(catalogMatch)) parts.push("Free");
    parts.push("OpenRouter");
    meta = parts.join(" \u00b7 ");
  } else if (curated) {
    meta = curated.meta;
  } else {
    const parts: string[] = [];
    const ctxLabel = formatContextLabel(getModelListPrice(id)?.contextWindow);
    if (ctxLabel) parts.push(ctxLabel);
    if (isFreeSlug) parts.push("Free");
    parts.push("OpenRouter");
    meta = parts.join(" \u00b7 ");
  }

  return {
    title: label,
    badge: id,
    publisher,
    desc,
    meta,
    price,
  };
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

  const zdrSwitch = el("button", "or-switch");
  zdrSwitch.id = "or-zdr-switch";
  zdrSwitch.type = "button";
  zdrSwitch.setAttribute("role", "switch");
  zdrSwitch.setAttribute("aria-labelledby", "or-zdr-label");
  zdrSwitch.setAttribute("aria-checked", "false");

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

  // Option A+ Inline Search & Auto Flip-Above Flex-Column Tray
  const searchWrap = el("div", "or-search-wrap");
  const searchBox = el("div", "or-search-box");
  const searchIc = el("span", "or-search-ic");
  searchIc.append(createSearchSvg());

  const searchInp = el("input", "inp or-search-inp");
  searchInp.id = "or-inline-search";
  searchInp.type = "text";
  searchInp.autocomplete = "off";
  searchInp.spellcheck = false;
  searchInp.setAttribute("role", "combobox");
  searchInp.setAttribute("aria-label", "Search OpenRouter models");
  searchInp.setAttribute("aria-autocomplete", "list");
  searchInp.setAttribute("aria-controls", "or-search-listbox");
  searchInp.setAttribute("aria-expanded", "false");

  const clearQueryBtn = el("button", "or-clear-q", "\u00d7");
  clearQueryBtn.type = "button";
  clearQueryBtn.title = "Clear search & filters";
  clearQueryBtn.setAttribute("aria-label", "Clear search and filters");
  clearQueryBtn.hidden = true;

  searchBox.append(searchIc, searchInp, clearQueryBtn);

  const tray = el("div", "or-tray is-below");
  tray.hidden = true;

  searchWrap.append(searchBox, tray);
  modSec.append(searchWrap);
  card.append(modSec);

  // Local controller state (preserved across 10s snapshot polls)
  let currentZdrOnly = false;
  let currentZdrFetched = false;
  let currentCanCall = false;
  let currentWriteBusy = false;
  let currentCatalog: ReadonlyArray<OpenRouterModelInfo> | null = null;
  let currentCatalogLoading = false;
  let currentCatalogError: string | null = null;
  let currentZdrError: string | null = null;
  let currentTotalCount = 0;
  let currentCodingReadyCount = 0;
  let currentEnabledIds = new Set<string>(DEFAULT_ENABLED_OPENROUTER_MODELS);
  let currentEnabledList: string[] = [...DEFAULT_ENABLED_OPENROUTER_MODELS];
  const chipButtons = new Map<string, HTMLButtonElement>();

  let prevZdrOnly = false;
  let prevZdrFetched = false;
  let scope: OpenRouterCatalogScopeUi = "coding";
  let query = "";
  let visionOnly = false;
  let zdrFilter = false;
  let freeOnly = false;
  let trayOpen = false;
  let lastTrayAbove = false;
  let activeIdx = 0;
  let currentSlice: OpenRouterModelInfo[] = [];
  let lastChipSig = "";
  let lastTraySig = "";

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
      freeOnly = false;
    }
    actions.onToggleOpenRouterZdr(nextZdr);
  });

  const hasActiveLocalFilters = (): boolean =>
    query.length > 0 || visionOnly || zdrFilter || freeOnly;

  const updateSearchPlaceholder = (): void => {
    const codingCount =
      currentCodingReadyCount > 0
        ? currentCodingReadyCount
        : currentCatalog !== null
          ? currentCatalog.filter((m) => m.coding_ready).length
          : 0;
    const totalCount =
      currentTotalCount > 0
        ? currentTotalCount
        : currentCatalog !== null
          ? currentCatalog.length
          : 0;
    if (scope === "coding") {
      searchInp.placeholder =
        codingCount > 0
          ? `Search ${codingCount} coding models or paste org/model\u2026`
          : "Search coding models or paste org/model\u2026";
    } else {
      searchInp.placeholder =
        totalCount > 0
          ? `Search all ${totalCount} OpenRouter models or paste org/model\u2026`
          : "Search OpenRouter models or paste org/model\u2026";
    }
  };

  const repositionTray = (): void => {
    if (!trayOpen || tray.hidden) return;
    const scrollContainer = card.closest(".pane-scroll");
    const winH =
      typeof window !== "undefined" && Number.isFinite(window.innerHeight) && window.innerHeight > 0
        ? window.innerHeight
        : 768;
    const scrollRect = scrollContainer
      ? scrollContainer.getBoundingClientRect()
      : { top: 0, bottom: winH };
    const boxRect = searchBox.getBoundingClientRect();
    const spaceBelow = Math.max(0, scrollRect.bottom - boxRect.bottom);
    const spaceAbove = Math.max(0, boxRect.top - scrollRect.top);

    const placeAbove = lastTrayAbove
      ? !(spaceBelow >= 264 || spaceAbove < spaceBelow - 16)
      : spaceBelow < 240 && spaceAbove > spaceBelow;

    lastTrayAbove = placeAbove;
    tray.classList.toggle("is-above", placeAbove);
    tray.classList.toggle("is-below", !placeAbove);

    const availSpace = placeAbove ? spaceAbove : spaceBelow;
    const cappedMax = Math.min(310, Math.max(140, Math.floor(availSpace - 12)));
    tray.style.maxHeight = `${cappedMax}px`;
  };

  const setTrayVisibility = (open: boolean): void => {
    const wasOpen = trayOpen;
    trayOpen = open;
    if (!open) {
      lastTrayAbove = false;
      hideQuotaPopoverIfInside(tray);
      lastTraySig = "";
    }
    tray.hidden = !open;
    searchInp.setAttribute("aria-expanded", String(open));
    if (open) {
      if (!wasOpen) {
        lastTraySig = currentTraySig();
      }
      repositionTray();
    }
  };

  const findCatalogModel = (id: string): OpenRouterModelInfo | null => {
    if (!currentCatalog) return null;
    const lower = id.trim().toLowerCase();
    return currentCatalog.find((m) => m.id.toLowerCase() === lower) ?? null;
  };

  const focusSearchEnd = (): void => {
    searchInp.focus();
    if (typeof searchInp.setSelectionRange === "function") {
      const len = searchInp.value.length;
      searchInp.setSelectionRange(len, len);
    }
  };

  const buildResultRow = (
    m: OpenRouterModelInfo,
    isActive: boolean,
  ): HTMLElement => {
    const enabled = currentEnabledIds.has(m.id);
    const row = el("div", isActive ? "or-row is-active" : "or-row");
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(isActive));
    row.dataset.modelId = m.id;

    const main = el("div", "or-row-main");
    const top = el("div", "or-row-top");
    const idSpan = el("span", "or-row-id", m.id);
    attachFloatingPopoverEvents(idSpan, () => {
      const zdrLine = !currentZdrFetched
        ? "ZDR status: unknown (/endpoints/zdr unavailable)"
        : m.zdr_strict
          ? "ZDR: Strict Zero Data Retention endpoints available"
          : m.zdr_supported
            ? "ZDR*: Safety-retention ZDR endpoints only (0 strict)"
            : "ZDR: 0 ZDR endpoints";
      const lines = [
        `${formatCtx(m.context_length)} context${m.max_output_tokens ? ` \u00b7 ${formatCtx(m.max_output_tokens)} max out` : ""}`,
        `Input: ${m.supports_vision ? "Text + Image (Vision)" : "Text-only (no image paste)"}${m.supports_reasoning ? " \u00b7 Reasoning" : ""}`,
        hasCacheReadDiscount(m)
          ? "Prompt cache read discount supported"
          : "No prompt cache read discount",
        zdrLine,
      ];
      return buildPopoverNodes(
        m.name,
        formatModelPriceSummary(m),
        !m.coding_ready ? "is-warn" : "",
        lines,
      );
    });
    top.append(idSpan);
    main.append(top);

    const meta = el("div", "or-row-meta");
    meta.append(
      el("span", null, formatCtx(m.context_length)),
      el("span", null, "\u00b7"),
      el("span", null, formatModelPriceSummary(m)),
    );

    const badges = el("span", "or-row-badges");
    if (isFreeOpenRouterModel(m)) {
      badges.append(el("span", "or-mini-badge is-free", "Free"));
    }
    if (currentZdrFetched) {
      if (m.zdr_strict) {
        const zb = el("span", "or-mini-badge is-zdr", "ZDR");
        zb.title = "Strict Zero Data Retention endpoints available";
        badges.append(zb);
      } else if (m.zdr_supported) {
        const zsb = el("span", "or-mini-badge is-zdr-star", "ZDR*");
        zsb.setAttribute("tabindex", "0");
        attachFloatingPopoverEvents(zsb, () =>
          buildPopoverNodes(`${m.name} \u2014 ZDR*`, "Safety Retention", "", getZdrStarPopoverLines()),
        );
        badges.append(zsb);
      }
    }
    if (hasColonModifier(m.id, "tee")) {
      badges.append(el("span", "or-mini-badge is-tee", "TEE"));
    }
    if (m.supports_vision) {
      badges.append(el("span", "or-mini-badge", "Vision"));
    } else if (m.coding_ready) {
      const tb = el("span", "or-mini-badge is-muted", "Text-only");
      tb.title = "Does not accept image input (screenshots / mockups)";
      badges.append(tb);
    }
    if (m.supports_reasoning) {
      badges.append(el("span", "or-mini-badge", "Think"));
    }
    if (!m.coding_ready) {
      for (const reason of m.coding_filter_reasons) {
        badges.append(
          el("span", "or-mini-badge is-warn", `\u26a0 ${formatOpenRouterCodingReason(reason)}`),
        );
      }
    }
    meta.append(badges);
    main.append(meta);

    const btn = el(
      "button",
      enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
      enabled ? "\u2713 Added" : "+ Add",
    );
    btn.type = "button";
    btn.disabled = !currentCanCall || currentWriteBusy;
    btn.addEventListener("mousedown", (e) => e.preventDefault());
    btn.addEventListener("click", () => {
      if (!currentCanCall || currentWriteBusy) return;
      hideQuotaPopover();
      actions.onToggleOpenRouterModel(m.id);
    });

    row.append(main, btn);
    return row;
  };

  const buildCustomSlugFallbackRow = (
    rawQuery: string,
    effectiveZdr: boolean,
    effectiveFree: boolean,
  ): HTMLElement | null => {
    const trimmed = rawQuery.trim();
    if (!isValidOpenRouterSlug(trimmed)) return null;

    const known = findCatalogModel(trimmed);
    const canonicalId = known ? known.id : trimmed;
    const enabled = currentEnabledIds.has(canonicalId);

    if (known) {
      const hiddenByCoding = scope === "coding" && !known.coding_ready;
      const hiddenByZdr = effectiveZdr && currentZdrFetched && !known.zdr_supported;
      const hiddenByVision = visionOnly && !known.supports_vision;
      const hiddenByFree = effectiveFree && !isFreeOpenRouterModel(known);
      if (!hiddenByCoding && !hiddenByZdr && !hiddenByVision && !hiddenByFree) {
        return null;
      }

      const row = el("div", "or-row");
      const main = el("div", "or-row-main");
      const top = el("div", "or-row-top");
      top.append(el("span", "or-row-id", canonicalId));
      main.append(top);

      const hiddenReasons: string[] = [];
      if (hiddenByCoding) hiddenReasons.push("Coding-ready");
      if (hiddenByZdr) hiddenReasons.push("ZDR");
      if (hiddenByVision) hiddenReasons.push("Vision (Text-only)");
      if (hiddenByFree) hiddenReasons.push(":free");

      const meta = el("div", "or-row-meta");
      meta.append(
        el(
          "span",
          null,
          `${formatCtx(known.context_length)} \u00b7 ${formatModelPriceSummary(known)} \u00b7 Hidden by ${hiddenReasons.join(" & ")} filter`,
        ),
      );

      const badges = el("span", "or-row-badges");
      if (isFreeOpenRouterModel(known)) {
        badges.append(el("span", "or-mini-badge is-free", "Free"));
      }
      if (currentZdrFetched) {
        if (known.zdr_strict) {
          badges.append(el("span", "or-mini-badge is-zdr", "ZDR"));
        } else if (known.zdr_supported) {
          badges.append(el("span", "or-mini-badge is-zdr-star", "ZDR*"));
        }
      }
      if (!known.coding_ready) {
        for (const r of known.coding_filter_reasons) {
          badges.append(
            el("span", "or-mini-badge is-warn", `\u26a0 ${formatOpenRouterCodingReason(r)}`),
          );
        }
      }
      if (effectiveZdr && currentZdrFetched && !known.zdr_supported) {
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 No ZDR"));
      }
      if (badges.childNodes.length > 0) meta.append(badges);
      main.append(meta);

      const btn = el(
        "button",
        enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
        enabled ? "\u2713 Added" : "+ Add anyway",
      );
      btn.type = "button";
      btn.disabled = !currentCanCall || currentWriteBusy;
      btn.addEventListener("mousedown", (e) => e.preventDefault());
      btn.addEventListener("click", () => {
        if (!currentCanCall || currentWriteBusy) return;
        hideQuotaPopover();
        actions.onToggleOpenRouterModel(canonicalId);
      });

      row.append(main, btn);
      return row;
    }

    // Uncached custom slug
    const isFreeSlug = hasColonModifier(canonicalId, "free");
    const row = el("div", "or-row");
    const main = el("div", "or-row-main");
    const top = el("div", "or-row-top");
    top.append(el("span", "or-row-id", canonicalId));
    main.append(top);

    const meta = el("div", "or-row-meta");
    const badges = el("span", "or-row-badges");
    if (effectiveZdr) {
      if (isFreeSlug) {
        meta.append(
          el(
            "span",
            null,
            "Not in cached catalog \u00b7 :free models have no ZDR endpoints and will return HTTP 404 while ZDR is on",
          ),
        );
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 No ZDR (:free)"));
      } else {
        meta.append(
          el(
            "span",
            null,
            "Not in cached catalog \u00b7 outbound requests enforce ZDR and will return HTTP 404 if no ZDR endpoint exists",
          ),
        );
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 ZDR unverified"));
      }
    } else {
      meta.append(el("span", null, "Custom model ID \u00b7 not in cached catalog"));
    }

    if (canonicalId.toLowerCase().startsWith("openrouter/")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Meta-router"));
    }
    if (hasColonModifier(canonicalId, "online")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Web search $"));
    }
    if (hasColonModifier(canonicalId, "batch")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Batch queue"));
    }
    if (badges.childNodes.length > 0) meta.append(badges);
    main.append(meta);

    const btn = el(
      "button",
      enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
      enabled ? "\u2713 Added" : "+ Add custom",
    );
    btn.type = "button";
    btn.disabled = !currentCanCall || currentWriteBusy;
    btn.addEventListener("mousedown", (e) => e.preventDefault());
    btn.addEventListener("click", () => {
      if (!currentCanCall || currentWriteBusy) return;
      hideQuotaPopover();
      actions.onToggleOpenRouterModel(canonicalId);
    });

    row.append(main, btn);
    return row;
  };

  const renderTrayBody = (scrollMode: "reset" | "keep" | "scroll-active"): void => {
    hideQuotaPopoverIfInside(tray);
    const prevList = tray.querySelector(".or-results") as HTMLElement | null;
    const prevListScrollTop = prevList ? prevList.scrollTop : 0;

    tray.replaceChildren();
    clearQueryBtn.hidden = !hasActiveLocalFilters();
    updateSearchPlaceholder();

    const zdrOutage = currentCatalog !== null && !currentZdrFetched;
    const zdrLocked = currentZdrOnly && currentZdrFetched;
    const effectiveZdr = currentZdrFetched && (currentZdrOnly || zdrFilter);
    const freeDisabled = effectiveZdr;
    const effectiveFree = !freeDisabled && freeOnly;

    // Non-overlapping flex-column header bar (.or-tray-bar { flex: none })
    const bar = el("div", "or-tray-bar");

    const seg = el("div", "or-scope-seg");
    seg.setAttribute("role", "group");
    seg.setAttribute("aria-label", "Catalog filter scope");

    const codingCount =
      currentCodingReadyCount > 0
        ? currentCodingReadyCount
        : currentCatalog !== null
          ? currentCatalog.filter((m) => m.coding_ready).length
          : 0;
    const totalCount =
      currentTotalCount > 0
        ? currentTotalCount
        : currentCatalog !== null
          ? currentCatalog.length
          : 0;

    const codingBtn = el(
      "button",
      null,
      codingCount > 0 ? `Coding-ready ${codingCount}` : "Coding-ready",
    );
    codingBtn.type = "button";
    codingBtn.dataset.scope = "coding";
    codingBtn.setAttribute("aria-pressed", String(scope === "coding"));
    codingBtn.addEventListener("mousedown", (e) => e.preventDefault());
    codingBtn.addEventListener("click", () => {
      scope = "coding";
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const allBtn = el("button", null, totalCount > 0 ? `All ${totalCount}` : "All");
    allBtn.type = "button";
    allBtn.dataset.scope = "all";
    allBtn.setAttribute("aria-pressed", String(scope === "all"));
    allBtn.addEventListener("mousedown", (e) => e.preventDefault());
    allBtn.addEventListener("click", () => {
      scope = "all";
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    seg.append(codingBtn, allBtn);

    const pills = el("div", "or-tray-pills");

    const visionBtn = el("button", "or-pill", "Vision");
    visionBtn.type = "button";
    visionBtn.dataset.pill = "vision";
    visionBtn.title = "Filter models accepting image input";
    visionBtn.setAttribute("aria-pressed", String(visionOnly));
    visionBtn.addEventListener("mousedown", (e) => e.preventDefault());
    visionBtn.addEventListener("click", () => {
      visionOnly = !visionOnly;
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const zdrBtn = el(
      "button",
      zdrLocked ? "or-pill is-zdr-locked" : "or-pill",
      zdrLocked ? "\ud83d\udd12 ZDR" : "ZDR",
    );
    zdrBtn.type = "button";
    zdrBtn.dataset.pill = "zdr";
    zdrBtn.setAttribute("aria-pressed", String(effectiveZdr));
    if (!currentZdrFetched) {
      zdrBtn.disabled = true;
      zdrBtn.title = "ZDR endpoint list unavailable";
    } else if (zdrLocked) {
      zdrBtn.setAttribute("aria-disabled", "true");
      zdrBtn.title = "Enforced by Zero Data Retention setting above \u2014 turn off ZDR above to unlock";
    } else {
      zdrBtn.title = "Filter models with active ZDR endpoints";
    }
    zdrBtn.addEventListener("mousedown", (e) => e.preventDefault());
    zdrBtn.addEventListener("click", () => {
      if (!currentZdrFetched || zdrLocked) return;
      zdrFilter = !zdrFilter;
      if (zdrFilter) {
        freeOnly = false;
      }
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const freeBtn = el("button", "or-pill", ":free");
    freeBtn.type = "button";
    freeBtn.dataset.pill = "free";
    freeBtn.disabled = freeDisabled;
    freeBtn.setAttribute("aria-pressed", String(effectiveFree));
    freeBtn.title = freeDisabled
      ? "No :free coding models support ZDR"
      : "Filter free coding models ($0/$0)";
    freeBtn.addEventListener("mousedown", (e) => e.preventDefault());
    freeBtn.addEventListener("click", () => {
      if (freeDisabled) return;
      freeOnly = !freeOnly;
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    pills.append(visionBtn, zdrBtn, freeBtn);
    bar.append(seg, pills);
    tray.append(bar);

    // Optional ZDR tip / cold-start outage notice inside tray (flex: none)
    if (zdrOutage) {
      const tip = el("div", "or-zdr-tip is-warn");
      tip.append(
        el(
          "span",
          null,
          currentZdrOnly
            ? "ZDR endpoint list unavailable \u2014 outbound requests still enforce ZDR"
            : "ZDR endpoint list unavailable \u2014 ZDR badges & filter paused",
        ),
      );
      const retryBtn = el("button", "lnk", "Retry");
      retryBtn.type = "button";
      retryBtn.disabled = !currentCanCall || currentCatalogLoading;
      retryBtn.addEventListener("mousedown", (e) => e.preventDefault());
      retryBtn.addEventListener("click", () => actions.onRefreshOpenRouterCatalog());
      tip.append(retryBtn);
      tray.append(tip);
    } else if (!currentZdrOnly && zdrFilter && currentZdrFetched) {
      const tip = el("div", "or-zdr-tip");
      tip.append(
        el(
          "span",
          null,
          "Filter only \u2014 turn on Zero Data Retention above to enforce ZDR on requests.",
        ),
      );
      const enableZdrBtn = el("button", "lnk", "Enable ZDR");
      enableZdrBtn.type = "button";
      enableZdrBtn.disabled = !currentCanCall || currentWriteBusy;
      enableZdrBtn.addEventListener("mousedown", (e) => e.preventDefault());
      enableZdrBtn.addEventListener("click", () => {
        freeOnly = false;
        actions.onToggleOpenRouterZdr(true);
      });
      tip.append(enableZdrBtn);
      tray.append(tip);
    }

    const list = el("div", "or-results");
    list.id = "or-search-listbox";
    list.setAttribute("role", "listbox");

    let activeRowEl: HTMLElement | null = null;
    let hiddenCount = 0;

    if (currentCatalog === null) {
      currentSlice = [];
      if (currentCatalogLoading) {
        list.append(el("div", "or-empty-msg", "Loading OpenRouter catalog\u2026"));
      } else if (currentCatalogError) {
        const errMsg = el("div", "or-empty-msg", currentCatalogError);
        list.append(errMsg);
      } else {
        list.append(el("div", "or-empty-msg", "Catalog not loaded yet."));
      }
      const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
      if (fallbackRow) list.append(fallbackRow);
    } else {
      const filtered = filterOpenRouterCatalog(currentCatalog, query, scope, {
        vision: visionOnly,
        zdr: effectiveZdr,
        free: effectiveFree,
        zdrFetched: currentZdrFetched,
      });
      hiddenCount = filtered.hiddenCount;
      currentSlice = filtered.visible.slice(0, MAX_TRAY_RESULTS);
      if (activeIdx >= currentSlice.length) {
        activeIdx = 0;
      }

      if (currentSlice.length > 0) {
        currentSlice.forEach((m, idx) => {
          const rowEl = buildResultRow(m, idx === activeIdx);
          if (idx === activeIdx) activeRowEl = rowEl;
          list.append(rowEl);
        });
      } else {
        const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
        if (fallbackRow) {
          list.append(fallbackRow);
        } else {
          const trimmedQ = query.trim();
          list.append(
            el(
              "div",
              "or-empty-msg",
              trimmedQ
                ? `No ${scope === "coding" ? "coding-ready " : ""}${effectiveZdr ? "ZDR " : ""}${visionOnly ? "vision " : ""}${effectiveFree ? "free " : ""}models match "${trimmedQ}".`
                : "No matching models for current filters.",
            ),
          );
        }
      }

      if (currentSlice.length > 0) {
        const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
        if (fallbackRow) list.append(fallbackRow);
      }
    }

    tray.append(list);

    // Optional hidden-match footer (flex: none)
    if (scope === "coding" && hiddenCount > 0) {
      const hintBar = el("div", "or-hint-banner");
      hintBar.append(
        el(
          "span",
          null,
          `${hiddenCount} match${hiddenCount === 1 ? "" : "es"} hidden by Coding-ready filter`,
        ),
      );
      const showAllBtn = el("button", "lnk", "Show all");
      showAllBtn.type = "button";
      showAllBtn.addEventListener("mousedown", (e) => e.preventDefault());
      showAllBtn.addEventListener("click", () => {
        scope = "all";
        activeIdx = 0;
        renderTrayBody("reset");
        focusSearchEnd();
      });
      hintBar.append(showAllBtn);
      tray.append(hintBar);
    }

    // Strict inner-list scroll math (NEVER scrollIntoView!)
    if (scrollMode === "scroll-active" && activeRowEl) {
      list.scrollTop = prevListScrollTop;
      const rowTop = (activeRowEl as HTMLElement).offsetTop;
      const rowBottom = rowTop + (activeRowEl as HTMLElement).offsetHeight;
      if (rowTop < list.scrollTop) {
        list.scrollTop = rowTop;
      } else if (list.clientHeight > 0 && rowBottom > list.scrollTop + list.clientHeight) {
        list.scrollTop = rowBottom - list.clientHeight;
      }
    } else if (scrollMode === "keep") {
      list.scrollTop = prevListScrollTop;
    } else {
      list.scrollTop = 0;
    }

    if (trayOpen) {
      lastTraySig = currentTraySig();
      repositionTray();
    }
  };

  const currentCatalogSig = (): string =>
    JSON.stringify([
      currentCatalog?.length ?? -1,
      currentCatalog
        ?.map(
          (m) =>
            `${m.id}:${m.zdr_supported ? 1 : 0}:${m.zdr_strict ? 1 : 0}:${m.coding_ready ? 1 : 0}`,
        )
        .join(",") ?? "",
    ]);

  const currentTraySig = (): string =>
    JSON.stringify([
      currentEnabledList,
      currentZdrOnly,
      currentZdrFetched,
      !currentCanCall || currentWriteBusy,
      currentCatalogSig(),
      currentCatalogLoading,
      currentCatalogError,
      currentTotalCount,
      currentCodingReadyCount,
      currentZdrError,
      freeOnly,
    ]);

  // Search box events (registered once)
  const openTray = (): void => {
    if (!trayOpen) {
      setTrayVisibility(true);
      lastTraySig = currentTraySig();
      renderTrayBody("reset");
    } else {
      repositionTray();
    }
  };

  searchInp.addEventListener("focus", openTray);
  searchInp.addEventListener("click", openTray);
  searchInp.addEventListener("input", () => {
    query = searchInp.value;
    activeIdx = 0;
    setTrayVisibility(true);
    renderTrayBody("reset");
  });
  searchInp.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (currentSlice.length > 0) {
        activeIdx = (activeIdx + 1) % currentSlice.length;
        renderTrayBody("scroll-active");
      }
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (currentSlice.length > 0) {
        activeIdx = (activeIdx - 1 + currentSlice.length) % currentSlice.length;
        renderTrayBody("scroll-active");
      }
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (!currentCanCall || currentWriteBusy) return;
      if (currentSlice[activeIdx]) {
        actions.onToggleOpenRouterModel(currentSlice[activeIdx].id);
      } else if (isValidOpenRouterSlug(query)) {
        const known = findCatalogModel(query);
        actions.onToggleOpenRouterModel(known ? known.id : query.trim());
      }
    } else if (event.key === "Escape") {
      if (trayOpen) {
        event.preventDefault();
        event.stopPropagation();
        setTrayVisibility(false);
      }
    }
  });

  clearQueryBtn.addEventListener("mousedown", (e) => e.preventDefault());
  clearQueryBtn.addEventListener("click", () => {
    query = "";
    searchInp.value = "";
    visionOnly = false;
    zdrFilter = false;
    freeOnly = false;
    activeIdx = 0;
    setTrayVisibility(true);
    renderTrayBody("reset");
    focusSearchEnd();
  });

  // Single controller-owned global listeners (never duplicated on re-render)
  const onDocumentMouseDown = (event: Event): void => {
    if (!trayOpen) return;
    const target = event.target as Node | null;
    if (target && !searchWrap.contains(target)) {
      setTrayVisibility(false);
    }
  };
  const onDocumentScroll = (event: Event): void => {
    if (!trayOpen) return;
    const target = event.target as Node | null;
    if (target && tray.contains(target)) return;
    repositionTray();
  };
  const onWindowResize = (): void => {
    if (!trayOpen) return;
    repositionTray();
  };

  if (typeof document !== "undefined") {
    document.addEventListener("mousedown", onDocumentMouseDown);
    document.addEventListener("scroll", onDocumentScroll, { capture: true, passive: true });
  }
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("resize", onWindowResize);
  }

  const curatedCatalogIds = new Set(CURATED_OPENROUTER_MODEL_CATALOG.map((m) => m.id));

  const chipBadgeKind = (
    id: string,
    checked: boolean,
  ): "" | "no-zdr" | "unverified-zdr" | "non-coding" | "zdr-star" => {
    if (!checked) return "";
    const catalogMatch = findCatalogModel(id);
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
    if (currentZdrFetched && currentZdrOnly && catalogMatch && catalogMatch.zdr_supported && !catalogMatch.zdr_strict) {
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
      const catalogMatch = findCatalogModel(id);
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
      const match = findCatalogModel(customId);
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

    // Prevent :free filter deadlock whenever Tier 3 zdr_only becomes true or zdrFetched recovers while zdr_only is on
    if ((zdrOnly && !prevZdrOnly) || (zdrOnly && zdrFetched && !prevZdrFetched)) {
      freeOnly = false;
    }
    prevZdrOnly = zdrOnly;
    prevZdrFetched = zdrFetched;

    currentZdrOnly = zdrOnly;
    currentZdrFetched = zdrFetched;
    currentCanCall = canCall;
    currentWriteBusy = writeBusy;
    currentCatalog = catalog;
    currentCatalogLoading = catalogLoading;
    currentCatalogError = catalogError;
    currentZdrError = zdrError;
    currentTotalCount = state.openrouterCatalogTotalCount ?? 0;
    currentCodingReadyCount = state.openrouterCatalogCodingReadyCount ?? 0;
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
      if (trayOpen) {
        setTrayVisibility(false);
      }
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
      currentCatalogSig(),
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

    if (catalogError && !trayOpen) {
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

    updateSearchPlaceholder();
    const traySig = currentTraySig();
    if (trayOpen && traySig !== lastTraySig) {
      lastTraySig = traySig;
      renderTrayBody("keep");
    } else if (!trayOpen) {
      lastTraySig = "";
    }
  };

  const clearKeyInputDom = (): void => {
    keyInput.value = "";
  };

  const focusKeyInput = (): void => {
    keyInput.focus();
  };

  const closeTray = (): void => {
    setTrayVisibility(false);
  };

  const destroy = (): void => {
    limitsView.destroy();
    chipButtons.clear();
    hideQuotaPopoverIfInside(card);
    tooltip.hideIfInside(card);
    if (typeof document !== "undefined") {
      document.removeEventListener("mousedown", onDocumentMouseDown);
      document.removeEventListener("scroll", onDocumentScroll, true);
    }
    if (typeof window !== "undefined" && typeof window.removeEventListener === "function") {
      window.removeEventListener("resize", onWindowResize);
    }
  };

  return {
    root: card,
    update,
    clearKeyInputDom,
    focusKeyInput,
    closeTray,
    destroy,
  };
}
