import { mergeSessionModelRows, rankBreakdownRows, safeNonNeg, safeNonNegSum } from "./breakdown.ts";
import { createIcon, el, formatCompactTokens, formatUsd, formatUsdTerm, type TooltipController } from "./dom.ts";
import {
  estimateSessionSummary,
  estimateTokensCost,
  formatModelLabel,
  formatProviderBadge,
  getModelListPrice,
  isBuiltinProvider,
  sessionModelKey,
} from "./pricing.ts";
import type { ModelPreset, ModelSessionStats, StatsSnapshot, SubagentModelStats } from "./types.ts";
export function setSegmentWidth(node: HTMLElement, value: number, total: number): void {
  const pct = total > 0 && Number.isFinite(value) && value > 0 ? Math.max(0, Math.min(100, (value / total) * 100)) : 0;
  node.style.width = `${pct.toFixed(1)}%`;
}

export function latestCallCachePct(stats: StatsSnapshot | null): number | null {
  const calls = stats?.recent_calls ?? [];
  const latest = calls.length > 0 ? calls[calls.length - 1] : null;
  const input = latest ? safeNonNeg(latest.input_tokens) : 0;
  if (!latest || input <= 0) return null;
  return Math.min(100, Math.round((Math.min(input, safeNonNeg(latest.cached_tokens)) / input) * 100));
}

export function scopedCostText(rows: ReadonlyArray<ModelSessionStats>): {
  text: string;
  unpriced: number;
  costs: ReturnType<typeof estimateSessionSummary>;
} {
  const costs = estimateSessionSummary(rows);
  const unpriced = rows.filter((row) => getModelListPrice(row.model, row.provider) === null).length;
  const usdText = formatUsd(costs.totalUsd);
  const text = !costs.hasPricedModels ? "\u2014" : unpriced > 0 ? `\u2265 ${usdText.replace(/^\u2248\s*/, "")}` : usdText;
  return { text, unpriced, costs };
}

export interface SessionMetricsRenderOptions {
  requests: number;
  input: number;
  cached: number;
  output: number;
  reasoning: number;
  latestCachePct: number | null;
  rows: ReadonlyArray<ModelSessionStats>;
  costLabel: string;
  title?: string;
  titleDivider?: boolean;
  decreasing?: boolean;
  tooltip?: TooltipController;
}

export function buildSessionTilesAndCost(opts: SessionMetricsRenderOptions): DocumentFragment {
  const frag = document.createDocumentFragment();
  if (opts.title) {
    const hdr = el("div", opts.titleDivider ? "sec-h divider" : "sec-h");
    hdr.append(el("h2", "sec-t", opts.title));
    frag.append(hdr);
  }
  const cachedPct = Math.min(100, Math.round((opts.cached / Math.max(1, opts.input)) * 100));
  const tiles = el("div", "tile-grid");
  const addTile = (k: string, v: string, s?: string) => {
    const t = el("div", "tile");
    t.append(el("div", "tile-k", k), el("div", "tile-v num", v));
    if (s) t.append(el("div", "tile-s num", s));
    tiles.append(t);
  };
  addTile("Session cache", opts.input > 0 ? `${cachedPct}%` : "\u2014", opts.latestCachePct === null ? undefined : `latest ${opts.latestCachePct}%`);
  addTile("Input", formatCompactTokens(opts.input), opts.requests === 1 ? "1 call" : `${opts.requests} calls`);
  addTile("Output", formatCompactTokens(opts.output), opts.reasoning > 0 ? `incl. ${formatCompactTokens(opts.reasoning)} think` : "0 think");
  frag.append(tiles);

  const { text: costText, unpriced, costs } = scopedCostText(opts.rows);
  const costFoot = el("div", opts.decreasing ? "cost-foot is-decreasing" : "cost-foot");
  if (opts.decreasing) costFoot.setAttribute("data-decreasing", "true");
  const costHdr = el("div", "cost-foot-hdr");
  const labelWrap = el("span", "cost-foot-label");
  labelWrap.append(el("span", null, opts.costLabel));
  const costInfoBtn = el("button", "cost-info-btn");
  costInfoBtn.type = "button";
  costInfoBtn.setAttribute("aria-label", "How estimated session cost is calculated");
  costInfoBtn.append(createIcon("info"));
  if (opts.tooltip) {
    const tip = opts.tooltip;
    const tipContent = { title: "Estimated cost", desc: "Priced at public API list rates. Actual plan or subscription billing may differ." };
    costInfoBtn.addEventListener("mouseenter", () => tip.showInfo(costInfoBtn, tipContent));
    costInfoBtn.addEventListener("mouseleave", () => tip.scheduleHide());
    costInfoBtn.addEventListener("focus", () => tip.showInfo(costInfoBtn, tipContent));
    costInfoBtn.addEventListener("blur", (e) => tip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null));
  }
  labelWrap.append(costInfoBtn);
  costHdr.append(labelWrap, el("span", "cost-foot-val num", costText));
  if (unpriced > 0) costHdr.append(el("span", "cost-foot-unpriced", `${unpriced} unpriced ${unpriced === 1 ? "model" : "models"}`));

  const newInput = Math.max(0, opts.input - opts.cached);
  const totalTok = opts.cached + newInput + opts.output;
  const costBar = el("div", "prop-bar");
  const [cCache, cNew, cOut] = [el("div", "prop-seg seg-cache"), el("div", "prop-seg seg-new"), el("div", "prop-seg seg-out")];
  const priced = costs.hasPricedModels && costs.totalUsd > 0;
  setSegmentWidth(cCache, priced ? costs.cachedReadUsd : opts.cached, priced ? costs.totalUsd : totalTok);
  setSegmentWidth(cNew, priced ? costs.newInputUsd + costs.cacheWriteUsd : newInput, priced ? costs.totalUsd : totalTok);
  setSegmentWidth(cOut, priced ? costs.outputUsd : opts.output, priced ? costs.totalUsd : totalTok);
  costBar.append(cCache, cNew, cOut);
  costFoot.append(costHdr, costBar);

  if (costs.hasPricedModels || totalTok > 0) {
    const costLegend = el("div", "legend-row cost-foot-legend num");
    const items: ReadonlyArray<readonly [string, string]> = costs.hasPricedModels
      ? [["seg-cache", `${formatUsdTerm(costs.cachedReadUsd)} cache`], ["seg-new", `${formatUsdTerm(costs.newInputUsd + costs.cacheWriteUsd)} new`], ["seg-out", `${formatUsdTerm(costs.outputUsd)} output`]]
      : [["seg-cache", `${formatCompactTokens(opts.cached)} cache`], ["seg-new", `${formatCompactTokens(newInput)} new`], ["seg-out", `${formatCompactTokens(opts.output)} output`]];
    for (const [cls, text] of items) {
      const item = el("span", "legend-item");
      const dot = el("span", `ldot ${cls}`);
      dot.setAttribute("aria-hidden", "true");
      item.append(dot, el("span", null, text));
      costLegend.append(item);
    }
    costFoot.append(costLegend);
  }
  frag.append(costFoot);
  return frag;
}

const fmtCalls = (n: number): string => (n === 1 ? "1 call" : `${n} calls`);

function appendSubagentSplitBar(
  bbar: HTMLElement, row: ModelSessionStats, sub: SubagentModelStats,
  requests: number, mainRequests: number, subRequests: number,
  rowTokens: number, costUsd: number | null, clampedPct: number,
): void {
  const subTokens = Math.min(rowTokens, safeNonNegSum(sub.input_tokens, sub.output_tokens));
  const mainTokens = Math.max(0, rowTokens - subTokens);
  const subCost = costUsd !== null ? estimateTokensCost(row.model, { inputTokens: sub.input_tokens, cachedTokens: sub.cached_tokens, cacheWriteTokens: sub.cache_write_tokens, outputTokens: sub.output_tokens, reasoningTokens: sub.reasoning_tokens }, row.provider) : null;
  const subUsd = costUsd !== null ? Math.min(costUsd, safeNonNeg(subCost?.totalUsd ?? 0)) : 0;
  const mainUsd = costUsd !== null ? Math.max(0, costUsd - subUsd) : 0;
  const fmtScope = (kind: string, usd: number, tok: number, reqs: number) => costUsd !== null ? `${kind}: ${formatUsd(usd)} (${fmtCalls(reqs)})` : `${kind}: ${formatCompactTokens(tok)} tokens (${fmtCalls(reqs)})`;

  if (mainRequests === 0) {
    const subFill = el("div", "bk-bar-sub");
    subFill.style.width = `${clampedPct}%`;
    subFill.title = fmtScope("Sub-agents", costUsd ?? 0, rowTokens, subRequests);
    bbar.append(subFill);
    return;
  }
  const [mainPct, subPct] =
    costUsd !== null && costUsd > 0 ? [(mainUsd / costUsd) * clampedPct, (subUsd / costUsd) * clampedPct]
    : rowTokens > 0 ? [(mainTokens / rowTokens) * clampedPct, (subTokens / rowTokens) * clampedPct]
    : requests > 0 ? [(mainRequests / requests) * clampedPct, (subRequests / requests) * clampedPct] : [0, 0];
  if (mainPct > 0) {
    const mainFill = el("div", "bk-bar-fill");
    mainFill.style.width = `${mainPct.toFixed(1)}%`;
    mainFill.title = fmtScope("Main", mainUsd, mainTokens, mainRequests);
    bbar.append(mainFill);
  }
  if (mainPct > 0 && subPct > 0) bbar.append(el("div", "bk-bar-gap"));
  if (subPct > 0) {
    const subFill = el("div", "bk-bar-sub");
    subFill.style.width = `${subPct.toFixed(1)}%`;
    subFill.title = fmtScope("Sub-agents", subUsd, subTokens, subRequests);
    bbar.append(subFill);
  }
}

export function buildOverallUsageCard(byModel: ReadonlyArray<ModelSessionStats>, presets: ReadonlyArray<ModelPreset>): HTMLElement | null {
  if (byModel.length === 0) return null;
  const card = el("section", "card");
  const hdr = el("div", "sec-h");
  const hasSubs = byModel.some((r) => safeNonNeg(r.subagent?.requests ?? 0) > 0);
  const { text: overallCostText, unpriced, costs } = scopedCostText(byModel);
  const totalEl = el("span", "sec-total num", overallCostText);
  if (unpriced > 0) {
    const lbl = `${unpriced} unpriced ${unpriced === 1 ? "model" : "models"}`;
    totalEl.setAttribute("title", lbl);
    totalEl.setAttribute("aria-label", `${lbl}; this total is a lower bound`);
  }
  hdr.append(el("h2", "sec-t", "Overall usage"));
  if (hasSubs) {
    const legend = el("span", "bk-legend");
    for (const [cls, label] of [["is-main", "Main"], ["is-sub", "Sub-agents"]] as const) {
      const leg = el("span", "bk-legend-item");
      const dot = el("span", `bk-legend-dot ${cls}`);
      dot.setAttribute("aria-hidden", "true");
      leg.append(dot, el("span", null, label));
      legend.append(leg);
    }
    hdr.append(legend);
  }
  hdr.append(totalEl);
  card.append(hdr);

  const rankedModels = rankBreakdownRows(
    mergeSessionModelRows(byModel, (row) => costs.byModelKey.get(sessionModelKey(row))?.totalUsd ?? null).map(({ row, costUsd }) => {
      const label = formatModelLabel(row.model, presets, row.model_display_name, row.provider);
      return { row: { row, label }, costUsd, inputTokens: row.input_tokens, outputTokens: row.output_tokens, requests: row.requests, tieBreakKeys: [label.toLowerCase(), row.model, row.provider, row.source] };
    }),
    { sortBy: "usd", scale: "share" },
  );

  const list = el("div", "breakdown-list");
  for (const ranked of rankedModels) {
    const { row, label } = ranked.row;
    const { costUsd, totalTokens: rowTokens, barPct: clampedPct } = ranked;
    const rightVal = costUsd !== null ? `${formatUsd(costUsd)} \u00b7 ${clampedPct}%` : ranked.usesCostScale ? formatCompactTokens(rowTokens) : `${formatCompactTokens(rowTokens)} \u00b7 ${clampedPct}%`;
    const sub = row.subagent && safeNonNeg(row.subagent.requests) > 0 ? row.subagent : null;
    const subRequests = sub ? Math.min(ranked.requests, safeNonNeg(sub.requests)) : 0;
    const mainRequests = Math.max(0, ranked.requests - subRequests);
    const safeIn = safeNonNeg(row.input_tokens);
    const rowCachePct = safeIn > 0 ? Math.min(100, Math.round((Math.min(safeIn, safeNonNeg(row.cached_tokens)) / safeIn) * 100)) : 0;
    const callsTxt = !sub ? fmtCalls(ranked.requests) : mainRequests === 0 ? (subRequests === 1 ? "1 sub-agent call" : `${subRequests} sub-agent calls`) : `${ranked.requests} calls (${mainRequests} main \u00b7 ${subRequests === 1 ? "1 sub-agent" : `${subRequests} sub-agents`})`;
    const item = el("div");
    const top = el("div", "bk-row-top");
    const left = el("span", "bk-name");
    left.append(el("span", isBuiltinProvider(row.provider, row.source) ? "tag" : "tag tag-brand", formatProviderBadge(row.provider, row.source)), el("span", "bk-name-text", label));
    top.append(left, el("span", "bk-val num", rightVal));

    const bbar = el("div", "bk-bar");
    if (sub) {
      appendSubagentSplitBar(bbar, row, sub, ranked.requests, mainRequests, subRequests, rowTokens, costUsd, clampedPct);
    } else {
      const fill = el("div", "bk-bar-fill");
      fill.style.width = `${clampedPct}%`;
      fill.title = costUsd !== null ? `Main: ${formatUsd(costUsd)} (${fmtCalls(ranked.requests)})` : `Main: ${formatCompactTokens(rowTokens)} tokens (${fmtCalls(ranked.requests)})`;
      bbar.append(fill);
    }
    item.append(top, bbar, el("div", "bk-meta num", `${callsTxt} \u00b7 ${formatCompactTokens(row.input_tokens)} in (${rowCachePct}% cache) \u00b7 ${formatCompactTokens(row.output_tokens)} out`));
    list.append(item);
  }
  card.append(list);
  return card;
}

export function buildProxySessionFallbackCard(stats: StatsSnapshot, presets: ReadonlyArray<ModelPreset>, tooltip?: TooltipController): DocumentFragment {
  const frag = document.createDocumentFragment();
  const input = safeNonNeg(stats.usage.prompt_tokens);
  const byModel = stats.by_model ?? [];
  const card = el("section", "card");
  card.append(buildSessionTilesAndCost({ requests: safeNonNeg(stats.usage.requests), input, cached: Math.min(input, safeNonNeg(stats.usage.cached_tokens)), output: safeNonNeg(stats.usage.output_tokens), reasoning: safeNonNeg(stats.usage.reasoning_tokens), latestCachePct: latestCallCachePct(stats), rows: byModel, costLabel: "Est. cost", title: "Live proxy session", tooltip }));
  frag.append(card);
  const byModelCard = buildOverallUsageCard(byModel, presets);
  if (byModelCard) frag.append(byModelCard);
  return frag;
}
