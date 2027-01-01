import {
  createCustomEndpointsActions,
  createDefaultRuntimeState,
  type CustomEndpointsActions,
} from "./custom_endpoints_actions.ts";
import { MAX_CUSTOM_ENDPOINTS } from "./custom_endpoints_decoders.ts";
import { createCustomEndpointFormCard } from "./custom_endpoints_form.ts";
import { createDeepSeekBalanceView } from "./deepseek_balance.ts";
import { createIcon, el, type TooltipContent, type TooltipController } from "./dom.ts";
import { stripPickerProviderSuffix } from "./placeholder_models.ts";
import { isWriteInFlight } from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import type {
  AppState,
  CustomEndpointRuntimeState,
  RedactedCustomEndpointConfig,
} from "./types.ts";

const SEARCH_THRESHOLD = 8;

export interface CustomEndpointsSectionDeps {
  callTool: <K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ) => Promise<SidecarApiOutcome<T>>;
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  tooltip: TooltipController;
  canCall?: () => boolean;
  onCatalogMutated?: (lsCacheWarmed: boolean) => void;
  bumpSnapshotEpoch?: () => void;
  onRequestRender: () => void;
}

export type CustomEndpointsDetailFilter =
  | { kind: "all" }
  | { kind: "endpoint"; id: string; promotedPreset?: "deepseek" | null }
  | { kind: "form"; promotedPreset?: "deepseek" | null };

export interface CustomEndpointsSectionController {
  root: HTMLElement;
  actions: CustomEndpointsActions;
  update: (state: AppState, writeBusy: boolean) => void;
  setDetailFilter: (filter: CustomEndpointsDetailFilter) => void;
  clearDraftKeyInputDom: () => void;
  hydrateEnabledEndpoints: (endpoints: ReadonlyArray<RedactedCustomEndpointConfig>) => void;
  handleEscape: () => boolean;
  destroy: () => void;
}

function isLoopbackBaseUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    const host = parsed.hostname.toLowerCase();
    return host === "127.0.0.1" || host === "localhost";
  } catch {
    return false;
  }
}

interface CatalogRow {
  id: string;
  label: string;
  manual: boolean;
  contextWindow?: number | null;
}

function stripEndpointLabelSuffix(raw: string, endpointName: string): string {
  const clean = stripPickerProviderSuffix(raw);
  if (!clean || !endpointName.trim()) return clean;
  const suffix = ` (${endpointName.trim()})`;
  if (clean.toLowerCase().endsWith(suffix.toLowerCase())) {
    return clean.slice(0, -suffix.length).trimEnd();
  }
  return clean;
}

function buildEndpointCatalogRows(
  endpoint: RedactedCustomEndpointConfig,
  rt: CustomEndpointRuntimeState,
): CatalogRow[] {
  const manualMap = new Map<string, string | null>();
  for (const m of endpoint.manual_models) {
    manualMap.set(m.id, m.display_name ?? null);
  }

  const out: CatalogRow[] = [];
  const seen = new Set<string>();

  for (const d of rt.discoveredModels ?? []) {
    if (seen.has(d.id)) continue;
    seen.add(d.id);
    const manualDisplay = manualMap.get(d.id);
    const rawLabel = manualDisplay ?? d.display_name ?? d.id;
    const cleanLabel = stripEndpointLabelSuffix(rawLabel, endpoint.name) || d.id;
    out.push({
      id: d.id,
      label: cleanLabel,
      manual: manualMap.has(d.id),
      contextWindow: d.context_window ?? null,
    });
  }

  for (const m of endpoint.manual_models) {
    if (seen.has(m.id)) continue;
    seen.add(m.id);
    const cleanLabel = stripEndpointLabelSuffix(m.display_name ?? m.id, endpoint.name) || m.id;
    out.push({
      id: m.id,
      label: cleanLabel,
      manual: true,
    });
  }

  for (const id of endpoint.enabled_models) {
    if (seen.has(id)) continue;
    seen.add(id);
    const savedDisplay = endpoint.model_metadata?.[id]?.display_name;
    out.push({
      id,
      label: stripEndpointLabelSuffix(savedDisplay ?? id, endpoint.name) || id,
      manual: false,
    });
  }

  return out;
}

function formatContextShort(ctx: number | null | undefined): string | null {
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

function buildCustomModelTooltip(
  endpoint: RedactedCustomEndpointConfig,
  row: CatalogRow,
): TooltipContent {
  const parts: string[] = [];
  const ctxLabel = formatContextShort(row.contextWindow);
  if (ctxLabel) parts.push(ctxLabel);
  if (row.manual) parts.push("Manual");
  parts.push(endpoint.name);
  return {
    title: row.label,
    badge: row.id,
    desc: `Served via custom endpoint ${endpoint.name}.`,
    meta: parts.join(" \u00b7 "),
  };
}

export function createCustomEndpointsSection(
  deps: CustomEndpointsSectionDeps,
): CustomEndpointsSectionController {
  const root = el("div", "ce-stack");
  root.setAttribute("data-section", "custom-endpoints");

  let latestState: AppState | null = null;
  let destroyed = false;
  let detailFilter: CustomEndpointsDetailFilter = { kind: "all" };

  const actions = createCustomEndpointsActions({
    getState: () => latestState,
    callTool: deps.callTool,
    canCall: deps.canCall,
    onOpenExternalUrl: deps.onOpenExternalUrl,
    onCatalogMutated: deps.onCatalogMutated,
    bumpSnapshotEpoch: deps.bumpSnapshotEpoch,
    onStateMutated: () => {
      if (!destroyed) deps.onRequestRender();
    },
    clearDraftKeyInputDom: () => {
      formCtrl.clearKeyInputDom();
    },
    isDestroyed: () => destroyed,
  });

  const formCtrl = createCustomEndpointFormCard({
    actions,
    getState: () => latestState,
    canCall: deps.canCall,
  });
  const formCard = formCtrl.root;

  interface EndpointCardInstance {
    card: HTMLElement;
    update: (
      state: AppState,
      endpoint: RedactedCustomEndpointConfig,
      rt: CustomEndpointRuntimeState,
      canCall: boolean,
      writeBusy: boolean,
    ) => void;
    closeManualFormIfOpen: (writeBusy: boolean) => boolean;
    closeRemoveConfirmIfOpen: (writeBusy: boolean) => boolean;
    destroy: () => void;
  }

  const endpointCards = new Map<string, EndpointCardInstance>();

  const createEndpointCardInstance = (endpointId: string): EndpointCardInstance => {
    const card = el("section", "card prov-card ce-endpoint-card");
    card.setAttribute("data-provider", "custom-endpoint");
    card.setAttribute("data-custom-endpoint-id", endpointId);

    const hdr = el("div", "prov-hdr");
    const provId = el("div", "prov-id");
    const titleEl = el("h3", "prov-title");
    titleEl.id = `ce-title-${endpointId}`;
    const statusTag = el("button", "tag ce-status-tag");
    statusTag.type = "button";
    const statusDot = el("span", "sdot");
    const statusText = el("span", null);
    statusTag.append(statusDot, statusText);
    const inlineStatusEl = el("span", "prov-inline-status");
    inlineStatusEl.setAttribute("role", "status");
    inlineStatusEl.hidden = true;
    provId.append(titleEl, statusTag, inlineStatusEl);

    const provActions = el("div", "prov-actions");
    const testBtn = el("button", "btn btn-sm", "Test");
    testBtn.type = "button";
    const editBtn = el("button", "lnk", "Edit");
    editBtn.type = "button";
    const removeBtn = el("button", "lnk-danger", "Remove");
    removeBtn.type = "button";
    const enableSwitch = el("button", "ui-switch is-ok");
    enableSwitch.type = "button";
    enableSwitch.setAttribute("role", "switch");
    enableSwitch.append(el("span", "ui-switch-thumb"));
    provActions.append(testBtn, editBtn, removeBtn, enableSwitch);
    hdr.append(provId, provActions);

    const confirmRow = el("div", "confirm-row");
    confirmRow.hidden = true;
    const confirmPrompt = el("span");
    const confirmRemoveBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm remove");
    confirmRemoveBtn.type = "button";
    const cancelRemoveBtn = el("button", "btn btn-sm", "Cancel");
    cancelRemoveBtn.type = "button";
    confirmRow.append(confirmPrompt, confirmRemoveBtn, cancelRemoveBtn);

    const feedbackEl = el("div", "status-line");
    feedbackEl.setAttribute("role", "status");
    feedbackEl.hidden = true;

    // Models section
    const modSec = el("div", "divider");
    const modHdr = el("div", "sec-h");
    modHdr.append(el("h4", "sec-t", "Models"));
    const countEl = el("span", "sec-count num");
    const hdrRight = el("span", "sec-right");
    const syncModelsBtn = el("button", "or-refresh-btn", "\u21bb");
    syncModelsBtn.type = "button";
    syncModelsBtn.title = "Refresh /models";
    const addModelToggleBtn = el("button", "lnk", "+ Add model ID");
    addModelToggleBtn.type = "button";
    addModelToggleBtn.setAttribute("aria-expanded", "false");
    hdrRight.append(countEl, syncModelsBtn, addModelToggleBtn);
    modHdr.append(hdrRight);

    const fallbackBanner = el("div", "ce-fallback-banner");
    fallbackBanner.hidden = true;
    const fallbackText = el("span");
    const retryModelsBtn = el("button", "lnk", "Retry");
    retryModelsBtn.type = "button";
    fallbackBanner.append(fallbackText, retryModelsBtn);

    const searchWrap = el("div", "ce-search-wrap");
    searchWrap.hidden = true;
    const searchInput = el("input", "inp ce-search-inp");
    searchInput.id = `ce-search-${endpointId}`;
    searchInput.type = "search";
    searchInput.autocomplete = "off";
    const filterNoteEl = el("div", "ce-filter-note");
    filterNoteEl.hidden = true;
    searchWrap.append(searchInput, filterNoteEl);

    const chipStrip = el("div", "chip-strip");
    chipStrip.setAttribute("role", "group");

    const manualForm = el("form", "ce-manual-form");
    manualForm.hidden = true;
    manualForm.setAttribute("novalidate", "");
    const manualIdInput = el("input", "inp mono ce-manual-id");
    manualIdInput.id = `ce-manual-id-${endpointId}`;
    manualIdInput.type = "text";
    manualIdInput.autocomplete = "off";
    manualIdInput.placeholder = "Model ID (e.g. deepseek-reasoner)";
    manualIdInput.setAttribute("aria-label", "Manual model ID");
    const manualDisplayInput = el("input", "inp ce-manual-display");
    manualDisplayInput.id = `ce-manual-display-${endpointId}`;
    manualDisplayInput.type = "text";
    manualDisplayInput.autocomplete = "off";
    manualDisplayInput.placeholder = "Display name (opt.)";
    manualDisplayInput.setAttribute("aria-label", "Manual model display name");
    const manualActions = el("div", "ce-manual-actions");
    const manualAddBtn = el("button", "btn btn-primary btn-sm", "Add");
    manualAddBtn.type = "submit";
    const manualCancelBtn = el("button", "btn btn-sm", "Cancel");
    manualCancelBtn.type = "button";
    manualActions.append(manualAddBtn, manualCancelBtn);
    manualForm.append(manualIdInput, manualDisplayInput, manualActions);

    const manualErrorEl = el("div", "ce-hint is-err ce-manual-error");
    manualErrorEl.setAttribute("role", "alert");
    manualErrorEl.hidden = true;
    manualErrorEl.id = `ce-manual-err-${endpointId}`;
    manualIdInput.setAttribute("aria-describedby", manualErrorEl.id);

    modSec.append(modHdr, fallbackBanner, searchWrap, chipStrip, manualForm, manualErrorEl);
    const deepseekBalanceView = createDeepSeekBalanceView();
    card.append(hdr, confirmRow, feedbackEl, modSec, deepseekBalanceView.root);

    let currentEndpoint: RedactedCustomEndpointConfig | null = null;
    let currentCanCall = false;
    let currentWriteBusy = false;
    let lastManualOpen = false;
    let lastChipsSig = "";
    const chipEntries = new Map<
      string,
      {
        chip: HTMLButtonElement;
        rmBtn: HTMLButtonElement | null;
        endpoint: RedactedCustomEndpointConfig;
        row: CatalogRow;
      }
    >();

    const renderChips = (
      endpoint: RedactedCustomEndpointConfig,
      rt: CustomEndpointRuntimeState,
      canCall: boolean,
      writeBusy: boolean,
    ): void => {
      const rows = buildEndpointCatalogRows(endpoint, rt);
      const enabledSet = new Set(endpoint.enabled_models);
      const showSearch = rows.length > SEARCH_THRESHOLD;
      searchWrap.hidden = !showSearch;
      if (showSearch) {
        searchInput.placeholder = `Filter ${rows.length} models\u2026`;
        searchInput.disabled = !canCall;
        if (document.activeElement !== searchInput && searchInput.value !== rt.searchQuery) {
          searchInput.value = rt.searchQuery;
        }
      } else if (rt.searchQuery) {
        rt.searchQuery = "";
        searchInput.value = "";
      }

      const q = showSearch ? rt.searchQuery.trim().toLowerCase() : "";
      const visibleRows = q
        ? rows.filter((r) => r.id.toLowerCase().includes(q) || r.label.toLowerCase().includes(q))
        : rows;

      if (showSearch && q) {
        const visibleIds = new Set(visibleRows.map((r) => r.id));
        const hiddenEnabledCount = endpoint.enabled_models.filter((id) => !visibleIds.has(id)).length;
        if (hiddenEnabledCount > 0) {
          filterNoteEl.textContent = `${hiddenEnabledCount} enabled ${hiddenEnabledCount === 1 ? "model" : "models"} hidden by filter (selections preserved).`;
          filterNoteEl.hidden = false;
        } else {
          filterNoteEl.hidden = true;
        }
      } else {
        filterNoteEl.hidden = true;
      }

      const chipDisabled = !canCall || writeBusy;
      const sig = JSON.stringify([
        endpoint.name,
        q,
        visibleRows.map((r) => [r.id, r.label, r.manual]),
      ]);

      if (sig === lastChipsSig && visibleRows.length > 0) {
        for (const row of visibleRows) {
          const entry = chipEntries.get(row.id);
          if (!entry) continue;
          entry.endpoint = endpoint;
          entry.row = row;
          entry.chip.setAttribute("aria-checked", String(enabledSet.has(row.id)));
          entry.chip.disabled = chipDisabled;
          if (entry.rmBtn) {
            entry.rmBtn.disabled = chipDisabled;
          }
        }
        return;
      }

      lastChipsSig = sig;
      chipEntries.clear();
      const chipNodes: HTMLElement[] = [];
      for (const row of visibleRows) {
        const checked = enabledSet.has(row.id);
        const wrap = el("div", "ce-chip-wrap");
        const chip = el("button", row.manual ? "m-chip is-custom" : "m-chip");
        chip.type = "button";
        chip.dataset.modelId = row.id;
        chip.setAttribute("role", "checkbox");
        chip.setAttribute("aria-checked", String(checked));
        chip.disabled = chipDisabled;

        const chk = el("span", "chk");
        chk.append(createIcon("check"));
        const labelEl = el("span", null, row.label);
        chip.append(chk, labelEl);
        if (row.manual && row.label !== row.id) {
          chip.append(el("span", "tag tag-xs mono", row.id));
        }

        const entry: {
          chip: HTMLButtonElement;
          rmBtn: HTMLButtonElement | null;
          endpoint: RedactedCustomEndpointConfig;
          row: CatalogRow;
        } = { chip, rmBtn: null, endpoint, row };

        const showTip = (): void => {
          deps.tooltip.showInfo(chip, buildCustomModelTooltip(entry.endpoint, entry.row));
        };
        chip.addEventListener("mouseenter", showTip);
        chip.addEventListener("mouseleave", () => deps.tooltip.scheduleHide());
        chip.addEventListener("focus", showTip);
        chip.addEventListener("blur", () => deps.tooltip.hideNow());
        chip.addEventListener("click", () => {
          deps.tooltip.hideNow();
          void actions.toggleEndpointModel(entry.endpoint, entry.row.id);
        });
        wrap.append(chip);

        if (row.manual) {
          const rmBtn = el("button", "ce-chip-remove", "\u00d7");
          rmBtn.type = "button";
          rmBtn.title = `Remove manual model ${row.id}`;
          rmBtn.setAttribute("aria-label", `Remove manual model ${row.id}`);
          rmBtn.disabled = chipDisabled;
          rmBtn.addEventListener("click", () => {
            void actions.removeManualModel(entry.endpoint, entry.row.id);
          });
          entry.rmBtn = rmBtn;
          wrap.append(rmBtn);
        }
        chipEntries.set(row.id, entry);
        chipNodes.push(wrap);
      }

      const activeEl = document.activeElement as (Element & { dataset?: { modelId?: string } }) | null;
      const activeChipModelId =
        activeEl && chipStrip.contains(activeEl) ? (activeEl.dataset?.modelId ?? null) : null;

      if (chipNodes.length === 0) {
        const emptyText = q
          ? `No models match "${rt.searchQuery.trim()}".`
          : "No models yet \u2014 add a model ID below.";
        chipStrip.replaceChildren(el("span", "ce-empty-models", emptyText));
      } else {
        deps.tooltip.hideIfInside(chipStrip);
        chipStrip.replaceChildren(...chipNodes);
        if (activeChipModelId) {
          chipEntries.get(activeChipModelId)?.chip.focus();
        }
      }
    };

    const getKeyStatusText = (endpoint: RedactedCustomEndpointConfig): string => {
      if (endpoint.api_key_configured) {
        return endpoint.api_key_hint
          ? `Key: ${endpoint.api_key_hint}`
          : "Key configured";
      }
      if (isLoopbackBaseUrl(endpoint.base_url)) {
        return "No key (loopback)";
      }
      return "No key";
    };

    const showStatusTooltip = (): void => {
      if (!currentEndpoint) return;
      deps.tooltip.showInfo(statusTag, {
        title: currentEndpoint.name,
        desc: currentEndpoint.base_url,
        meta: getKeyStatusText(currentEndpoint),
      });
    };

    const dismissManualForm = (returnFocus: boolean): void => {
      if (!currentEndpoint) return;
      manualIdInput.value = "";
      manualDisplayInput.value = "";
      actions.closeManualForm(currentEndpoint.id);
      if (returnFocus) {
        addModelToggleBtn.focus();
      }
    };

    const submitManualModel = (): void => {
      if (!currentEndpoint) return;
      void actions
        .addManualModel(currentEndpoint, manualIdInput.value, manualDisplayInput.value)
        .then((ok) => {
          if (ok) {
            manualIdInput.value = "";
            manualDisplayInput.value = "";
          }
        });
    };

    statusTag.addEventListener("mouseenter", showStatusTooltip);
    statusTag.addEventListener("mouseleave", () => deps.tooltip.scheduleHide());
    statusTag.addEventListener("focus", showStatusTooltip);
    statusTag.addEventListener("blur", (e) => {
      deps.tooltip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null);
    });

    testBtn.addEventListener("click", () => {
      if (currentEndpoint) void actions.testEndpoint(currentEndpoint);
    });
    editBtn.addEventListener("click", () => {
      if (currentEndpoint) actions.openEditForm(currentEndpoint);
    });
    removeBtn.addEventListener("click", () => {
      if (currentEndpoint) actions.toggleRemoveConfirm(currentEndpoint.id, true);
    });
    cancelRemoveBtn.addEventListener("click", () => {
      if (currentEndpoint) actions.toggleRemoveConfirm(currentEndpoint.id, false);
    });
    confirmRemoveBtn.addEventListener("click", () => {
      if (currentEndpoint) void actions.deleteEndpoint(currentEndpoint.id);
    });
    confirmRow.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || currentWriteBusy || !currentEndpoint) return;
      event.preventDefault();
      event.stopPropagation();
      actions.toggleRemoveConfirm(currentEndpoint.id, false);
      removeBtn.focus();
    });
    enableSwitch.addEventListener("click", () => {
      if (currentEndpoint && !enableSwitch.disabled) {
        void actions.toggleEndpointEnabled(currentEndpoint);
      }
    });
    syncModelsBtn.addEventListener("click", () => {
      if (currentEndpoint) void actions.refreshEndpointModels(currentEndpoint);
    });
    retryModelsBtn.addEventListener("click", () => {
      if (currentEndpoint) void actions.refreshEndpointModels(currentEndpoint);
    });
    addModelToggleBtn.addEventListener("click", () => {
      if (!currentEndpoint || !latestState) return;
      const rt = latestState.customEndpointResults?.[currentEndpoint.id] ?? createDefaultRuntimeState();
      if (rt.addModelOpen) {
        dismissManualForm(false);
      } else {
        actions.updateRuntimeState(currentEndpoint.id, { addModelOpen: true, manualError: null });
        deps.onRequestRender();
        manualIdInput.focus();
      }
    });
    searchInput.addEventListener("input", () => {
      if (!currentEndpoint || !latestState) return;
      actions.updateRuntimeState(currentEndpoint.id, { searchQuery: searchInput.value });
      const rt = latestState.customEndpointResults?.[currentEndpoint.id] ?? createDefaultRuntimeState();
      renderChips(currentEndpoint, rt, currentCanCall, currentWriteBusy);
    });
    searchInput.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || !searchInput.value) return;
      event.preventDefault();
      event.stopPropagation();
      searchInput.value = "";
      if (currentEndpoint && latestState) {
        actions.updateRuntimeState(currentEndpoint.id, { searchQuery: "" });
        const rt = latestState.customEndpointResults?.[currentEndpoint.id] ?? createDefaultRuntimeState();
        renderChips(currentEndpoint, rt, currentCanCall, currentWriteBusy);
      }
    });
    manualIdInput.addEventListener("input", () => {
      if (currentEndpoint) {
        actions.updateRuntimeState(currentEndpoint.id, {
          manualIdDraft: manualIdInput.value,
          manualError: null,
        });
        manualErrorEl.hidden = true;
        manualErrorEl.textContent = "";
        manualIdInput.setAttribute("aria-invalid", "false");
      }
    });
    manualDisplayInput.addEventListener("input", () => {
      if (currentEndpoint) {
        actions.updateRuntimeState(currentEndpoint.id, { manualDisplayDraft: manualDisplayInput.value });
      }
    });
    manualCancelBtn.addEventListener("click", () => {
      dismissManualForm(true);
    });
    manualForm.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || currentWriteBusy) return;
      event.preventDefault();
      event.stopPropagation();
      dismissManualForm(true);
    });
    manualAddBtn.addEventListener("click", (event) => {
      event.preventDefault();
      submitManualModel();
    });
    manualForm.addEventListener("submit", (event) => {
      event.preventDefault();
      submitManualModel();
    });

    const update = (
      _state: AppState,
      endpoint: RedactedCustomEndpointConfig,
      rt: CustomEndpointRuntimeState,
      canCall: boolean,
      writeBusy: boolean,
    ): void => {
      currentEndpoint = endpoint;
      currentCanCall = canCall;
      currentWriteBusy = writeBusy;

      titleEl.textContent = endpoint.name;
      syncModelsBtn.setAttribute("aria-label", `Refresh /models for ${endpoint.name}`);
      searchInput.setAttribute("aria-label", `Filter models for ${endpoint.name}`);
      chipStrip.setAttribute("aria-label", `Enabled models for ${endpoint.name}`);

      if (!endpoint.enabled) {
        statusTag.className = "tag ce-status-tag";
        statusDot.hidden = true;
        statusText.textContent = "Disabled";
      } else if (rt.discovering) {
        statusTag.className = "tag ce-status-tag";
        statusDot.hidden = true;
        statusText.textContent = "Checking\u2026";
      } else if (rt.discoveredModels !== null && rt.discoveredModels.length > 0) {
        const n = rt.discoveredModels.length;
        statusTag.className = "tag tag-ok ce-status-tag";
        statusDot.className = "sdot ok";
        statusDot.hidden = false;
        statusText.textContent = `Connected \u00b7 ${n} ${n === 1 ? "model" : "models"}`;
      } else if (endpoint.enabled_models.length > 0) {
        const n = endpoint.enabled_models.length;
        statusTag.className = "tag tag-ok ce-status-tag";
        statusDot.className = "sdot ok";
        statusDot.hidden = false;
        statusText.textContent = `Ready \u00b7 ${n} enabled`;
      } else if (
        rt.discoverySupported === false ||
        (rt.discoveredModels !== null && rt.discoveredModels.length === 0) ||
        endpoint.manual_models.length > 0
      ) {
        statusTag.className = "tag tag-warn ce-status-tag";
        statusDot.className = "sdot warn";
        statusDot.hidden = false;
        statusText.textContent = "Manual models";
      } else {
        statusTag.className = "tag tag-ok ce-status-tag";
        statusDot.className = "sdot ok";
        statusDot.hidden = false;
        statusText.textContent = "Enabled";
      }
      statusTag.setAttribute(
        "aria-label",
        `${endpoint.name} status: ${statusText.textContent}. View endpoint URL and auth status`,
      );

      enableSwitch.setAttribute("aria-checked", String(endpoint.enabled));
      enableSwitch.setAttribute("aria-label", `Enable ${endpoint.name}`);
      enableSwitch.disabled = !canCall || writeBusy;

      testBtn.textContent = rt.testing ? "Testing\u2026" : "Test";
      testBtn.disabled = !canCall || writeBusy || rt.testing;
      editBtn.disabled = !canCall || writeBusy;
      removeBtn.disabled = !canCall || writeBusy;

      confirmRow.hidden = !rt.removeConfirmOpen;
      confirmPrompt.textContent = `Remove ${endpoint.name} and its stored API key?`;
      confirmRemoveBtn.textContent = _state.customEndpointBusy ? "Removing\u2026" : "Confirm remove";
      confirmRemoveBtn.disabled = !canCall || writeBusy;
      cancelRemoveBtn.disabled = writeBusy;

      // Split feedback: transient ok/info/warn inline in header (.prov-inline-status)
      // to prevent vertical card-height jump; errors in block .status-line.
      if (rt.feedback && rt.feedback.text) {
        if (rt.feedback.tone === "err") {
          inlineStatusEl.textContent = "";
          inlineStatusEl.hidden = true;
          feedbackEl.className = "status-line err";
          feedbackEl.textContent = rt.feedback.text;
          feedbackEl.hidden = false;
        } else {
          feedbackEl.textContent = "";
          feedbackEl.hidden = true;
          inlineStatusEl.className = `prov-inline-status ${rt.feedback.tone}`;
          inlineStatusEl.textContent = rt.feedback.text;
          inlineStatusEl.title = rt.feedback.text;
          inlineStatusEl.hidden = false;
        }
      } else {
        inlineStatusEl.textContent = "";
        inlineStatusEl.hidden = true;
        feedbackEl.textContent = "";
        feedbackEl.hidden = true;
      }

      const enabledCount = endpoint.enabled_models.length;
      countEl.textContent = `${enabledCount} enabled`;
      syncModelsBtn.disabled = !canCall || writeBusy || rt.discovering;
      addModelToggleBtn.disabled = !canCall || writeBusy;
      addModelToggleBtn.setAttribute("aria-expanded", String(rt.addModelOpen));

      const showFallback =
        rt.discoverySupported === false ||
        (rt.discoveredModels !== null && rt.discoveredModels.length === 0);
      fallbackBanner.hidden = !showFallback;
      if (showFallback) {
        fallbackText.textContent =
          rt.discoveryMessage ||
          "/models unsupported or returned 0 models \u2014 add model IDs manually below.";
        retryModelsBtn.disabled = !canCall || writeBusy || rt.discovering;
      }

      renderChips(endpoint, rt, canCall, writeBusy);

      const sidecarHealthy =
        _state.sidecarStatus !== "session_expired" &&
        _state.sidecarStatus !== "disconnected";
      const showDeepSeekBalance =
        detailFilter.kind === "endpoint" &&
        detailFilter.promotedPreset === "deepseek" &&
        endpoint.enabled &&
        sidecarHealthy;
      deepseekBalanceView.update(
        showDeepSeekBalance,
        _state.snapshot?.deepseek_balance,
        endpoint.id,
      );

      const showManualForm = rt.addModelOpen;
      manualForm.hidden = !showManualForm;
      if (showManualForm) {
        if (
          document.activeElement !== manualIdInput &&
          manualIdInput.value !== rt.manualIdDraft
        ) {
          manualIdInput.value = rt.manualIdDraft;
        }
        if (
          document.activeElement !== manualDisplayInput &&
          manualDisplayInput.value !== rt.manualDisplayDraft
        ) {
          manualDisplayInput.value = rt.manualDisplayDraft;
        }
        manualIdInput.disabled = !canCall || writeBusy;
        manualDisplayInput.disabled = !canCall || writeBusy;
        manualAddBtn.disabled = !canCall || writeBusy;
        manualCancelBtn.disabled = writeBusy;
        if (rt.manualError) {
          manualErrorEl.textContent = rt.manualError;
          manualErrorEl.hidden = false;
          manualIdInput.setAttribute("aria-invalid", "true");
        } else {
          manualErrorEl.textContent = "";
          manualErrorEl.hidden = true;
          manualIdInput.setAttribute("aria-invalid", "false");
        }
        if (!lastManualOpen) {
          lastManualOpen = true;
        }
      } else {
        manualErrorEl.textContent = "";
        manualErrorEl.hidden = true;
        manualIdInput.setAttribute("aria-invalid", "false");
        if (lastManualOpen) {
          manualIdInput.value = "";
          manualDisplayInput.value = "";
          lastManualOpen = false;
        }
      }
    };

    return {
      card,
      update,
      closeManualFormIfOpen: (writeBusy: boolean) => {
        if (writeBusy || !currentEndpoint || manualForm.hidden) return false;
        dismissManualForm(true);
        return true;
      },
      closeRemoveConfirmIfOpen: (writeBusy: boolean) => {
        if (writeBusy || !currentEndpoint || confirmRow.hidden) return false;
        actions.toggleRemoveConfirm(currentEndpoint.id, false);
        removeBtn.focus();
        return true;
      },
      destroy: () => {
        deepseekBalanceView.destroy();
        deps.tooltip.hideIfInside(card);
      },
    };
  };

  // Empty-state card (when 0 endpoints configured and form is closed)
  const emptyCard = el("section", "card prov-card");
  emptyCard.setAttribute("data-provider", "custom-endpoints");
  const emptyHdr = el("div", "prov-hdr");
  const emptyId = el("div", "prov-id");
  const customEndpointsTooltip: TooltipContent = {
    title: "Custom Endpoints",
    desc: "Connect any OpenAI-compatible /v1/chat/completions endpoint (DeepSeek, LiteLLM, vLLM, local gateways).",
  };
  const emptyInfoBtn = el("button", "ctx-info-btn");
  emptyInfoBtn.type = "button";
  emptyInfoBtn.setAttribute("aria-label", "Custom Endpoints details");
  emptyInfoBtn.append(createIcon("info"));
  emptyInfoBtn.addEventListener("mouseenter", () => {
    deps.tooltip.showInfo(emptyInfoBtn, customEndpointsTooltip);
  });
  emptyInfoBtn.addEventListener("mouseleave", () => deps.tooltip.scheduleHide());
  emptyInfoBtn.addEventListener("focus", () => {
    deps.tooltip.showInfo(emptyInfoBtn, customEndpointsTooltip);
  });
  emptyInfoBtn.addEventListener("blur", (e) => {
    deps.tooltip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null);
  });
  const emptyInlineStatusEl = el("span", "prov-inline-status");
  emptyInlineStatusEl.setAttribute("role", "status");
  emptyInlineStatusEl.hidden = true;
  emptyId.append(
    el("h3", "prov-title", "Custom Endpoints"),
    emptyInfoBtn,
    el("span", "tag", "Not set"),
    emptyInlineStatusEl,
  );
  const emptyActions = el("div", "prov-actions");
  const addEndpointBtn = el("button", "btn btn-primary btn-sm", "Add OpenAI-Compatible Endpoint");
  addEndpointBtn.id = "ce-add-btn";
  addEndpointBtn.type = "button";
  emptyActions.append(addEndpointBtn);
  emptyHdr.append(emptyId, emptyActions);
  const listFeedbackEl = el("div", "status-line");
  listFeedbackEl.setAttribute("role", "status");
  listFeedbackEl.hidden = true;
  emptyCard.append(emptyHdr, listFeedbackEl);

  addEndpointBtn.addEventListener("click", () => {
    actions.openAddForm(null);
  });

  // Footer "+ Add OpenAI-Compatible Endpoint" button when >= 1 endpoint exists
  const addAnotherRow = el("div", "ce-add-another-row");
  addAnotherRow.hidden = true;
  const addAnotherBtn = el("button", "lnk", "+ Add OpenAI-Compatible Endpoint");
  addAnotherBtn.id = "ce-add-another-btn";
  addAnotherBtn.type = "button";
  addAnotherBtn.addEventListener("click", () => {
    actions.openAddForm(null);
  });
  addAnotherRow.append(addAnotherBtn);
  const listFeedbackMultiRow = el("div", "ce-list-feedback-row");
  listFeedbackMultiRow.hidden = true;
  const listFeedbackMultiEl = el("div", "status-line");
  listFeedbackMultiEl.setAttribute("role", "status");
  listFeedbackMultiRow.append(listFeedbackMultiEl);

  const update = (state: AppState, writeBusy: boolean): void => {
    latestState = state;
    const canCall =
      state.connected &&
      !state.standalone &&
      state.sidecarStatus !== "session_expired" &&
      (deps.canCall ? deps.canCall() : true);
    const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
    const form = state.customEndpointForm ?? null;

    const promotedPreset =
      detailFilter.kind === "form" || detailFilter.kind === "endpoint"
        ? (detailFilter.promotedPreset ?? null)
        : null;
    formCtrl.update(state, form, writeBusy, promotedPreset);

    const activeIds = new Set(endpoints.map((e) => e.id));
    for (const [id, inst] of endpointCards.entries()) {
      if (!activeIds.has(id)) {
        inst.destroy();
        endpointCards.delete(id);
      }
    }

    const listFb = state.customEndpointListFeedback;
    const children: HTMLElement[] = [];
    if (detailFilter.kind === "form") {
      emptyCard.hidden = true;
      addAnotherRow.hidden = true;
      if (!formCard.hidden) {
        children.push(formCard);
      }
      if (listFb?.text) {
        listFeedbackMultiRow.hidden = false;
        listFeedbackMultiEl.className = `status-line ${listFb.tone}`;
        listFeedbackMultiEl.textContent = listFb.text;
        children.push(listFeedbackMultiRow);
      } else {
        listFeedbackMultiRow.hidden = true;
        listFeedbackMultiEl.textContent = "";
      }
    } else if (detailFilter.kind === "endpoint") {
      emptyCard.hidden = true;
      addAnotherRow.hidden = true;
      const targetId = detailFilter.id;
      const targetEp = endpoints.find((e) => e.id === targetId) ?? null;
      const editingTarget =
        !formCard.hidden && form?.mode === "edit" && form.editingId === targetId;
      if (editingTarget) {
        children.push(formCard);
      } else if (targetEp) {
        let inst = endpointCards.get(targetEp.id);
        if (!inst) {
          inst = createEndpointCardInstance(targetEp.id);
          endpointCards.set(targetEp.id, inst);
        }
        const rt = state.customEndpointResults?.[targetEp.id] ?? createDefaultRuntimeState();
        inst.update(state, targetEp, rt, canCall, writeBusy);
        children.push(inst.card);
      }
      if (listFb?.text) {
        listFeedbackMultiRow.hidden = false;
        listFeedbackMultiEl.className = `status-line ${listFb.tone}`;
        listFeedbackMultiEl.textContent = listFb.text;
        children.push(listFeedbackMultiRow);
      } else {
        listFeedbackMultiRow.hidden = true;
        listFeedbackMultiEl.textContent = "";
      }
    } else if (endpoints.length === 0 && !form) {
      emptyCard.hidden = false;
      addEndpointBtn.disabled = !canCall || writeBusy;
      if (listFb?.text) {
        if (listFb.tone === "err") {
          emptyInlineStatusEl.textContent = "";
          emptyInlineStatusEl.hidden = true;
          listFeedbackEl.className = "status-line err";
          listFeedbackEl.textContent = listFb.text;
          listFeedbackEl.hidden = false;
        } else {
          listFeedbackEl.textContent = "";
          listFeedbackEl.hidden = true;
          emptyInlineStatusEl.className = `prov-inline-status ${listFb.tone}`;
          emptyInlineStatusEl.textContent = listFb.text;
          emptyInlineStatusEl.title = listFb.text;
          emptyInlineStatusEl.hidden = false;
        }
      } else {
        emptyInlineStatusEl.textContent = "";
        emptyInlineStatusEl.hidden = true;
        listFeedbackEl.textContent = "";
        listFeedbackEl.hidden = true;
      }
      children.push(emptyCard);
    } else {
      emptyCard.hidden = true;
      for (const ep of endpoints) {
        let inst = endpointCards.get(ep.id);
        if (!inst) {
          inst = createEndpointCardInstance(ep.id);
          endpointCards.set(ep.id, inst);
        }
        const rt = state.customEndpointResults?.[ep.id] ?? createDefaultRuntimeState();
        inst.update(state, ep, rt, canCall, writeBusy);
        children.push(inst.card);
      }
      if (!formCard.hidden) {
        children.push(formCard);
      }
      if (endpoints.length > 0 && !form && endpoints.length < MAX_CUSTOM_ENDPOINTS) {
        addAnotherRow.hidden = false;
        addAnotherBtn.disabled = !canCall || writeBusy;
        children.push(addAnotherRow);
      } else {
        addAnotherRow.hidden = true;
      }
      if (listFb?.text) {
        listFeedbackMultiRow.hidden = false;
        listFeedbackMultiEl.className = `status-line ${listFb.tone}`;
        listFeedbackMultiEl.textContent = listFb.text;
        children.push(listFeedbackMultiRow);
      } else {
        listFeedbackMultiRow.hidden = true;
        listFeedbackMultiEl.textContent = "";
      }
    }

    const sameChildren =
      root.children.length === children.length &&
      children.every((child, idx) => root.children[idx] === child);
    if (!sameChildren) {
      root.replaceChildren(...children);
    }
  };

  return {
    root,
    actions,
    update,
    setDetailFilter: (filter) => {
      detailFilter = filter;
    },
    clearDraftKeyInputDom: () => {
      formCtrl.clearKeyInputDom();
    },
    hydrateEnabledEndpoints: (endpoints) => {
      actions.hydrateEnabledEndpoints(endpoints);
    },
    handleEscape: () => {
      const writeBusy = latestState ? isWriteInFlight(latestState) : false;
      for (const inst of endpointCards.values()) {
        if (inst.closeManualFormIfOpen(writeBusy)) return true;
      }
      for (const inst of endpointCards.values()) {
        if (inst.closeRemoveConfirmIfOpen(writeBusy)) return true;
      }
      if (latestState?.customEndpointForm && !writeBusy) {
        actions.cancelForm();
        return true;
      }
      return false;
    },
    destroy: () => {
      destroyed = true;
      actions.clearTimers();
      for (const inst of endpointCards.values()) {
        inst.destroy();
      }
      endpointCards.clear();
    },
  };
}
