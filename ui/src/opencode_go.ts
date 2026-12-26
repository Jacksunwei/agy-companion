import {
  buildQuotaRow,
  createDeferredQuotaRenderer,
  hideQuotaPopoverIfInside,
  localDayKey,
  type StaleTileOptions,
} from "./codex_limits.ts";
import {
  el,
  type TooltipContent,
  type TooltipController,
} from "./dom.ts";
import {
  getModelContextWindow,
  getModelListPrice,
  setLiveOpenCodeGoModelPrices,
} from "./pricing.ts";
import {
  createApiKeySection,
  createModelChipStrip,
  type ModelChipItem,
} from "./provider_card.ts";
import { FEEDBACK_AUTO_DISMISS_MS, createAutoDismissTimer } from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import type { OpenCodeGoUsage, OpenCodeGoUsageWindow } from "./types.ts";
import { formatCaughtError } from "./decoder_primitives.ts";

export type { OpenCodeGoUsage, OpenCodeGoUsageWindow };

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
  cache_write_per_m?: number;
  output_per_m?: number;
};

export type OpenCodeGoStatus = {
  api_key_configured: boolean;
  api_key_hint: string | null;
  enabled_models: string[];
  supported_models: OpenCodeGoModelPreset[];
  ls_catalog_refreshed?: boolean;
};

export type OpenCodeGoTestPayload = {
  ok: boolean;
  message: string;
  usage?: OpenCodeGoUsage | null;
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
      if (typeof m.cache_write_per_m === "number" && Number.isFinite(m.cache_write_per_m)) {
        item.cache_write_per_m = m.cache_write_per_m;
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

/** Minimum gap between automatic usage reloads (Test always reloads). */
const USAGE_REFRESH_INTERVAL_MS = 60_000;

function parseIsoMs(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

/** Remaining-quota tiles (same widget as Codex limits) for each reported usage window. */
export function buildOpenCodeGoLimitTiles(
  usage: OpenCodeGoUsage,
  now: Date,
  compact = false,
  opts?: StaleTileOptions,
): HTMLElement[] {
  const windows: Array<[string, string, OpenCodeGoUsageWindow | null | undefined]> = [
    ["5-hour limit", "5h", usage.rolling],
    ["Weekly limit", "Wk", usage.weekly],
    ["Monthly limit", "Mo", usage.monthly],
  ];
  const tiles: HTMLElement[] = [];
  for (const [label, shortLabel, window] of windows) {
    if (!window) continue;
    tiles.push(
      buildQuotaRow(
        {
          label,
          shortLabel: compact ? shortLabel : undefined,
          compact,
          ariaLabel: `${label} remaining`,
          remainingPercent: 100 - window.percent,
          resetsAtMs: parseIsoMs(window.resets_at),
          stale: opts?.stale,
          staleDetail: opts?.staleDetail,
          detailLines: [`${Math.round(window.percent)}% used`],
        },
        now,
      ),
    );
  }
  return tiles;
}

const DEFAULT_OPENCODE_GO_MODELS = ["kimi-k3.1-pro", "deepseek-v4.1-flash"];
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
  const ctx = model.context_window ?? getModelContextWindow(model.id, "opencode-go");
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
    price: getModelListPrice(model.id, "opencode-go"),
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
  onStatusChange?: (configured: boolean, hasEnabledModels: boolean) => void;
  onUsageChange?: (
    usage: OpenCodeGoUsage | null,
    error: string | null,
    loading: boolean,
  ) => void;
}

export interface OpenCodeGoCardController {
  root: HTMLElement;
  refresh: () => Promise<void>;
  refreshUsage: () => Promise<void>;
  update: (externalWriteBusy?: boolean) => void;
  destroy: () => void;
}

export function createOpenCodeGoCard(deps: OpenCodeGoCardDeps): OpenCodeGoCardController {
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

  const canCallNow = (): boolean => (deps.canCall ? deps.canCall() : true);
  const isExternalBusy = (): boolean =>
    externalWriteBusy || (deps.isExternalWriteBusy?.() ?? false);
  const isInteractive = (): boolean =>
    !destroyed && !busy && !isExternalBusy() && canCallNow();

  const keySection = createApiKeySection({
    provider: "opencode-go",
    title: "OpenCode Go",
    inputId: "opencode-go-api-key",
    inputLabel: "OpenCode Go API key",
    unconfiguredPlaceholder: "Paste OpenCode Go API key",
    replacePlaceholder: "Paste OpenCode Go API key",
    confirmClearPrompt: "Remove stored OpenCode Go API key?",
    configuredFallbackText: "Connected",
    keyPortalUrl: OPENCODE_GO_KEY_PORTAL_URL,
    keyPortalDisplay: "opencode.ai/console/go",
    getKeyVisibility: "when-unconfigured",
    feedbackTarget: "status-line",
    onOpenExternalUrl: deps.onOpenExternalUrl,
    onDraftChange: () => {
      const interactive = isInteractive();
      const hasDraft = keySection.getDraftValue().trim().length > 0;
      keySection.setSaveAndTestDisabled(
        !interactive || !hasDraft,
        !interactive || (editing && hasDraft),
      );
    },
    onOpenKeyEdit: () => {
      editing = true;
      clearConfirmOpen = false;
      render();
      keySection.focusKeyInput();
    },
    onCancelKeyEdit: () => {
      editing = false;
      clearConfirmOpen = false;
      keySection.clearKeyInputDom();
      render();
    },
    onSaveKey: () => {
      const key = keySection.getDraftValue().trim();
      if (!key) return;
      void save({ api_key: { set: key } }, "API key saved").then((ok) => {
        if (destroyed) return;
        if (ok) {
          keySection.clearKeyInputDom();
          editing = false;
          render();
          void runTest();
        }
      });
    },
    onTestConnection: () => void runTest(),
    onToggleClearConfirm: () => {
      if (!isInteractive()) return;
      clearConfirmOpen = !clearConfirmOpen;
      if (clearConfirmOpen) {
        editing = false;
        keySection.clearKeyInputDom();
      }
      render();
    },
    onCancelClear: () => {
      clearConfirmOpen = false;
      render();
    },
    onClearKey: () => {
      if (!isInteractive()) return;
      editing = false;
      keySection.clearKeyInputDom();
      void save({ api_key: "clear" }, "API key removed");
    },
  });
  const card = keySection.root;

  const toggleModelsRow = el("div", "act-row");
  const toggleModelsBtn = el("button", "lnk");
  toggleModelsBtn.type = "button";
  toggleModelsRow.append(toggleModelsBtn);
  toggleModelsRow.hidden = true;
  toggleModelsBtn.addEventListener("click", () => {
    modelsExpanded = !modelsExpanded;
    render();
  });

  const chipStripCtrl = createModelChipStrip({
    ariaLabel: "Enabled OpenCode Go models",
    tooltip: deps.tooltip,
    dividerBefore: true,
    countClass: "sec-right sec-count num",
    feedbackPlacement: "status-line",
    belowChipsSlot: toggleModelsRow,
    onToggleModel: (id) => {
      void toggleModel(id);
    },
    onRestoreDefaultModels: () => {
      void save({ enabled_models: DEFAULT_OPENCODE_GO_MODELS }, "Default models restored");
    },
  });
  card.append(chipStripCtrl.root);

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

  function notifyUsageChange(): void {
    deps.onUsageChange?.(usage, usageError, usageLoading);
  }

  function applyUsageResult(outcome: SidecarApiOutcome<OpenCodeGoTestPayload>): void {
    usageLoadedAt = Date.now();
    if (outcome.ok && outcome.data.ok) {
      usage = outcome.data.usage ?? null;
      usageError = null;
    } else {
      usageError = outcome.ok ? outcome.data.message : outcome.error;
    }
    notifyUsageChange();
  }

  async function loadUsage(): Promise<void> {
    if (destroyed || !canCallNow() || !status?.api_key_configured || usageLoading || busy) return;
    const epoch = usageEpoch;
    usageLoading = true;
    notifyUsageChange();
    renderLimits();
    const outcome = await deps.callTool("test_opencode_go", {}, parseOpenCodeGoTestPayload);
    usageLoading = false;
    if (destroyed) return;
    if (epoch !== usageEpoch || !status?.api_key_configured) {
      notifyUsageChange();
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
    keySection.setFeedbackDom(text.length > 0 ? { tone: kind, text } : null);
    if (kind === "ok" && text.length > 0) {
      feedbackTimer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => {
        keySection.setFeedbackDom(null);
      });
    }
  }

  function render(): void {
    const configured = status?.api_key_configured ?? false;
    const interactive = isInteractive();
    if (!configured) clearConfirmOpen = false;
    const draft = keySection.getDraftValue();
    const hasDraft = draft.trim().length > 0;

    keySection.update({
      configured,
      apiKeyHint: status?.api_key_hint ?? null,
      keyEditOpen: editing,
      clearConfirmOpen,
      canCall: !destroyed && canCallNow(),
      writeBusy: busy || isExternalBusy(),
      saving: false,
      testing: false,
      clearing: false,
      draft,
      syncInputValue: false,
      inputDisabled: !interactive,
      cancelEditDisabled: !interactive,
      cancelClearDisabled: !interactive,
      testDisabled: !interactive || (editing && hasDraft),
    });

    const enabled = new Set(status?.enabled_models ?? []);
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

    const chipItems: ModelChipItem[] = visibleItems.map((model) => ({
      id: model.id,
      label: model.display_name,
      tooltip: { kind: "info", content: buildOpenCodeGoTooltip(model) },
    }));

    chipStripCtrl.update({
      visible: configured,
      items: chipItems,
      enabledIds: enabled,
      canCall: !destroyed && canCallNow(),
      writeBusy: busy || isExternalBusy(),
    });

    if (!configured && (usage !== null || usageError !== null || usageLoadedAt !== 0)) {
      usage = null;
      usageError = null;
      usageLoadedAt = 0;
      notifyUsageChange();
    }
    renderLimits();
  }

  async function save(args: SidecarToolArgsMap["save_opencode_go"], okText: string): Promise<boolean> {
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
          keySection.clearKeyInputDom();
        }
        setLiveOpenCodeGoModelPrices(outcome.data.supported_models);
        deps.onStatusChange?.(
          outcome.data.api_key_configured,
          outcome.data.enabled_models.length > 0,
        );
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
        deps.onStatusChange?.(
          outcome.data.api_key_configured,
          outcome.data.enabled_models.length > 0,
        );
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
    chipStripCtrl.destroy();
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
