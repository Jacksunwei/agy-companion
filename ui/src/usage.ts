import { mergeUsageModelRows, rankBreakdownRows, safeNonNeg } from "./breakdown.ts";
import {
  el,
  formatBarUsd,
  formatCompactTokens,
  formatLatencyMs,
  formatShortDate,
  formatUsd,
  formatUsdCompact,
  formatUsdTerm,
  type TooltipController,
} from "./dom.ts";
import {
  estimateUsageSummaryCosts,
  formatModelLabel,
  formatProviderBadge,
  formatProviderFullName,
  getLiveOpenCodeGoPriceRevision,
  getLiveOpenRouterPriceRevision,
  isBuiltinProvider,
  usageModelKey,
  type CostBreakdown,
} from "./pricing.ts";
import {
  DEFAULT_CODEX_MODEL_PRESETS,
  DEFAULT_MODEL_PRESETS,
  DEFAULT_OLLAMA_MODEL_PRESETS,
} from "./catalogs.ts";
import type {
  AppState,
  UsageBreakdownRow,
  UsageBucket,
  UsageGroup,
  UsageRange,
  UsageUnit,
} from "./types.ts";

export interface UsageViewActions {
  onSelectRange: (range: UsageRange) => void;
  onSelectUnit: (unit: UsageUnit) => void;
  onSelectGroup: (group: UsageGroup) => void;
}

export interface UsageController {
  update: (state: AppState, actions: UsageViewActions, immediate?: boolean) => void;
  clearPending: () => void;
  destroy: () => void;
}

interface BucketMetric {
  bucket: UsageBucket;
  label: string;
  requests: number;
  bIn: number;
  bCached: number;
  bNew: number;
  bOut: number;
  bTok: number;
  bCost: CostBreakdown | null;
  total: number;
  segCache: number;
  segNew: number;
  segOut: number;
  displayVal: string;
  barVal: string;
}

function formatBucketCalls(requests: number): string {
  const safeRequests = safeNonNeg(requests);
  return safeRequests === 1 ? "1 call" : `${safeRequests.toLocaleString("en-US")} calls`;
}

function buildUsageBarTooltipContent(
  metric: BucketMetric,
  isPeak: boolean,
  useCostScale: boolean,
): DocumentFragment {
  const frag = document.createDocumentFragment();

  const hdr = el("div", "bt-hdr");
  const title = el("span", "bt-title");
  title.append(el("span", null, metric.label));
  if (isPeak && metric.requests > 0) {
    title.append(el("span", "tag tag-brand tag-xs", "Peak"));
  }
  hdr.append(title, el("span", "bt-total num", metric.displayVal));
  frag.append(hdr);

  if (metric.requests <= 0) {
    frag.append(el("div", "bt-empty", "No activity \u00b7 0 calls"));
    return frag;
  }

  const rows = el("div", "bt-rows num");
  const rowSpecs: ReadonlyArray<readonly [string, string, number, number | null]> = [
    ["seg-cache", "Cache read", metric.bCached, metric.bCost ? metric.bCost.cachedReadUsd : null],
    ["seg-new", "New input", metric.bNew, metric.bCost ? metric.bCost.newInputUsd + metric.bCost.cacheWriteUsd : null],
    ["seg-out", "Output", metric.bOut, metric.bCost ? metric.bCost.outputUsd : null],
  ];
  for (const [dotCls, name, segTok, segUsd] of rowSpecs) {
    const k = el("span", "bt-k");
    k.append(el("span", `ldot ${dotCls}`), el("span", null, name));
    const tokStr = formatCompactTokens(segTok);
    if (segUsd === null) {
      const row = el("div", "bt-row is-tok-only");
      row.append(k, el("span", "bt-val", tokStr));
      rows.append(row);
    } else {
      const usdStr = formatUsdTerm(segUsd);
      const row = el("div", "bt-row");
      row.append(
        k,
        el("span", "bt-tok", useCostScale ? tokStr : usdStr),
        el("span", "bt-val", useCostScale ? usdStr : tokStr),
      );
      rows.append(row);
    }
  }
  frag.append(rows);

  const footParts: string[] = [formatBucketCalls(metric.requests)];
  if (metric.bIn > 0) {
    const bCachePct = Math.min(100, Math.round((metric.bCached / metric.bIn) * 100));
    footParts.push(`${bCachePct}% cache`);
  }
  if (metric.bCost !== null && metric.bCost.cacheSavingsUsd >= 0.01) {
    footParts.push(`${formatUsdCompact(metric.bCost.cacheSavingsUsd)} saved`);
  }
  frag.append(el("div", "bt-foot num", footParts.join(" \u00b7 ")));

  return frag;
}

function setSegmentWidth(node: HTMLElement, value: number, total: number): void {
  const pct = total > 0 && Number.isFinite(value) && value > 0
    ? Math.max(0, Math.min(100, (value / total) * 100))
    : 0;
  node.style.width = `${pct.toFixed(1)}%`;
}

function setSegmentHeight(node: HTMLElement, value: number, total: number): void {
  const pct = total > 0 && Number.isFinite(value) && value > 0
    ? Math.max(0, Math.min(100, (value / total) * 100))
    : 0;
  node.style.height = `${pct.toFixed(1)}%`;
}

const ALL_BAR_VALUES_MAX_BUCKETS = 8;
const SPARSE_BAR_VALUE_SLOTS = 6;
const SPARSE_NEIGHBOR_HEIGHT_TOLERANCE = 0.05;

/**
 * Selects bucket indices whose bar values should be rendered above the bars.
 * Shows every non-zero bar for <= 8 buckets, and a spaced, non-colliding
 * subset of prominent bars when there are more than 8 buckets.
 */
export function pickBarValueIndices(
  totals: ReadonlyArray<number>,
  maxVal: number,
): Set<number> {
  const n = totals.length;
  const selected = new Set<number>();
  if (n === 0 || !Number.isFinite(maxVal) || maxVal <= 0) {
    return selected;
  }

  if (n <= ALL_BAR_VALUES_MAX_BUCKETS) {
    for (let i = 0; i < n; i += 1) {
      if (totals[i] > 0) {
        selected.add(i);
      }
    }
    return selected;
  }

  const minGap = Math.max(2, Math.ceil(n / SPARSE_BAR_VALUE_SLOTS));
  const neighborReach = n > 18 ? 2 : 1;
  const heightTolerance = maxVal * SPARSE_NEIGHBOR_HEIGHT_TOLERANCE;

  const candidates: number[] = [];
  for (let i = 0; i < n; i += 1) {
    if (totals[i] > 0) {
      candidates.push(i);
    }
  }
  candidates.sort((a, b) => totals[b] - totals[a] || a - b);

  for (const idx of candidates) {
    let tooClose = false;
    for (const chosen of selected) {
      if (Math.abs(idx - chosen) < minGap) {
        tooClose = true;
        break;
      }
    }
    if (tooClose) continue;

    let blockedByTallerNeighbor = false;
    const start = Math.max(0, idx - neighborReach);
    const end = Math.min(n - 1, idx + neighborReach);
    for (let j = start; j <= end; j += 1) {
      if (j !== idx && totals[j] > totals[idx] + heightTolerance) {
        blockedByTallerNeighbor = true;
        break;
      }
    }
    if (blockedByTallerNeighbor) continue;

    selected.add(idx);
  }

  return selected;
}

function formatBucketLabel(label: string, range: UsageRange): string {
  if (range === "1d") return label;
  return formatShortDate(label);
}

function pickAxisLabels(
  labels: ReadonlyArray<string>,
  range: UsageRange,
): string[] {
  if (labels.length === 0) return [];
  if (labels.length <= 4) {
    return labels.map((l) => formatBucketLabel(l, range));
  }
  const indices = [
    0,
    Math.floor((labels.length - 1) / 3),
    Math.floor(((labels.length - 1) * 2) / 3),
    labels.length - 1,
  ];
  const seen = new Set<number>();
  const out: string[] = [];
  for (const idx of indices) {
    if (!seen.has(idx)) {
      seen.add(idx);
      out.push(formatBucketLabel(labels[idx], range));
    }
  }
  return out;
}

interface ProjectDisplayLabel {
  label: string;
  title: string;
  isUnattributed: boolean;
}

function splitProjectSegments(normalizedPath: string): { basename: string; parent: string } {
  const cleaned = normalizedPath.replace(/\\/g, "/").replace(/\/+$/, "");
  const segments = cleaned.split("/").filter((seg) => seg.length > 0);
  if (segments.length === 0) {
    return { basename: "/", parent: "" };
  }
  const basename = segments[segments.length - 1];
  const parent = segments.length >= 2 ? segments[segments.length - 2] : "";
  return { basename, parent };
}

const AGY_PROJECT_KEY_PREFIX = "agy:";

function buildProjectLabelMap(
  rows: ReadonlyArray<Pick<UsageBreakdownRow, "key" | "project_display_name">>,
): Map<string, ProjectDisplayLabel> {
  const uniqueFallbackPaths = new Set<string>();
  const basenameCounts = new Map<string, number>();

  for (const row of rows) {
    const key = row.key;
    const displayName = row.project_display_name?.trim() ?? "";
    if (!key || displayName || key.startsWith(AGY_PROJECT_KEY_PREFIX) || uniqueFallbackPaths.has(key)) {
      continue;
    }
    uniqueFallbackPaths.add(key);
    const { basename } = splitProjectSegments(key);
    basenameCounts.set(basename, (basenameCounts.get(basename) ?? 0) + 1);
  }

  const out = new Map<string, ProjectDisplayLabel>();
  for (const row of rows) {
    const key = row.key;
    if (out.has(key)) continue;
    if (key === "") {
      out.set(key, {
        label: "Unattributed",
        title: "Calls without workspace attribution",
        isUnattributed: true,
      });
      continue;
    }
    const displayName = row.project_display_name?.trim() ?? "";
    const isAgyKey = key.startsWith(AGY_PROJECT_KEY_PREFIX);
    if (displayName) {
      out.set(key, {
        label: displayName,
        title: isAgyKey ? displayName : key,
        isUnattributed: false,
      });
      continue;
    }
    if (isAgyKey) {
      const stripped = key.slice(AGY_PROJECT_KEY_PREFIX.length) || key;
      out.set(key, {
        label: stripped,
        title: stripped,
        isUnattributed: false,
      });
      continue;
    }
    const { basename, parent } = splitProjectSegments(key);
    const isDuplicate = (basenameCounts.get(basename) ?? 0) > 1;
    out.set(key, {
      label: isDuplicate && parent ? `${parent}/${basename}` : basename,
      title: key,
      isUnattributed: false,
    });
  }
  return out;
}

export function computeUsageSignature(state: AppState): string {
  return JSON.stringify([
    state.usageRange,
    state.usageUnit,
    state.usageGroup,
    state.usageLoading,
    state.usageError,
    state.usageSummary,
    state.snapshot?.supported_models ?? null,
    state.snapshot?.supported_codex_models ?? null,
    state.snapshot?.supported_ollama_models ?? null,
    getLiveOpenRouterPriceRevision(),
    getLiveOpenCodeGoPriceRevision(),
  ]);
}

export function createUsageController(
  panel: HTMLElement,
  tooltip: TooltipController,
): UsageController {
  let lastSig: string | null = null;
  let pendingState: AppState | null = null;
  let pendingActions: UsageViewActions | null = null;
  let destroyed = false;

  const commit = (state: AppState, actions: UsageViewActions, sig: string): void => {
    const activeEl = document.activeElement;
    const focusedCtrl =
      activeEl instanceof HTMLElement && panel.contains(activeEl)
        ? activeEl.getAttribute("data-usage-ctrl")
        : null;

    pendingState = null;
    pendingActions = null;
    tooltip.hideIfInside(panel);
    panel.replaceChildren(buildUsageView(state, actions, tooltip));
    lastSig = sig;

    if (focusedCtrl) {
      const nextCtrl = Array.from(
        panel.querySelectorAll("button[data-usage-ctrl]"),
      ).find((btn) => btn.getAttribute("data-usage-ctrl") === focusedCtrl);
      if (nextCtrl instanceof HTMLElement) {
        nextCtrl.focus();
      }
    }
  };

  const unsubscribeHide = tooltip.onHide(() => {
    if (destroyed || panel.hidden || pendingState === null || pendingActions === null) return;
    const nextState = pendingState;
    const nextActions = pendingActions;
    pendingState = null;
    pendingActions = null;
    const nextSig = computeUsageSignature(nextState);
    if (nextSig !== lastSig) {
      commit(nextState, nextActions, nextSig);
    }
  });

  return {
    update: (state: AppState, actions: UsageViewActions, immediate = false): void => {
      if (destroyed) return;
      const sig = computeUsageSignature(state);
      if (sig === lastSig) {
        pendingState = null;
        pendingActions = null;
        return;
      }
      if (!immediate && tooltip.isOpenInside(panel)) {
        pendingState = state;
        pendingActions = actions;
        return;
      }
      commit(state, actions, sig);
    },
    clearPending: (): void => {
      pendingState = null;
      pendingActions = null;
    },
    destroy: (): void => {
      destroyed = true;
      pendingState = null;
      pendingActions = null;
      unsubscribeHide();
    },
  };
}

export function buildUsageView(
  state: AppState,
  actions: UsageViewActions,
  tooltip?: TooltipController,
): DocumentFragment {
  const frag = document.createDocumentFragment();

  // Filter row: Today | 7 days | 30 days  +  $ | Tokens
  const filters = el("div", "usage-filters");

  const rangeSeg = el("div", "pill-seg");
  rangeSeg.setAttribute("role", "group");
  rangeSeg.setAttribute("aria-label", "Usage time range");
  const ranges: ReadonlyArray<{ id: UsageRange; label: string }> = [
    { id: "1d", label: "Today" },
    { id: "7d", label: "7 days" },
    { id: "30d", label: "30 days" },
  ];
  for (const r of ranges) {
    const b = el("button", null, r.label);
    b.type = "button";
    b.setAttribute("data-usage-ctrl", `range:${r.id}`);
    b.setAttribute("aria-pressed", String(state.usageRange === r.id));
    b.addEventListener("click", () => actions.onSelectRange(r.id));
    rangeSeg.append(b);
  }

  const unitSeg = el("div", "pill-seg");
  unitSeg.setAttribute("role", "group");
  unitSeg.setAttribute("aria-label", "Display unit");
  const units: ReadonlyArray<{ id: UsageUnit; label: string }> = [
    { id: "usd", label: "$" },
    { id: "tok", label: "Tokens" },
  ];
  for (const u of units) {
    const b = el("button", null, u.label);
    b.type = "button";
    b.setAttribute("data-usage-ctrl", `unit:${u.id}`);
    b.setAttribute("aria-pressed", String(state.usageUnit === u.id));
    b.addEventListener("click", () => actions.onSelectUnit(u.id));
    unitSeg.append(b);
  }

  filters.append(rangeSeg, unitSeg);
  frag.append(filters);

  const summary = state.usageSummary;

  if (!summary && state.usageLoading) {
    const loadingCard = el("section", "card empty-card");
    loadingCard.append(
      el("h2", "empty-title", "Loading usage history\u2026"),
      el("div", "empty-sub", "Reading local usage metrics from SQLite."),
    );
    frag.append(loadingCard);
    return frag;
  }

  if (!summary && state.usageError) {
    const errCard = el("section", "card empty-card");
    errCard.append(
      el("h2", "empty-title", "Unable to load usage history"),
      el("div", "empty-sub", state.usageError),
    );
    frag.append(errCard);
    return frag;
  }

  if (!summary || summary.totals.requests <= 0) {
    const emptyCard = el("section", "card empty-card");
    const displayRange = summary?.range ?? state.usageRange;
    const rangeDesc =
      displayRange === "1d"
        ? "today"
        : displayRange === "7d"
          ? "in the last 7 days"
          : "in the last 30 days";
    emptyCard.append(
      el("h2", "empty-title", "No usage recorded yet"),
      el(
        "div",
        "empty-sub",
        `No requests logged ${rangeDesc}. Requests routed through the local proxy \u2014 both built-in Antigravity models and your own API keys \u2014 appear here automatically.`,
      ),
    );
    frag.append(emptyCard);
    return frag;
  }

  const presets = [
    ...(state.snapshot && state.snapshot.supported_models.length > 0
      ? state.snapshot.supported_models
      : DEFAULT_MODEL_PRESETS),
    ...(state.snapshot && state.snapshot.supported_codex_models.length > 0
      ? state.snapshot.supported_codex_models
      : DEFAULT_CODEX_MODEL_PRESETS),
    ...(state.snapshot && state.snapshot.supported_ollama_models.length > 0
      ? state.snapshot.supported_ollama_models
      : DEFAULT_OLLAMA_MODEL_PRESETS),
  ];
  const costs = estimateUsageSummaryCosts(summary);
  const totals = summary.totals;
  const totalInput = Math.max(0, totals.input_tokens);
  const totalCached = Math.min(totalInput, Math.max(0, totals.cached_tokens));
  const totalNewIn = Math.max(0, totalInput - totalCached);
  const totalOutput = Math.max(0, totals.output_tokens);
  const totalTokens = totalInput + totalOutput;
  const cachePct = totalInput > 0 ? Math.min(100, Math.round((totalCached / totalInput) * 100)) : 0;

  // 1. Summary + Stacked Bar Chart Card
  const sumCard = el("section", "card");
  sumCard.append(el("h2", "visually-hidden", "Usage summary"));

  const heroRow = el("div", "hero-row");
  const heroLeft = el("div");
  const heroValText =
    state.usageUnit === "usd"
      ? costs.hasPricedModels
        ? formatUsd(costs.totalUsd)
        : "\u2014"
      : formatCompactTokens(totalTokens);
  const heroSubText =
    state.usageUnit === "usd" ? "est. list price" : "total tokens";
  heroLeft.append(
    el("span", "hero-val num", heroValText),
    el("span", "hero-sub", heroSubText),
  );

  const sinceText =
    summary.range === "1d"
      ? "today"
      : `since ${formatShortDate(summary.buckets.length > 0 ? summary.buckets[0].label : summary.since_utc)}`;
  heroRow.append(heroLeft, el("span", "opt-sub", sinceText));
  sumCard.append(heroRow);

  const callsTxt = totals.requests === 1 ? "1 call" : `${totals.requests.toLocaleString("en-US")} calls`;
  const savingsSuffix =
    costs.hasPricedModels && costs.cacheSavingsUsd >= 0.01
      ? ` (${formatUsdCompact(costs.cacheSavingsUsd)} saved)`
      : "";
  const subLine = `${formatCompactTokens(totalInput)} tokens in \u00b7 ${formatCompactTokens(totalOutput)} out \u00b7 ${callsTxt} \u00b7 ${cachePct}% cached${savingsSuffix}`;
  sumCard.append(el("div", "bk-meta num", subLine));

  // Proportional bar
  const pBar = el("div", "prop-bar");
  const psCache = el("div", "prop-seg seg-cache");
  const psNew = el("div", "prop-seg seg-new");
  const psOut = el("div", "prop-seg seg-out");
  if (state.usageUnit === "usd" && costs.hasPricedModels && costs.totalUsd > 0) {
    setSegmentWidth(psCache, costs.cachedReadUsd, costs.totalUsd);
    setSegmentWidth(psNew, costs.newInputUsd + costs.cacheWriteUsd, costs.totalUsd);
    setSegmentWidth(psOut, costs.outputUsd, costs.totalUsd);
  } else {
    const segTotal = totalCached + totalNewIn + totalOutput;
    setSegmentWidth(psCache, totalCached, segTotal);
    setSegmentWidth(psNew, totalNewIn, segTotal);
    setSegmentWidth(psOut, totalOutput, segTotal);
  }
  pBar.append(psCache, psNew, psOut);
  sumCard.append(pBar);

  const leg = el("div", "legend-row");
  for (const [cls, label] of [
    ["seg-cache", "read from cache"],
    ["seg-new", "new input"],
    ["seg-out", "output"],
  ] as const) {
    const item = el("span", "legend-item");
    item.append(el("span", `ldot ${cls}`), el("span", null, label));
    leg.append(item);
  }
  sumCard.append(leg);

  // Stacked Daily / Hourly Bar Chart
  if (summary.buckets.length > 0) {
    const useCostScale = state.usageUnit === "usd" && costs.hasPricedModels;
    const bucketMetrics: BucketMetric[] = summary.buckets.map((b, idx) => {
      const label = formatBucketLabel(b.label, summary.range);
      const requests = safeNonNeg(b.requests);
      const bIn = safeNonNeg(b.input_tokens);
      const bCached = Math.min(bIn, safeNonNeg(b.cached_tokens));
      const bNew = Math.max(0, bIn - bCached);
      const bOut = safeNonNeg(b.output_tokens);
      const bTok = bIn + bOut;
      const bCost = costs.bucketCosts[idx] ?? null;
      if (useCostScale && bCost) {
        return {
          bucket: b,
          label,
          requests,
          bIn,
          bCached,
          bNew,
          bOut,
          bTok,
          bCost,
          total: bCost.totalUsd,
          segCache: bCost.cachedReadUsd,
          segNew: bCost.newInputUsd + bCost.cacheWriteUsd,
          segOut: bCost.outputUsd,
          displayVal: formatUsd(bCost.totalUsd),
          barVal: formatBarUsd(bCost.totalUsd),
        };
      }
      return {
        bucket: b,
        label,
        requests,
        bIn,
        bCached,
        bNew,
        bOut,
        bTok,
        bCost,
        total: bTok,
        segCache: bCached,
        segNew: bNew,
        segOut: bOut,
        displayVal: formatCompactTokens(bTok),
        barVal: formatCompactTokens(bTok),
      };
    });

    let maxVal = 0;
    let peakIdx = -1;
    for (let i = 0; i < bucketMetrics.length; i += 1) {
      if (bucketMetrics[i].total > maxVal) {
        maxVal = bucketMetrics[i].total;
        peakIdx = i;
      }
    }

    const chHdr = el("div", "daily-chart-hdr");
    const chartLabel =
      summary.range === "1d"
        ? "Today"
        : summary.range === "7d"
          ? "Last 7 days"
          : "Last 30 days";
    const peakText =
      peakIdx >= 0 && maxVal > 0
        ? `Peak ${bucketMetrics[peakIdx].label} \u00b7 ${bucketMetrics[peakIdx].displayVal}`
        : "";
    chHdr.append(el("span", null, chartLabel), el("span", "num", peakText));
    sumCard.append(chHdr);

    const isDense = summary.buckets.length > 14;
    const labeledIndices = pickBarValueIndices(
      bucketMetrics.map((m) => m.total),
      maxVal,
    );
    const hasBarVals = labeledIndices.size > 0;
    const hasSparseVals = hasBarVals && summary.buckets.length > ALL_BAR_VALUES_MAX_BUCKETS;
    const barsClasses = ["daily-bars"];
    if (isDense) barsClasses.push("is-dense");
    if (hasBarVals) barsClasses.push("has-bar-vals");
    if (hasSparseVals) barsClasses.push("has-sparse-vals");
    const barsWrap = el("div", barsClasses.join(" "));
    barsWrap.setAttribute("role", "group");
    barsWrap.setAttribute("aria-label", `${chartLabel} usage bar chart`);

    const defaultTabIdx = peakIdx >= 0 ? peakIdx : bucketMetrics.length - 1;
    const barBtns: HTMLButtonElement[] = [];
    let activeBarIdx: number | null = null;

    const clearVisualActiveBar = (): void => {
      activeBarIdx = null;
      barsWrap.classList.remove("has-active");
      for (const btn of barBtns) {
        btn.classList.remove("is-active");
      }
    };

    const setVisualActiveBar = (idx: number): void => {
      activeBarIdx = idx;
      barsWrap.classList.add("has-active");
      for (let j = 0; j < barBtns.length; j += 1) {
        barBtns[j].classList.toggle("is-active", j === idx);
      }
    };

    const updateRovingTabindex = (targetIdx: number): void => {
      for (let j = 0; j < barBtns.length; j += 1) {
        barBtns[j].setAttribute("tabindex", j === targetIdx ? "0" : "-1");
      }
    };

    const openBarTooltip = (idx: number): void => {
      const metric = bucketMetrics[idx];
      const anchor = barBtns[idx];
      if (!metric || !anchor) return;
      const content = buildUsageBarTooltipContent(
        metric,
        idx === peakIdx && maxVal > 0,
        useCostScale,
      );
      tooltip?.showRich(anchor, content, {
        caret: true,
        pad: 8,
        gap: 9,
        extraClass: "bar-tooltip",
        onDismiss: () => {
          if (activeBarIdx === idx) {
            clearVisualActiveBar();
          }
        },
      });
      setVisualActiveBar(idx);
    };

    for (let idx = 0; idx < bucketMetrics.length; idx += 1) {
      const m = bucketMetrics[idx];
      const col = el("button", "dbar-col");
      col.type = "button";
      col.setAttribute("data-bar-idx", String(idx));
      col.setAttribute("data-bar-label", m.label);
      col.setAttribute("tabindex", idx === defaultTabIdx ? "0" : "-1");
      const callsLabel = formatBucketCalls(m.requests);
      col.setAttribute(
        "aria-label",
        m.requests > 0
          ? `${m.label}: ${m.displayVal}, ${callsLabel}`
          : `${m.label}: No activity, 0 calls`,
      );

      const stack = el("div", "dbar-stack");
      const heightPct = maxVal > 0 && m.total > 0 ? Math.max(3, (m.total / maxVal) * 100) : 0;
      stack.style.height = `${Math.min(100, heightPct).toFixed(1)}%`;
      if (m.total <= 0) {
        stack.classList.add("is-empty");
      }

      const bCache = el("div", "seg-cache");
      const bNew = el("div", "seg-new");
      const bOut = el("div", "seg-out");
      const segTotal = m.segCache + m.segNew + m.segOut;
      setSegmentHeight(bCache, m.segCache, segTotal);
      setSegmentHeight(bNew, m.segNew, segTotal);
      setSegmentHeight(bOut, m.segOut, segTotal);
      stack.append(bCache, bNew, bOut);
      if (labeledIndices.has(idx)) {
        const valClasses = ["dbar-val", "num"];
        if (hasSparseVals && idx === 0) {
          valClasses.push("is-edge-start");
        } else if (hasSparseVals && idx === bucketMetrics.length - 1) {
          valClasses.push("is-edge-end");
        }
        const valEl = el("span", valClasses.join(" "), m.barVal);
        valEl.setAttribute("aria-hidden", "true");
        col.append(valEl);
      }
      col.append(stack);

      col.addEventListener("mouseenter", () => {
        openBarTooltip(idx);
      });
      col.addEventListener("mouseleave", () => {
        if (tooltip) {
          tooltip.scheduleHide();
        } else {
          clearVisualActiveBar();
        }
      });
      col.addEventListener("focus", () => {
        updateRovingTabindex(idx);
        openBarTooltip(idx);
      });
      col.addEventListener("blur", (event: FocusEvent) => {
        if (barBtns.includes(event.relatedTarget as HTMLButtonElement)) {
          return;
        }
        if (tooltip) {
          tooltip.hideNow();
        }
        clearVisualActiveBar();
      });
      col.addEventListener("click", () => {
        openBarTooltip(idx);
      });

      barBtns.push(col);
      barsWrap.append(col);
    }

    barsWrap.addEventListener("keydown", (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.key === "Escape") {
        tooltip?.hideNow();
        clearVisualActiveBar();
        return;
      }
      if (
        event.key !== "ArrowLeft" &&
        event.key !== "ArrowRight" &&
        event.key !== "Home" &&
        event.key !== "End"
      ) {
        return;
      }
      event.preventDefault();
      if (barBtns.length === 0) return;
      const activeIdx = barBtns.indexOf(document.activeElement as HTMLButtonElement);
      const curIdx = activeIdx === -1 ? defaultTabIdx : activeIdx;
      let nextIdx = curIdx;
      if (event.key === "ArrowLeft") {
        nextIdx = Math.max(0, curIdx - 1);
      } else if (event.key === "ArrowRight") {
        nextIdx = Math.min(barBtns.length - 1, curIdx + 1);
      } else if (event.key === "Home") {
        nextIdx = 0;
      } else if (event.key === "End") {
        nextIdx = barBtns.length - 1;
      }
      updateRovingTabindex(nextIdx);
      barBtns[nextIdx]?.focus();
    });

    sumCard.append(barsWrap);

    const axisLabels = pickAxisLabels(
      summary.buckets.map((b) => b.label),
      summary.range,
    );
    if (axisLabels.length > 0) {
      const axis = el("div", "daily-axis num");
      for (const lbl of axisLabels) {
        axis.append(el("span", null, lbl));
      }
      sumCard.append(axis);
    }

    const dataTable = el("table", "visually-hidden");
    dataTable.append(el("caption", null, `${chartLabel} usage`));
    const thead = el("thead");
    const headRow = el("tr");
    for (const colTitle of ["Period", useCostScale ? "Estimated cost" : "Tokens", "Calls"]) {
      const th = el("th", null, colTitle);
      th.setAttribute("scope", "col");
      headRow.append(th);
    }
    thead.append(headRow);
    const tbody = el("tbody");
    for (const m of bucketMetrics) {
      const tr = el("tr");
      const labelCell = el("th", null, formatBucketLabel(m.bucket.label, summary.range));
      labelCell.setAttribute("scope", "row");
      const callLabel = m.requests === 1 ? "1 call" : `${m.requests} calls`;
      tr.append(labelCell, el("td", null, m.displayVal), el("td", null, callLabel));
      tbody.append(tr);
    }
    dataTable.append(thead, tbody);
    sumCard.append(dataTable);
  }

  frag.append(sumCard);

  // 2. Breakdown Card: Provider | Project | Model
  const bkCard = el("section", "card");
  bkCard.append(el("h2", "visually-hidden", "Usage breakdown"));

  const bkSeg = el("div", "pill-seg");
  bkSeg.setAttribute("role", "group");
  bkSeg.setAttribute("aria-label", "Breakdown grouping");
  for (const g of [
    { id: "provider" as const, label: "Provider" },
    { id: "project" as const, label: "Project" },
    { id: "model" as const, label: "Model" },
  ]) {
    const b = el("button", null, g.label);
    b.type = "button";
    b.setAttribute("data-usage-ctrl", `group:${g.id}`);
    b.setAttribute("aria-pressed", String(state.usageGroup === g.id));
    b.addEventListener("click", () => actions.onSelectGroup(g.id));
    bkSeg.append(b);
  }
  bkCard.append(bkSeg);

  const bkList = el("div", "breakdown-list");
  if (state.usageGroup === "model") {
    const rankedModels = rankBreakdownRows(
      mergeUsageModelRows(
        summary.by_model,
        (row) => costs.byModelKey.get(usageModelKey(row))?.totalUsd ?? null,
      ).map(({ row, costUsd }) => {
        const label = formatModelLabel(row.key, presets, row.model_display_name, row.provider);
        return {
          row: { row, label },
          costUsd,
          inputTokens: row.input_tokens,
          outputTokens: row.output_tokens,
          requests: row.requests,
          tieBreakKeys: [label.toLowerCase(), row.key, row.provider, row.source ?? ""],
        };
      }),
      { sortBy: state.usageUnit, scale: "max" },
    );

    for (const ranked of rankedModels) {
      const { row, label } = ranked.row;
      const rightVal =
        state.usageUnit === "usd"
          ? ranked.costUsd !== null
            ? formatUsd(ranked.costUsd)
            : "\u2014"
          : formatCompactTokens(ranked.totalTokens);

      const safeIn = safeNonNeg(row.input_tokens);
      const safeCached = Math.min(safeIn, safeNonNeg(row.cached_tokens));
      const rCachePct =
        safeIn > 0
          ? Math.min(100, Math.round((safeCached / safeIn) * 100))
          : 0;
      const rCalls = ranked.requests === 1 ? "1 call" : `${ranked.requests} calls`;
      const meta = `${rCalls} \u00b7 ${rCachePct}% cached \u00b7 avg ${formatLatencyMs(row.avg_latency_ms)}`;

      const item = el("div");
      const top = el("div", "bk-row-top");
      const nameWrap = el("span", "bk-name");
      const badgeCls = isBuiltinProvider(row.provider, row.source)
        ? "tag"
        : "tag tag-brand";
      nameWrap.append(
        el("span", badgeCls, formatProviderBadge(row.provider, row.source)),
        el("span", "bk-name-text", label),
      );
      top.append(nameWrap, el("span", "bk-val num", rightVal));

      const bbar = el("div", "bk-bar");
      const fill = el("div", "bk-bar-fill");
      fill.style.width = `${ranked.barPct}%`;
      bbar.append(fill);

      item.append(top, bbar, el("div", "bk-meta num", meta));
      bkList.append(item);
    }
  } else if (state.usageGroup === "provider") {
    const rankedProviders = rankBreakdownRows(
      summary.by_provider.map((row) => {
        const label = formatProviderFullName(row.key, row.source);
        const pc = costs.byProviderKey.get(row.provider) ?? null;
        return {
          row: { row, label },
          costUsd: pc,
          inputTokens: row.input_tokens,
          outputTokens: row.output_tokens,
          requests: row.requests,
          tieBreakKeys: [label.toLowerCase(), row.key, row.provider, row.source ?? ""],
        };
      }),
      { sortBy: state.usageUnit, scale: "max" },
    );

    for (const ranked of rankedProviders) {
      const { row, label } = ranked.row;
      const rightVal =
        state.usageUnit === "usd"
          ? ranked.costUsd !== null
            ? formatUsd(ranked.costUsd)
            : "\u2014"
          : formatCompactTokens(ranked.totalTokens);

      const safeIn = safeNonNeg(row.input_tokens);
      const safeCached = Math.min(safeIn, safeNonNeg(row.cached_tokens));
      const rCachePct =
        safeIn > 0
          ? Math.min(100, Math.round((safeCached / safeIn) * 100))
          : 0;
      const rCalls = ranked.requests === 1 ? "1 call" : `${ranked.requests} calls`;
      const modelCount = safeNonNeg(row.model_count ?? 0);
      const modelsTxt = modelCount === 1 ? "1 model" : `${modelCount} models`;
      const meta = `${rCalls} \u00b7 ${modelsTxt} \u00b7 ${rCachePct}% cached \u00b7 avg ${formatLatencyMs(row.avg_latency_ms)}`;

      const item = el("div");
      const top = el("div", "bk-row-top");
      top.append(
        el("span", "bk-name", label),
        el("span", "bk-val num", rightVal),
      );

      const bbar = el("div", "bk-bar");
      const fill = el("div", "bk-bar-fill");
      fill.style.width = `${ranked.barPct}%`;
      bbar.append(fill);

      item.append(top, bbar, el("div", "bk-meta num", meta));
      bkList.append(item);
    }
  } else if (summary.by_project.length === 0) {
    bkList.append(el("div", "bk-meta", "No project attribution recorded for this range."));
  } else {
    const labelMap = buildProjectLabelMap(summary.by_project);
    const rankedProjects = rankBreakdownRows(
      summary.by_project.map((row) => {
        const info = labelMap.get(row.key) ?? {
          label: row.key || "Unattributed",
          title: row.key || "Calls without workspace attribution",
          isUnattributed: row.key === "",
        };
        const pc = costs.byProjectKey.get(row.key) ?? null;
        return {
          row: { row, info },
          costUsd: pc,
          inputTokens: row.input_tokens,
          outputTokens: row.output_tokens,
          requests: row.requests,
          tieBreakKeys: [info.isUnattributed ? "\uffff" : info.label.toLowerCase(), row.key],
        };
      }),
      { sortBy: state.usageUnit, scale: "max" },
    );

    for (const ranked of rankedProjects) {
      const { row, info } = ranked.row;
      const rightVal =
        state.usageUnit === "usd"
          ? ranked.costUsd !== null
            ? formatUsd(ranked.costUsd)
            : "\u2014"
          : formatCompactTokens(ranked.totalTokens);

      const safeIn = safeNonNeg(row.input_tokens);
      const safeCached = Math.min(safeIn, safeNonNeg(row.cached_tokens));
      const rCachePct =
        safeIn > 0
          ? Math.min(100, Math.round((safeCached / safeIn) * 100))
          : 0;
      const rCalls = ranked.requests === 1 ? "1 call" : `${ranked.requests} calls`;
      const modelCount = safeNonNeg(row.model_count ?? 0);
      const metaParts = [rCalls];
      if (modelCount > 0) {
        metaParts.push(modelCount === 1 ? "1 model" : `${modelCount} models`);
      }
      metaParts.push(`${rCachePct}% cached`, `avg ${formatLatencyMs(row.avg_latency_ms)}`);
      const meta = metaParts.join(" \u00b7 ");

      const item = el("div");
      const top = el("div", "bk-row-top");
      const nameEl = el("span", info.isUnattributed ? "bk-name is-muted" : "bk-name");
      nameEl.title = info.title;
      nameEl.append(el("span", "bk-name-text", info.label));
      top.append(nameEl, el("span", "bk-val num", rightVal));

      const bbar = el("div", "bk-bar");
      const fill = el("div", "bk-bar-fill");
      fill.style.width = `${ranked.barPct}%`;
      bbar.append(fill);

      item.append(top, bbar, el("div", "bk-meta num", meta));
      bkList.append(item);
    }
  }

  bkCard.append(bkList);
  frag.append(bkCard);
  return frag;
}
