import {
  buildQuotaRow,
  createDeferredQuotaRenderer,
  hideQuotaPopoverIfInside,
  localDayKey,
} from "./codex_limits.ts";
import {
  el,
  createIcon,
  type TooltipContent,
  type TooltipController,
} from "./dom.ts";
import {
  getModelContextWindow,
  getModelListPrice,
  setLiveOpenCodeGoModelPrices,
} from "./pricing.ts";
import { FEEDBACK_AUTO_DISMISS_MS, createAutoDismissTimer } from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import { OPENCODE_GO_MODEL_PREFIX } from "./catalogs.ts";
import { formatCaughtError } from "./decoder_primitives.ts";

export type OpenCodeGoModelPreset = {
  id: string;
  display_name: string;
  publisher?: string;
  description?: string;
  supports_vision?: boolean;
  thinking?: boolean;
  training?: boolean;
  context_window?: number;
  input_per_m?: number;
  cached_per_m?: number;
  output_per_m?: number;
};

export type OpenCodeGoStatus = {
  api_key_configured: boolean;
  api_key_hint: string | null;
  enabled_models: string[];
  supported_models: OpenCodeGoModelPreset[];
  ls_catalog_refreshed?: boolean;
};

export type OpenCodeGoUsageWindow = {
  status: string;
  percent: number;
  resets_at?: string | null;
};

export type OpenCodeGoTestPayload = {
  ok: boolean;
  message: string;
  usage?: {
    rolling?: OpenCodeGoUsageWindow | null;
    weekly?: OpenCodeGoUsageWindow | null;
    monthly?: OpenCodeGoUsageWindow | null;
  } | null;
};

export const OPENCODE_GO_KEY_PORTAL_URL = "https://opencode.ai/console/go";

type CallTool = <K extends AllowedSidecarTool, T>(
  name: K,
  args: SidecarToolArgsMap[K],
  parser: (raw: unknown) => T | null,
) => Promise<SidecarApiOutcome<T>>;

function isObj(raw: unknown): raw is Record<string, unknown> {
  return typeof raw === "object" && raw !== null && !Array.isArray(raw);
}

function payloadOf(raw: unknown): unknown {
  return isObj(raw) && "data" in raw ? raw.data : raw;
}

export function parseOpenCodeGoStatus(raw: unknown): OpenCodeGoStatus | null {
  const v = payloadOf(raw);
  if (!isObj(v)) return null;
  if (typeof v.api_key_configured !== "boolean") return null;
  if (!Array.isArray(v.enabled_models) || !Array.isArray(v.supported_models)) return null;
  const enabled = v.enabled_models.filter((m): m is string => typeof m === "string");
  const supported: OpenCodeGoModelPreset[] = [];
  for (const m of v.supported_models) {
    if (isObj(m) && typeof m.id === "string" && typeof m.display_name === "string") {
      const item: OpenCodeGoModelPreset = { id: m.id, display_name: m.display_name };
      if (typeof m.publisher === "string" && m.publisher.trim().length > 0) {
        item.publisher = m.publisher.trim();
      }
      if (typeof m.description === "string" && m.description.trim().length > 0) {
        item.description = m.description.trim();
      }
      if (m.supports_vision === true) item.supports_vision = true;
      if (m.thinking === true) item.thinking = true;
      if (m.training === true) item.training = true;
      if (typeof m.context_window === "number" && Number.isFinite(m.context_window)) {
        item.context_window = m.context_window;
      }
      if (typeof m.input_per_m === "number" && Number.isFinite(m.input_per_m)) {
        item.input_per_m = m.input_per_m;
      }
      if (typeof m.cached_per_m === "number" && Number.isFinite(m.cached_per_m)) {
        item.cached_per_m = m.cached_per_m;
      }
      if (typeof m.output_per_m === "number" && Number.isFinite(m.output_per_m)) {
        item.output_per_m = m.output_per_m;
      }
      supported.push(item);
    }
  }
  return {
    api_key_configured: v.api_key_configured,
    api_key_hint: typeof v.api_key_hint === "string" ? v.api_key_hint : null,
    enabled_models: enabled,
    supported_models: supported,
    ls_catalog_refreshed: v.ls_catalog_refreshed === true,
  };
}

function parseWindow(raw: unknown): OpenCodeGoUsageWindow | null {
  if (!isObj(raw) || typeof raw.percent !== "number" || !Number.isFinite(raw.percent)) return null;
  return {
    status: typeof raw.status === "string" ? raw.status : "ok",
    percent: Math.max(0, Math.min(100, raw.percent)),
    resets_at: typeof raw.resets_at === "string" ? raw.resets_at : null,
  };
}

export function parseOpenCodeGoTestPayload(raw: unknown): OpenCodeGoTestPayload | null {
  const v = payloadOf(raw);
  if (!isObj(v) || typeof v.ok !== "boolean" || typeof v.message !== "string") return null;
  const usage = isObj(v.usage)
    ? {
        rolling: parseWindow(v.usage.rolling),
        weekly: parseWindow(v.usage.weekly),
        monthly: parseWindow(v.usage.monthly),
      }
    : null;
  return { ok: v.ok, message: v.message, usage };
}

export function formatUsageLine(usage: OpenCodeGoTestPayload["usage"]): string {
  if (!usage) return "";
  const parts: string[] = [];
  const add = (label: string, w: OpenCodeGoUsageWindow | null | undefined): void => {
    if (!w) return;
    const limited = w.percent >= 100 ? " (limit reached)" : "";
    parts.push(`${label} ${Math.round(w.percent)}%${limited}`);
  };
  add("5h", usage.rolling);
  add("Week", usage.weekly);
  add("Month", usage.monthly);
  return parts.length ? `Used: ${parts.join(" · ")}` : "";
}

type OpenCodeGoUsage = NonNullable<OpenCodeGoTestPayload["usage"]>;

/** Minimum gap between automatic usage reloads (Test always reloads). */
const USAGE_REFRESH_INTERVAL_MS = 60_000;

function parseIsoMs(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

/** Remaining-quota tiles (same widget as Codex limits) for each reported usage window. */
export function buildOpenCodeGoLimitTiles(usage: OpenCodeGoUsage, now: Date): HTMLElement[] {
  const windows: Array<[string, OpenCodeGoUsageWindow | null | undefined]> = [
    ["5-hour limit", usage.rolling],
    ["Weekly limit", usage.weekly],
    ["Monthly limit", usage.monthly],
  ];
  const tiles: HTMLElement[] = [];
  for (const [label, window] of windows) {
    if (!window) continue;
    tiles.push(
      buildQuotaRow(
        {
          label,
          ariaLabel: `${label} remaining`,
          remainingPercent: 100 - window.percent,
          resetsAtMs: parseIsoMs(window.resets_at),
          detailLines: [`${Math.round(window.percent)}% used`],
        },
        now,
      ),
    );
  }
  return tiles;
}

const DEFAULT_OPENCODE_GO_MODELS = ["deepseek-v4.1-flash", "kimi-k3.1-pro"];
const COMPACT_MODEL_THRESHOLD = 10;
const COMPACT_PRIMARY_COUNT = 8;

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

function buildOpenCodeGoTooltip(model: OpenCodeGoModelPreset): TooltipContent {
  const namespacedId = `${OPENCODE_GO_MODEL_PREFIX}${model.id}`;
  const ctx = model.context_window ?? getModelContextWindow(namespacedId);
  const parts: string[] = [];
  const ctxLabel = formatContextLabel(ctx);
  if (ctxLabel) parts.push(ctxLabel);
  if (model.supports_vision) parts.push("Vision");
  if (model.thinking) parts.push("Thinking");
  parts.push("OpenCode Go");
  if (model.training) parts.push("Training opt-in");
  return {
    title: model.display_name,
    badge: model.id,
    publisher: model.publisher ?? null,
    desc: model.description ?? "Served via OpenCode Go.",
    meta: parts.join(" \u00b7 "),
    price: getModelListPrice(namespacedId),
  };
}

export interface OpenCodeGoCardDeps {
  callTool: CallTool;
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  tooltip: TooltipController;
  canCall?: () => boolean;
  onCatalogMutated?: (lsCacheWarmed: boolean) => void;
  isExternalWriteBusy?: () => boolean;
  onBusyChange?: (busy: boolean) => void;
  bumpSnapshotEpoch?: () => void;
  onStatusChange?: (configured: boolean) => void;
}

export function createOpenCodeGoCard(deps: OpenCodeGoCardDeps): {
  root: HTMLElement;
  refresh: () => Promise<void>;
  refreshUsage: () => Promise<void>;
  update: (externalWriteBusy?: boolean) => void;
  destroy: () => void;
} {
  let status: OpenCodeGoStatus | null = null;
  let busy = false;
  let destroyed = false;
  let externalWriteBusy = false;
  let editing = false;
  let clearConfirmOpen = false;
  let modelsExpanded = false;
  let refreshInFlight = false;
  let usageEpoch = 0;
  let usage: OpenCodeGoUsage | null = null;
  let usageError: string | null = null;
  let usageLoading = false;
  let usageLoadedAt = 0;
  const feedbackTimer = createAutoDismissTimer();
  const chipMap = new Map<
    string,
    { btn: HTMLButtonElement; labelEl: HTMLSpanElement; model: OpenCodeGoModelPreset }
  >();

  const card = el("section", "card prov-card");
  card.setAttribute("data-provider", "opencode-go");

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  provId.append(el("h3", "prov-title", "OpenCode Go"));
  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot");
  const statusText = el("span", null, "Not set");
  statusTag.append(statusDot, statusText);
  provId.append(statusTag);

  const actionsBox = el("div", "prov-actions");
  const getKeyBtn = el("button", "lnk", "Get API key ↗");
  getKeyBtn.type = "button";
  getKeyBtn.title = OPENCODE_GO_KEY_PORTAL_URL;
  getKeyBtn.addEventListener("click", () =>
    deps.onOpenExternalUrl(OPENCODE_GO_KEY_PORTAL_URL, "opencode.ai/console/go"),
  );
  const testBtn = el("button", "btn btn-sm", "Test");
  testBtn.type = "button";
  const replaceBtn = el("button", "lnk", "Replace");
  replaceBtn.type = "button";
  const clearBtn = el("button", "lnk-danger", "Clear");
  clearBtn.type = "button";
  actionsBox.append(getKeyBtn, testBtn, replaceBtn, clearBtn);
  hdr.append(provId, actionsBox);
  card.append(hdr);

  const keyRow = el("div", "key-row");
  const keyLabel = el("label", "visually-hidden", "OpenCode Go API key");
  keyLabel.setAttribute("for", "opencode-go-api-key");
  const keyInput = el("input", "inp mono");
  keyInput.id = "opencode-go-api-key";
  keyInput.type = "password";
  keyInput.autocomplete = "off";
  keyInput.spellcheck = false;
  keyInput.placeholder = "Paste OpenCode Go API key";
  const keyActRow = el("div", "act-row key-act-row");
  const saveBtn = el("button", "btn btn-primary btn-sm", "Save");
  saveBtn.type = "button";
  const cancelBtn = el("button", "btn btn-sm", "Cancel");
  cancelBtn.type = "button";
  keyActRow.append(saveBtn, cancelBtn);
  keyRow.append(keyLabel, keyInput, keyActRow);
  card.append(keyRow);

  const clearConfirmRow = el("div", "confirm-row");
  clearConfirmRow.hidden = true;
  clearConfirmRow.append(el("span", null, "Remove stored OpenCode Go API key?"));
  const confirmClearBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm clear");
  confirmClearBtn.type = "button";
  const cancelClearBtn = el("button", "btn btn-sm", "Cancel");
  cancelClearBtn.type = "button";
  clearConfirmRow.append(confirmClearBtn, cancelClearBtn);
  card.append(clearConfirmRow);

  const feedback = el("div", "status-line");
  feedback.setAttribute("role", "status");
  feedback.hidden = true;
  card.append(feedback);

  const modSec = el("div", "divider");
  const mh = el("div", "sec-h");
  mh.append(el("h4", "sec-t", "Enabled models"));
  const countEl = el("span", "sec-right sec-count num");
  countEl.setAttribute("role", "status");
  mh.append(countEl);
  modSec.append(mh);
  const chipStrip = el("div", "chip-strip");
  chipStrip.setAttribute("role", "group");
  chipStrip.setAttribute("aria-label", "Enabled OpenCode Go models");
  modSec.append(chipStrip);
  const toggleModelsRow = el("div", "act-row");
  const toggleModelsBtn = el("button", "lnk");
  toggleModelsBtn.type = "button";
  toggleModelsRow.append(toggleModelsBtn);
  toggleModelsRow.hidden = true;
  modSec.append(toggleModelsRow);
  const emptyNotice = el("div", "zero-models-note");
  emptyNotice.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const restoreBtn = el("button", "lnk", "Restore defaults");
  restoreBtn.type = "button";
  emptyNotice.append(restoreBtn);
  emptyNotice.hidden = true;
  modSec.append(emptyNotice);
  card.append(modSec);

  const limitsSec = el("section", "divider codex-limits");
  const limitsTitle = el("h4", "sec-t", "Usage limits");
  limitsTitle.id = "opencode-go-limits-title";
  limitsSec.setAttribute("aria-labelledby", limitsTitle.id);
  const limitsBody = el("div");
  limitsSec.append(limitsTitle, limitsBody);
  limitsSec.hidden = true;
  card.append(limitsSec);

  const limitsRenderer = createDeferredQuotaRenderer<{
    usage: OpenCodeGoUsage | null;
    usageError: string | null;
    usageLoading: boolean;
    now: Date;
  }>({
    root: limitsSec,
    body: limitsBody,
    onRender: ({ usage: nextUsage, usageError: nextErr, usageLoading: nextLoading, now }) => {
      const tiles = nextUsage ? buildOpenCodeGoLimitTiles(nextUsage, now) : [];
      if (tiles.length > 0) {
        const grid = el("div", tiles.length >= 3 ? "quota-grid cols-3" : "quota-grid");
        grid.append(...tiles);
        limitsBody.append(grid);
      }
      const note =
        nextErr ??
        (tiles.length > 0
          ? null
          : nextLoading
            ? "Loading usage limits\u2026"
            : "Usage limits unavailable");
      if (note) limitsBody.append(el("p", "codex-limit-note", note));
    },
  });

  function renderLimits(): void {
    const configured = status?.api_key_configured ?? false;
    const nowMs = Date.now();
    const now = new Date(nowMs);
    const isIsoElapsed = (raw: string | null | undefined): boolean => {
      const ms = parseIsoMs(raw);
      return ms !== null && ms <= nowMs;
    };
    const resetFlags = usage
      ? [
          isIsoElapsed(usage.rolling?.resets_at),
          isIsoElapsed(usage.weekly?.resets_at),
          isIsoElapsed(usage.monthly?.resets_at),
        ]
      : null;
    const sig = configured
      ? JSON.stringify([configured, usage, usageError, usageLoading, resetFlags, localDayKey(now)])
      : "hidden";
    limitsRenderer.update(configured, sig, { usage, usageError, usageLoading, now });
  }

  function applyUsageResult(outcome: SidecarApiOutcome<OpenCodeGoTestPayload>): void {
    usageLoadedAt = Date.now();
    if (outcome.ok && outcome.data.ok) {
      usage = outcome.data.usage ?? null;
      usageError = null;
    } else {
      usageError = outcome.ok ? outcome.data.message : outcome.error;
    }
  }

  function canCallNow(): boolean {
    return deps.canCall ? deps.canCall() : true;
  }

  async function loadUsage(): Promise<void> {
    if (destroyed || !canCallNow() || !status?.api_key_configured || usageLoading || busy) return;
    const epoch = usageEpoch;
    usageLoading = true;
    renderLimits();
    const outcome = await deps.callTool("test_opencode_go", {}, parseOpenCodeGoTestPayload);
    usageLoading = false;
    if (destroyed) return;
    if (epoch !== usageEpoch || !status?.api_key_configured) {
      renderLimits();
      return;
    }
    applyUsageResult(outcome);
    renderLimits();
  }

  async function refreshUsage(): Promise<void> {
    if (!canCallNow()) return;
    if (status === null) {
      await refresh();
      return;
    }
    if (Date.now() - usageLoadedAt < USAGE_REFRESH_INTERVAL_MS) return;
    await loadUsage();
  }

  function showFeedback(kind: "ok" | "err" | "info", text: string): void {
    feedbackTimer.cancel();
    feedback.className = `status-line ${kind}`;
    feedback.textContent = text;
    feedback.hidden = text.length === 0;
    if (kind === "ok" && text.length > 0) {
      feedbackTimer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => {
        feedback.textContent = "";
        feedback.hidden = true;
      });
    }
  }

  function isExternalBusy(): boolean {
    return externalWriteBusy || (deps.isExternalWriteBusy?.() ?? false);
  }

  function isInteractive(): boolean {
    return !destroyed && !busy && !isExternalBusy() && canCallNow();
  }

  function render(): void {
    const configured = status?.api_key_configured ?? false;
    const interactive = isInteractive();
    if (!configured) clearConfirmOpen = false;
    statusDot.className = configured ? "sdot ok" : "sdot";
    statusText.textContent = configured
      ? status?.api_key_hint ?? "Connected"
      : "Not set";
    const showKeyRow = !configured || editing;
    keyRow.hidden = !showKeyRow;
    getKeyBtn.hidden = configured;
    cancelBtn.hidden = !configured;
    testBtn.hidden = !configured;
    replaceBtn.hidden = !configured || editing;
    clearBtn.hidden = !configured;
    clearConfirmRow.hidden = !configured || !clearConfirmOpen;
    const hasDraft = keyInput.value.trim().length > 0;
    keyInput.disabled = !interactive;
    saveBtn.disabled = !interactive || !hasDraft;
    cancelBtn.disabled = !interactive;
    replaceBtn.disabled = !interactive;
    testBtn.disabled = !interactive || (editing && hasDraft);
    clearBtn.disabled = !interactive;
    confirmClearBtn.disabled = !interactive;
    cancelClearBtn.disabled = !interactive;
    restoreBtn.disabled = !interactive;

    const enabled = new Set(status?.enabled_models ?? []);
    countEl.textContent = `${enabled.size} enabled`;
    const presets = status?.supported_models ?? [];
    const extra = [...enabled].filter((id) => !presets.some((p) => p.id === id));
    const items: OpenCodeGoModelPreset[] = [
      ...presets,
      ...extra.map((id) => ({ id, display_name: id })),
    ];
    const compactItems = items.filter(
      (model, idx) => idx < COMPACT_PRIMARY_COUNT || enabled.has(model.id),
    );
    const canCollapse =
      items.length > COMPACT_MODEL_THRESHOLD && compactItems.length < items.length;
    const visibleItems = canCollapse && !modelsExpanded ? compactItems : items;
    toggleModelsRow.hidden = !canCollapse;
    if (canCollapse) {
      toggleModelsBtn.textContent = modelsExpanded
        ? "Show fewer"
        : `Show all ${items.length} models`;
      toggleModelsBtn.setAttribute("aria-expanded", String(modelsExpanded));
      toggleModelsBtn.disabled = !interactive;
    }

    const itemIds = new Set(items.map((m) => m.id));
    for (const id of chipMap.keys()) {
      if (!itemIds.has(id)) {
        chipMap.delete(id);
      }
    }

    const visibleChips: HTMLButtonElement[] = [];
    for (const model of visibleItems) {
      let entry = chipMap.get(model.id);
      if (!entry) {
        const chip = el("button", "m-chip");
        chip.type = "button";
        chip.setAttribute("role", "checkbox");
        const chk = el("span", "chk");
        chk.append(createIcon("check"));
        const labelEl = el("span", null, model.display_name);
        chip.append(chk, labelEl);
        entry = { btn: chip, labelEl, model };
        const currentEntry = entry;
        chip.addEventListener("mouseenter", () =>
          deps.tooltip.showInfo(chip, buildOpenCodeGoTooltip(currentEntry.model)),
        );
        chip.addEventListener("mouseleave", () => deps.tooltip.scheduleHide());
        chip.addEventListener("focus", () =>
          deps.tooltip.showInfo(chip, buildOpenCodeGoTooltip(currentEntry.model)),
        );
        chip.addEventListener("blur", () => deps.tooltip.hideNow());
        chip.addEventListener("click", () => {
          deps.tooltip.hideNow();
          void toggleModel(currentEntry.model.id);
        });
        chipMap.set(model.id, entry);
      } else {
        entry.model = model;
      }
      entry.btn.setAttribute("aria-checked", String(enabled.has(model.id)));
      entry.btn.disabled = !interactive;
      if (entry.labelEl.textContent !== model.display_name) {
        entry.labelEl.textContent = model.display_name;
      }
      visibleChips.push(entry.btn);
    }
    const sameOrder =
      chipStrip.children.length === visibleChips.length &&
      visibleChips.every((chip, idx) => chipStrip.children[idx] === chip);
    if (!sameOrder) {
      deps.tooltip.hideIfInside(chipStrip);
      const prevFocused =
        typeof document !== "undefined" ? (document.activeElement as HTMLElement | null) : null;
      chipStrip.replaceChildren(...visibleChips);
      if (prevFocused && visibleChips.includes(prevFocused as HTMLButtonElement)) {
        prevFocused.focus();
      }
    }
    modSec.hidden = !configured;
    if (!configured) {
      deps.tooltip.hideIfInside(chipStrip);
    }
    emptyNotice.hidden = !configured || enabled.size > 0;
    if (!configured) {
      usage = null;
      usageError = null;
      usageLoadedAt = 0;
    }
    renderLimits();
  }

  async function save(args: Record<string, unknown>, okText: string): Promise<boolean> {
    if (!isInteractive()) return false;
    busy = true;
    deps.bumpSnapshotEpoch?.();
    deps.onBusyChange?.(true);
    clearConfirmOpen = false;
    if ("api_key" in args) {
      usageEpoch += 1;
    }
    render();
    try {
      const outcome = await deps.callTool("save_opencode_go", args, parseOpenCodeGoStatus);
      if (destroyed) return false;
      if (outcome.ok) {
        deps.bumpSnapshotEpoch?.();
        status = outcome.data;
        if (args.api_key === "clear") {
          editing = false;
          keyInput.value = "";
        }
        setLiveOpenCodeGoModelPrices(outcome.data.supported_models);
        deps.onStatusChange?.(outcome.data.api_key_configured);
        showFeedback("ok", okText);
        deps.onCatalogMutated?.(outcome.data.ls_catalog_refreshed === true);
      } else {
        showFeedback("err", outcome.error);
      }
      return outcome.ok;
    } catch (err) {
      if (!destroyed) {
        showFeedback("err", formatCaughtError(err));
      }
      return false;
    } finally {
      busy = false;
      if (!destroyed) {
        deps.onBusyChange?.(false);
        render();
      }
    }
  }

  async function toggleModel(id: string): Promise<void> {
    if (!status || !isInteractive()) return;
    const current = status.enabled_models;
    const next = current.includes(id) ? current.filter((m) => m !== id) : [...current, id];
    await save({ enabled_models: next }, "Models updated");
  }

  toggleModelsBtn.addEventListener("click", () => {
    modelsExpanded = !modelsExpanded;
    render();
  });

  restoreBtn.addEventListener("click", () => {
    void save({ enabled_models: DEFAULT_OPENCODE_GO_MODELS }, "Default models restored");
  });

  saveBtn.addEventListener("click", () => {
    const key = keyInput.value.trim();
    if (!key) return;
    void save({ api_key: { set: key } }, "API key saved").then((ok) => {
      if (destroyed) return;
      if (ok) {
        keyInput.value = "";
        editing = false;
        render();
        void runTest();
      }
    });
  });
  keyInput.addEventListener("input", () => {
    const interactive = isInteractive();
    const hasDraft = keyInput.value.trim().length > 0;
    saveBtn.disabled = !interactive || !hasDraft;
    testBtn.disabled = !interactive || (editing && hasDraft);
  });
  keyInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape" && editing) {
      event.preventDefault();
      editing = false;
      clearConfirmOpen = false;
      keyInput.value = "";
      render();
      return;
    }
    if (event.key === "Enter" && !saveBtn.disabled) {
      event.preventDefault();
      saveBtn.click();
    }
  });
  cancelBtn.addEventListener("click", () => {
    editing = false;
    clearConfirmOpen = false;
    keyInput.value = "";
    render();
  });
  replaceBtn.addEventListener("click", () => {
    editing = true;
    clearConfirmOpen = false;
    render();
    keyInput.focus();
  });
  clearBtn.addEventListener("click", () => {
    if (!isInteractive()) return;
    clearConfirmOpen = !clearConfirmOpen;
    if (clearConfirmOpen) {
      editing = false;
      keyInput.value = "";
    }
    render();
  });
  cancelClearBtn.addEventListener("click", () => {
    clearConfirmOpen = false;
    render();
  });
  confirmClearBtn.addEventListener("click", () => {
    if (!isInteractive()) return;
    editing = false;
    keyInput.value = "";
    void save({ api_key: "clear" }, "API key removed");
  });

  async function runTest(): Promise<void> {
    if (!isInteractive()) return;
    busy = true;
    deps.onBusyChange?.(true);
    clearConfirmOpen = false;
    usageEpoch += 1;
    const epoch = usageEpoch;
    showFeedback("info", "Testing…");
    render();
    try {
      const outcome = await deps.callTool("test_opencode_go", {}, parseOpenCodeGoTestPayload);
      if (destroyed) return;
      if (epoch === usageEpoch && status?.api_key_configured) {
        applyUsageResult(outcome);
      }
      if (outcome.ok) {
        const usageLine = formatUsageLine(outcome.data.usage);
        showFeedback(
          outcome.data.ok ? "ok" : "err",
          usageLine ? `${outcome.data.message} · ${usageLine}` : outcome.data.message,
        );
      } else {
        showFeedback("err", outcome.error);
      }
    } catch (err) {
      if (!destroyed) {
        showFeedback("err", formatCaughtError(err));
      }
    } finally {
      busy = false;
      if (!destroyed) {
        deps.onBusyChange?.(false);
        render();
      }
    }
  }
  testBtn.addEventListener("click", () => void runTest());

  async function refresh(): Promise<void> {
    if (destroyed || refreshInFlight || !canCallNow()) return;
    refreshInFlight = true;
    try {
      const outcome = await deps.callTool("get_opencode_go", {}, parseOpenCodeGoStatus);
      if (destroyed) return;
      if (outcome.ok) {
        status = outcome.data;
        setLiveOpenCodeGoModelPrices(outcome.data.supported_models);
        clearConfirmOpen = false;
        deps.onStatusChange?.(outcome.data.api_key_configured);
      }
      render();
      await loadUsage();
    } finally {
      refreshInFlight = false;
    }
  }

  function destroy(): void {
    if (destroyed) return;
    destroyed = true;
    feedbackTimer.cancel();
    limitsRenderer.destroy();
    deps.tooltip.hideIfInside(card);
    hideQuotaPopoverIfInside(card);
  }

  render();
  return {
    root: card,
    refresh,
    refreshUsage,
    update: (nextExternalWriteBusy?: boolean) => {
      if (destroyed) return;
      if (nextExternalWriteBusy !== undefined) {
        externalWriteBusy = nextExternalWriteBusy;
      }
      render();
    },
    destroy,
  };
}
