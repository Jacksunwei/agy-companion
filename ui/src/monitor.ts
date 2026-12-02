import { rankBreakdownRows, safeNonNeg, safeNonNegSum } from "./breakdown.ts";
import {
  createIcon,
  el,
  formatCompactTokens,
  formatLatencyMs,
  formatTimeHHMM,
  formatUsd,
  quitReopenCapitalized,
  type TooltipContent,
  type TooltipController,
  type TooltipTitleTone,
} from "./dom.ts";
import {
  estimateSessionSummary,
  estimateTokensCost,
  formatModelLabel,
  formatProviderBadge,
  getModelContextWindow,
  isBuiltinProvider,
  sessionModelKey,
} from "./pricing.ts";
import {
  DEFAULT_CODEX_MODEL_PRESETS,
  DEFAULT_MODEL_PRESETS,
  DEFAULT_OLLAMA_MODEL_PRESETS,
  type AppState,
  type ModelSessionStats,
} from "./types.ts";

export const CALL_PILL_PITCH_PX = 11;
export const CALL_ELLIPSIS_WIDTH_PX = 12;

export interface VisibleCallWindow {
  visibleCount: number;
  truncated: boolean;
}

export function computeVisibleCallWindow(total: number, availWidthPx: number): VisibleCallWindow {
  if (!Number.isFinite(total) || total <= 0) {
    return { visibleCount: 0, truncated: false };
  }
  const safeTotal = Math.floor(total);
  if (
    !Number.isFinite(availWidthPx) ||
    availWidthPx <= 0 ||
    safeTotal * CALL_PILL_PITCH_PX <= availWidthPx
  ) {
    return { visibleCount: safeTotal, truncated: false };
  }
  const visibleCount = Math.min(
    safeTotal,
    Math.max(1, Math.floor((availWidthPx - CALL_ELLIPSIS_WIDTH_PX) / CALL_PILL_PITCH_PX)),
  );
  return { visibleCount, truncated: visibleCount < safeTotal };
}

export function applyVisibleCallWindow(
  dotsEl: HTMLElement,
  tooltip?: TooltipController,
): VisibleCallWindow {
  const pills = Array.from(dotsEl.querySelectorAll("button.cdot")) as HTMLButtonElement[];
  const moreEl = dotsEl.querySelector(".call-dots-more") as HTMLElement | null;
  const win = computeVisibleCallWindow(pills.length, dotsEl.clientWidth);
  const firstVisibleIdx = pills.length - win.visibleCount;

  if (moreEl) {
    moreEl.hidden = !win.truncated;
  }

  let hiddenHadTabStop = false;
  let hiddenHadActiveTip = false;
  let hasVisibleTabStop = false;

  for (let i = 0; i < pills.length; i += 1) {
    const pill = pills[i];
    const shouldHide = i < firstVisibleIdx;
    pill.hidden = shouldHide;

    const isTabStop = pill.getAttribute("tabindex") === "0";
    if (shouldHide) {
      if (isTabStop) {
        hiddenHadTabStop = true;
        pill.setAttribute("tabindex", "-1");
      }
      if (document.activeElement === pill || tooltip?.isOpenInside(pill)) {
        hiddenHadActiveTip = true;
      }
    } else if (isTabStop) {
      hasVisibleTabStop = true;
    }
  }

  if (pills.length > 0 && (hiddenHadTabStop || !hasVisibleTabStop)) {
    pills[pills.length - 1].setAttribute("tabindex", "0");
  }
  if (hiddenHadActiveTip) {
    tooltip?.hideNow();
  }

  return win;
}

export interface MonitorController {
  update: (state: AppState) => void;
  clearPending: () => void;
  destroy: () => void;
}

export function createMonitorController(
  panel: HTMLElement,
  tooltip: TooltipController,
): MonitorController {
  let lastSig: string | null = null;
  let pendingState: AppState | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let destroyed = false;

  const disconnectObserver = (): void => {
    if (resizeObserver) {
      resizeObserver.disconnect();
      resizeObserver = null;
    }
  };

  const commit = (state: AppState): void => {
    disconnectObserver();
    tooltip.hideIfInside(panel);
    panel.replaceChildren(buildMonitorView(state, tooltip));
    lastSig = computeMonitorSignature(state);
    pendingState = null;

    const dotsEl = panel.querySelector(".call-dots") as HTMLElement | null;
    if (dotsEl) {
      applyVisibleCallWindow(dotsEl, tooltip);
      if (typeof ResizeObserver === "function") {
        resizeObserver = new ResizeObserver(() => {
          if (!destroyed) {
            applyVisibleCallWindow(dotsEl, tooltip);
          }
        });
        resizeObserver.observe(dotsEl);
      }
    }
  };

  const unsubscribeHide = tooltip.onHide(() => {
    if (destroyed || panel.hidden || pendingState === null) return;
    const next = pendingState;
    pendingState = null;
    if (computeMonitorSignature(next) !== lastSig) {
      commit(next);
    }
  });

  return {
    update: (state: AppState): void => {
      if (destroyed) return;
      const sig = computeMonitorSignature(state);
      if (sig === lastSig) {
        pendingState = null;
        return;
      }
      if (tooltip.isOpenInside(panel)) {
        pendingState = state;
        return;
      }
      commit(state);
    },
    clearPending: (): void => {
      pendingState = null;
    },
    destroy: (): void => {
      destroyed = true;
      pendingState = null;
      disconnectObserver();
      unsubscribeHide();
    },
  };
}

function setSegmentWidth(node: HTMLElement, value: number, total: number): void {
  const pct = total > 0 && Number.isFinite(value) && value > 0
    ? Math.max(0, Math.min(100, (value / total) * 100))
    : 0;
  node.style.width = `${pct.toFixed(1)}%`;
}

export function computeMonitorSignature(state: AppState): string {
  const snap = state.snapshot;
  const stats = snap?.stats ?? null;
  return JSON.stringify([
    snap?.platform ?? "macos",
    snap?.ls_telemetry_active === true,
    snap?.launcher_integration?.hybrid_active === true,
    snap?.supported_models ?? null,
    snap?.supported_codex_models ?? null,
    snap?.supported_ollama_models ?? null,
    stats
      ? {
          usage: stats.usage,
          max_context_tokens: stats.max_context_tokens,
          recent_calls: stats.recent_calls,
          by_model: stats.by_model,
        }
      : null,
  ]);
}

function formatFullWindow(raw: number): string {
  const n = Number.isFinite(raw) && raw > 0 ? Math.round(raw) : 0;
  if (n >= 1_000_000) {
    return `${(n / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  return formatCompactTokens(n);
}

export function buildMonitorView(
  state: AppState,
  tooltip?: TooltipController,
): DocumentFragment {
  const frag = document.createDocumentFragment();
  const snap = state.snapshot;
  const platform = snap?.platform ?? "macos";
  const lsTelemetryActive = snap?.ls_telemetry_active === true;
  const hybridActive = snap?.launcher_integration?.hybrid_active === true;
  const telemetryConnected = lsTelemetryActive || hybridActive;
  const stats = snap?.stats ?? null;
  const usage = stats?.usage ?? null;
  const requests = usage?.requests ?? 0;

  if (!usage || requests <= 0) {
    const empty = el("section", "card empty-card");
    const title = telemetryConnected
      ? "Waiting for requests"
      : "Waiting for Antigravity to connect";
    const body = telemetryConnected
      ? "Send a message in Antigravity to see live context usage, cache hit health, and cost estimates \u2014 works for built-in models as well as your own API keys."
      : `${quitReopenCapitalized(platform)} so requests route through the local proxy. Live monitoring works for built-in Antigravity models even without an API key.`;

    empty.append(el("h2", "empty-title", title), el("div", "empty-sub", body));
    frag.append(empty);
    return frag;
  }

  const presets = [
    ...(snap && snap.supported_models.length > 0 ? snap.supported_models : DEFAULT_MODEL_PRESETS),
    ...(snap && snap.supported_codex_models.length > 0
      ? snap.supported_codex_models
      : DEFAULT_CODEX_MODEL_PRESETS),
    ...(snap && snap.supported_ollama_models.length > 0
      ? snap.supported_ollama_models
      : DEFAULT_OLLAMA_MODEL_PRESETS),
  ];
  const recentCalls = stats?.recent_calls ?? [];
  const byModel = stats?.by_model ?? [];
  const isSubagentFocused =
    byModel.length > 0 &&
    byModel.every(
      (r) => r.subagent != null && safeNonNeg(r.subagent.requests) >= safeNonNeg(r.requests),
    );
  const card1Models: ModelSessionStats[] = isSubagentFocused
    ? byModel
    : byModel.flatMap((row) => {
        const sub = row.subagent;
        if (!sub) return [row];
        const mainRequests = Math.max(0, safeNonNeg(row.requests) - safeNonNeg(sub.requests));
        if (mainRequests === 0) return [];
        const mainInput = Math.max(0, safeNonNeg(row.input_tokens) - safeNonNeg(sub.input_tokens));
        const mainCached = Math.min(
          mainInput,
          Math.max(0, safeNonNeg(row.cached_tokens) - safeNonNeg(sub.cached_tokens)),
        );
        const mainOutput = Math.max(
          0,
          safeNonNeg(row.output_tokens) - safeNonNeg(sub.output_tokens),
        );
        const mainReasoning = Math.max(
          0,
          safeNonNeg(row.reasoning_tokens) - safeNonNeg(sub.reasoning_tokens),
        );
        return [
          {
            ...row,
            requests: mainRequests,
            input_tokens: mainInput,
            cached_tokens: mainCached,
            output_tokens: mainOutput,
            reasoning_tokens: mainReasoning,
            subagent: null,
          },
        ];
      });
  const latest = recentCalls.length > 0 ? recentCalls[recentCalls.length - 1] : null;
  const topModel = card1Models[0] ?? byModel[0] ?? null;

  // 1. Live Session Card
  const card = el("section", "card");

  const activeProvider = latest?.provider ?? topModel?.provider ?? "antigravity";
  const activeSource = latest?.source ?? topModel?.source ?? "builtin";
  const activeModelId = latest?.model ?? topModel?.model ?? "antigravity-builtin";
  const activeModelDisplayName =
    byModel.find(
      (m) =>
        m.provider === activeProvider &&
        m.source === activeSource &&
        m.model === activeModelId,
    )?.model_display_name ?? null;
  const activeModelLabel = formatModelLabel(activeModelId, presets, activeModelDisplayName);
  const providerBadgeText = formatProviderBadge(activeProvider, activeSource);
  const badgeClass = isBuiltinProvider(activeProvider, activeSource)
    ? "tag"
    : "tag tag-brand";

  const mHdr = el("div", "mon-model-hdr");
  mHdr.append(
    el("span", badgeClass, providerBadgeText),
    el("h2", "mon-model-name", activeModelLabel),
  );
  const hdrMeta = el("span", "mon-hdr-meta");
  hdrMeta.append(el("span", "mon-scope-pill", isSubagentFocused ? "Sub-agent" : "Main"));
  const latestTime = latest ? formatTimeHHMM(latest.timestamp_ms) : "";
  if (latestTime) {
    const sep = el("span", "mon-meta-sep", "\u00b7");
    sep.setAttribute("aria-hidden", "true");
    hdrMeta.append(sep, el("span", "mon-time mono num", latestTime));
  }
  mHdr.append(hdrMeta);
  card.append(mHdr);

  // Latest prompt context & cache breakdown bar
  const latestInput = latest ? Math.max(0, latest.input_tokens) : Math.max(0, usage.prompt_tokens);
  const latestCached = latest
    ? Math.min(latestInput, Math.max(0, latest.cached_tokens))
    : Math.min(latestInput, Math.max(0, usage.cached_tokens));
  const latestNew = Math.max(0, latestInput - latestCached);
  const latestOutput = latest
    ? Math.max(0, latest.output_tokens)
    : Math.max(0, usage.output_tokens);
  const liveMaxCtx =
    stats?.max_context_tokens != null &&
    Number.isFinite(stats.max_context_tokens) &&
    stats.max_context_tokens > 0
      ? stats.max_context_tokens
      : null;
  const modelMaxCtx = getModelContextWindow(activeModelId);
  const maxCtx = liveMaxCtx ?? modelMaxCtx;
  const ctxPct = maxCtx > 0 ? Math.min(100, Math.round((latestInput / maxCtx) * 100)) : 0;

  const ctxLbl = el("div", "tile-k", latest ? "Latest prompt" : "Session prompt");
  const heroRow = el("div", "hero-row");
  const heroLeft = el("div", "hero-left");
  const windowLimit = el("span", "hero-sub num", `of ${formatCompactTokens(maxCtx)}`);
  heroLeft.append(el("span", "hero-val num", formatCompactTokens(latestInput)), windowLimit);
  if (liveMaxCtx !== null && liveMaxCtx < modelMaxCtx) {
    const infoBtn = el("button", "ctx-info-btn");
    infoBtn.type = "button";
    infoBtn.setAttribute(
      "aria-label",
      "Why the compaction window is smaller than the full context window",
    );
    infoBtn.append(createIcon("info"));
    if (tooltip) {
      const tipContent = {
        title: "Compaction window",
        badge: `${formatCompactTokens(liveMaxCtx)} / ${formatFullWindow(modelMaxCtx)}`,
        desc: "Compacts early to reserve room for max output, turn overflow, and the summary prompt.",
      };
      infoBtn.addEventListener("mouseenter", () => tooltip.showInfo(infoBtn, tipContent));
      infoBtn.addEventListener("mouseleave", () => tooltip.scheduleHide());
      infoBtn.addEventListener("focus", () => tooltip.showInfo(infoBtn, tipContent));
      infoBtn.addEventListener("blur", () => tooltip.hideNow());
    }
    windowLimit.append(infoBtn);
  }
  heroRow.append(heroLeft, el("span", "hero-pct num", `${ctxPct}%`));
  card.append(ctxLbl, heroRow);

  const latestBarTotal = latestCached + latestNew + latestOutput;
  const barDenom = maxCtx > 0 ? Math.max(maxCtx, latestBarTotal) : latestBarTotal;
  const bar = el("div", "prop-bar");
  const sCache = el("div", "prop-seg seg-cache");
  const sNew = el("div", "prop-seg seg-new");
  const sOut = el("div", "prop-seg seg-out");
  setSegmentWidth(sCache, latestCached, barDenom);
  setSegmentWidth(sNew, latestNew, barDenom);
  setSegmentWidth(sOut, latestOutput, barDenom);
  bar.append(sCache, sNew, sOut);
  card.append(bar);

  const legend = el("div", "legend-row num");
  const addLeg = (cls: string, text: string) => {
    const item = el("span", "legend-item");
    item.append(el("span", `ldot ${cls}`), el("span", null, text));
    legend.append(item);
  };
  addLeg("seg-cache", `${formatCompactTokens(latestCached)} from cache`);
  addLeg("seg-new", `${formatCompactTokens(latestNew)} new`);
  addLeg("seg-out", `${formatCompactTokens(latestOutput)} output`);
  card.append(legend);

  // Call health dot strip (chronological oldest -> newest; cold_start vs cache_break)
  if (recentCalls.length > 0) {
    const stripRow = el("div", "call-strip-row");
    const callCountLabel =
      recentCalls.length === 1 ? "Last 1 call" : `Last ${recentCalls.length} calls`;
    stripRow.append(el("span", "call-strip-label num", callCountLabel));

    const dots = el("div", "call-dots");
    dots.setAttribute("role", "group");
    dots.setAttribute("aria-label", "Recent calls, oldest to newest");

    const moreEl = el("span", "call-dots-more", "\u2026");
    moreEl.setAttribute("aria-hidden", "true");
    moreEl.hidden = true;
    dots.append(moreEl);

    const pillBtns: HTMLButtonElement[] = [];
    const setActivePill = (activeBtn: HTMLButtonElement): void => {
      for (const btn of pillBtns) {
        btn.setAttribute("tabindex", btn === activeBtn ? "0" : "-1");
      }
    };

    let hitCount = 0;
    let breakCount = 0;
    let coldCount = 0;
    const lastIdx = recentCalls.length - 1;
    for (let i = 0; i < recentCalls.length; i += 1) {
      const call = recentCalls[i];
      let cls = "cdot";
      let statusLabel = "Cache hit";
      let titleTone: TooltipTitleTone = "ok";
      if (call.cache_break) {
        breakCount += 1;
        cls = "cdot break";
        statusLabel = "Cache break";
        titleTone = "warn";
      } else if (call.cold_start) {
        coldCount += 1;
        cls = "cdot cold";
        statusLabel = "Cold prompt";
        titleTone = "muted";
      } else {
        hitCount += 1;
      }

      const callModelDisplayName =
        byModel.find(
          (m) =>
            m.provider === call.provider &&
            m.source === call.source &&
            m.model === call.model,
        )?.model_display_name ?? null;
      const baseModelLabel = formatModelLabel(call.model, presets, callModelDisplayName);
      const modelDesc = isBuiltinProvider(call.provider, call.source)
        ? baseModelLabel
        : `${baseModelLabel} (${formatProviderBadge(call.provider, call.source)})`;
      const latencyText =
        Number.isFinite(call.latency_ms) && call.latency_ms > 0
          ? formatLatencyMs(call.latency_ms)
          : "";
      const descLine = latencyText ? `${modelDesc} \u00b7 ${latencyText}` : modelDesc;

      const callInput = Number.isFinite(call.input_tokens) ? Math.max(0, call.input_tokens) : 0;
      const callCached = Number.isFinite(call.cached_tokens)
        ? Math.min(callInput, Math.max(0, call.cached_tokens))
        : 0;
      const callOutput = Number.isFinite(call.output_tokens) ? Math.max(0, call.output_tokens) : 0;
      const callReasoning = Number.isFinite(call.reasoning_tokens)
        ? Math.max(0, call.reasoning_tokens)
        : 0;
      const inputPart =
        callInput > 0
          ? `${formatCompactTokens(callInput)} in (${Math.round((callCached / callInput) * 100)}% cache)`
          : `${formatCompactTokens(callInput)} in`;
      const metaParts = [inputPart, `${formatCompactTokens(callOutput)} out`];
      if (callReasoning > 0) {
        metaParts.push(`${formatCompactTokens(callReasoning)} think`);
      }
      const metaLine = metaParts.join(" \u00b7 ");
      const callTime = formatTimeHHMM(call.timestamp_ms);

      const dot = el("button", cls);
      dot.type = "button";
      dot.setAttribute("tabindex", i === lastIdx ? "0" : "-1");
      const ariaParts = [statusLabel];
      if (callTime) ariaParts.push(callTime);
      ariaParts.push(descLine, metaLine);
      dot.setAttribute("aria-label", ariaParts.join(", "));

      if (tooltip) {
        const tipContent: TooltipContent = {
          title: statusLabel,
          titleTone,
          badge: callTime || null,
          desc: descLine,
          meta: metaLine,
        };
        dot.addEventListener("mouseenter", () => tooltip.showInfo(dot, tipContent));
        dot.addEventListener("mouseleave", () => tooltip.scheduleHide());
        dot.addEventListener("focus", () => {
          setActivePill(dot);
          tooltip.showInfo(dot, tipContent);
        });
        dot.addEventListener("blur", () => tooltip.hideNow());
      } else {
        dot.addEventListener("focus", () => setActivePill(dot));
      }

      pillBtns.push(dot);
      dots.append(dot);
    }

    dots.addEventListener("keydown", (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.key === "Escape") {
        tooltip?.hideNow();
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
      const visiblePills = pillBtns.filter((btn) => !btn.hidden);
      if (visiblePills.length === 0) return;

      const activeIdx = visiblePills.findIndex((btn) => btn === document.activeElement);
      const currentIdx =
        activeIdx !== -1
          ? activeIdx
          : Math.max(
              0,
              visiblePills.findIndex((btn) => btn.getAttribute("tabindex") === "0"),
            );
      let nextIdx = currentIdx;
      if (event.key === "ArrowLeft") {
        nextIdx = Math.max(0, currentIdx - 1);
      } else if (event.key === "ArrowRight") {
        nextIdx = Math.min(visiblePills.length - 1, currentIdx + 1);
      } else if (event.key === "Home") {
        nextIdx = 0;
      } else if (event.key === "End") {
        nextIdx = visiblePills.length - 1;
      }
      event.preventDefault();
      const targetBtn = visiblePills[nextIdx];
      if (targetBtn) {
        setActivePill(targetBtn);
        targetBtn.focus();
      }
    });

    const fmtCount = (n: number, singular: string, plural: string) =>
      `${n} ${n === 1 ? singular : plural}`;
    const dotSummary = el(
      "span",
      "visually-hidden",
      `${fmtCount(hitCount, "cache hit", "cache hits")}, ${fmtCount(breakCount, "cache break", "cache breaks")}, ${fmtCount(coldCount, "cold prompt", "cold prompts")}`,
    );

    const breakText =
      breakCount === 0
        ? "no breaks"
        : breakCount === 1
          ? "1 break"
          : `${breakCount} breaks`;
    stripRow.append(dots, dotSummary, el("span", "call-strip-label num", breakText));
    card.append(stripRow);
  }

  // 3 recessed borderless tiles (Session cache | Input | Output)
  const overallCachePct =
    usage.prompt_tokens > 0
      ? Math.min(100, Math.round((usage.cached_tokens / usage.prompt_tokens) * 100))
      : Math.min(100, Math.round(Math.max(0, usage.cache_hit_ratio) * 100));
  const latestCachePct =
    latestInput > 0 ? Math.min(100, Math.round((latestCached / latestInput) * 100)) : 0;

  const tiles = el("div", "tile-grid");
  const addTile = (k: string, v: string, s: string) => {
    const t = el("div", "tile");
    t.append(
      el("div", "tile-k", k),
      el("div", "tile-v num", v),
      el("div", "tile-s num", s),
    );
    tiles.append(t);
  };
  addTile("Session cache", `${overallCachePct}%`, `latest ${latestCachePct}%`);
  addTile(
    "Input",
    formatCompactTokens(usage.prompt_tokens),
    requests === 1 ? "1 call" : `${requests} calls`,
  );
  const thinkSub =
    usage.reasoning_tokens > 0
      ? `incl. ${formatCompactTokens(usage.reasoning_tokens)} think`
      : "0 think";
  addTile("Output", formatCompactTokens(usage.output_tokens), thinkSub);
  card.append(tiles);

  // Session list price summary bar (scoped to Card 1: Main session or focused Sub-agent)
  const card1Costs = estimateSessionSummary(card1Models);
  const sessionCosts = estimateSessionSummary(byModel);
  const costFoot = el("div", "cost-foot");
  const costHdr = el("div", "cost-foot-hdr");
  costHdr.append(
    el(
      "span",
      null,
      isSubagentFocused
        ? "Sub-agent \u00b7 est. list price"
        : "Main session \u00b7 est. list price",
    ),
    el(
      "span",
      "cost-foot-val num",
      card1Costs.hasPricedModels ? formatUsd(card1Costs.totalUsd) : "\u2014",
    ),
  );
  const costBar = el("div", "prop-bar");
  const cCache = el("div", "prop-seg seg-cache");
  const cNew = el("div", "prop-seg seg-new");
  const cOut = el("div", "prop-seg seg-out");
  if (card1Costs.hasPricedModels && card1Costs.totalUsd > 0) {
    setSegmentWidth(cCache, card1Costs.cachedReadUsd, card1Costs.totalUsd);
    setSegmentWidth(cNew, card1Costs.newInputUsd, card1Costs.totalUsd);
    setSegmentWidth(cOut, card1Costs.outputUsd, card1Costs.totalUsd);
  } else {
    const totalNewIn = Math.max(0, usage.prompt_tokens - usage.cached_tokens);
    const totalTok = usage.cached_tokens + totalNewIn + usage.output_tokens;
    setSegmentWidth(cCache, usage.cached_tokens, totalTok);
    setSegmentWidth(cNew, totalNewIn, totalTok);
    setSegmentWidth(cOut, usage.output_tokens, totalTok);
  }
  costBar.append(cCache, cNew, cOut);
  costFoot.append(costHdr, costBar);
  card.append(costFoot);
  frag.append(card);

  // 2. Overall usage by model card (Main + Sub-agents)
  if (byModel.length > 0) {
    const byModelCard = el("section", "card");
    const bmHdr = el("div", "sec-h");
    const hasAnySubagents = byModel.some((r) => safeNonNeg(r.subagent?.requests ?? 0) > 0);
    if (hasAnySubagents) {
      const bmLegend = el("span", "sec-right bk-legend");
      const mainLeg = el("span", "bk-legend-item");
      const mainDot = el("span", "bk-legend-dot is-main");
      mainDot.setAttribute("aria-hidden", "true");
      mainLeg.append(mainDot, el("span", null, "Main"));

      const subLeg = el("span", "bk-legend-item");
      const subDot = el("span", "bk-legend-dot is-sub");
      subDot.setAttribute("aria-hidden", "true");
      subLeg.append(subDot, el("span", null, "Sub-agents"));

      bmLegend.append(mainLeg, subLeg);
      bmHdr.append(el("h2", "sec-t", "Overall usage by model"), bmLegend);
    } else {
      bmHdr.append(
        el("h2", "sec-t", "Overall usage by model"),
        el("span", "sec-right sec-count", "overall session"),
      );
    }
    byModelCard.append(bmHdr);

    const fmtCalls = (n: number): string => (n === 1 ? "1 call" : `${n} calls`);

    const rankedModels = rankBreakdownRows(
      byModel.map((row) => {
        const label = formatModelLabel(row.model, presets, row.model_display_name);
        const c = sessionCosts.byModelKey.get(sessionModelKey(row)) ?? null;
        return {
          row: { row, label },
          costUsd: c ? c.totalUsd : null,
          inputTokens: row.input_tokens,
          outputTokens: row.output_tokens,
          requests: row.requests,
          tieBreakKeys: [label.toLowerCase(), row.model, row.provider, row.source],
        };
      }),
      { sortBy: "usd", scale: "share" },
    );

    const list = el("div", "breakdown-list");
    for (const ranked of rankedModels) {
      const { row, label } = ranked.row;
      const costUsd = ranked.costUsd;
      const rowTokens = ranked.totalTokens;
      const clampedPct = ranked.barPct;

      const rightVal =
        costUsd !== null
          ? `${formatUsd(costUsd)} \u00b7 ${clampedPct}%`
          : ranked.usesCostScale
            ? formatCompactTokens(rowTokens)
            : `${formatCompactTokens(rowTokens)} \u00b7 ${clampedPct}%`;

      const sub = row.subagent && safeNonNeg(row.subagent.requests) > 0 ? row.subagent : null;
      const subRequests = sub ? Math.min(ranked.requests, safeNonNeg(sub.requests)) : 0;
      const mainRequests = Math.max(0, ranked.requests - subRequests);

      const safeIn = safeNonNeg(row.input_tokens);
      const safeCached = Math.min(safeIn, safeNonNeg(row.cached_tokens));
      const rowCachePct =
        safeIn > 0
          ? Math.min(100, Math.round((safeCached / safeIn) * 100))
          : 0;
      let callsTxt: string;
      if (!sub) {
        callsTxt = fmtCalls(ranked.requests);
      } else if (mainRequests === 0) {
        callsTxt =
          subRequests === 1 ? "1 sub-agent call" : `${subRequests} sub-agent calls`;
      } else {
        const subPart =
          subRequests === 1 ? "1 sub-agent" : `${subRequests} sub-agents`;
        callsTxt = `${ranked.requests} calls (${mainRequests} main \u00b7 ${subPart})`;
      }
      const metaText = `${callsTxt} \u00b7 ${formatCompactTokens(row.input_tokens)} in (${rowCachePct}% cache) \u00b7 ${formatCompactTokens(row.output_tokens)} out`;

      const item = el("div");
      const top = el("div", "bk-row-top");
      const left = el("span", "bk-name");
      const rowBadgeCls = isBuiltinProvider(row.provider, row.source)
        ? "tag"
        : "tag tag-brand";
      left.append(
        el("span", rowBadgeCls, formatProviderBadge(row.provider, row.source)),
        el("span", "bk-name-text", label),
      );
      top.append(left, el("span", "bk-val num", rightVal));

      const bbar = el("div", "bk-bar");
      if (!sub) {
        const fill = el("div", "bk-bar-fill");
        fill.style.width = `${clampedPct}%`;
        fill.title =
          costUsd !== null
            ? `Main: ${formatUsd(costUsd)} (${fmtCalls(ranked.requests)})`
            : `Main: ${formatCompactTokens(rowTokens)} tokens (${fmtCalls(ranked.requests)})`;
        bbar.append(fill);
      } else {
        const subTokens = Math.min(
          rowTokens,
          safeNonNegSum(sub.input_tokens, sub.output_tokens),
        );
        const mainTokens = Math.max(0, rowTokens - subTokens);
        const subCost =
          costUsd !== null
            ? estimateTokensCost(row.model, {
                inputTokens: sub.input_tokens,
                cachedTokens: sub.cached_tokens,
                outputTokens: sub.output_tokens,
                reasoningTokens: sub.reasoning_tokens,
              })
            : null;
        const subUsd = costUsd !== null ? Math.min(costUsd, safeNonNeg(subCost?.totalUsd ?? 0)) : 0;
        const mainUsd = costUsd !== null ? Math.max(0, costUsd - subUsd) : 0;

        if (mainRequests === 0) {
          const subFill = el("div", "bk-bar-sub");
          subFill.style.width = `${clampedPct}%`;
          subFill.title =
            costUsd !== null
              ? `Sub-agents: ${formatUsd(costUsd)} (${fmtCalls(subRequests)})`
              : `Sub-agents: ${formatCompactTokens(rowTokens)} tokens (${fmtCalls(subRequests)})`;
          bbar.append(subFill);
        } else {
          let mainPct = 0;
          let subPct = 0;
          if (costUsd !== null && costUsd > 0) {
            mainPct = (mainUsd / costUsd) * clampedPct;
            subPct = (subUsd / costUsd) * clampedPct;
          } else if (rowTokens > 0) {
            mainPct = (mainTokens / rowTokens) * clampedPct;
            subPct = (subTokens / rowTokens) * clampedPct;
          } else if (ranked.requests > 0) {
            mainPct = (mainRequests / ranked.requests) * clampedPct;
            subPct = (subRequests / ranked.requests) * clampedPct;
          }

          if (mainPct > 0) {
            const mainFill = el("div", "bk-bar-fill");
            mainFill.style.width = `${mainPct.toFixed(1)}%`;
            mainFill.title =
              costUsd !== null
                ? `Main: ${formatUsd(mainUsd)} (${fmtCalls(mainRequests)})`
                : `Main: ${formatCompactTokens(mainTokens)} tokens (${fmtCalls(mainRequests)})`;
            bbar.append(mainFill);
          }
          if (mainPct > 0 && subPct > 0) {
            bbar.append(el("div", "bk-bar-gap"));
          }
          if (subPct > 0) {
            const subFill = el("div", "bk-bar-sub");
            subFill.style.width = `${subPct.toFixed(1)}%`;
            subFill.title =
              costUsd !== null
                ? `Sub-agents: ${formatUsd(subUsd)} (${fmtCalls(subRequests)})`
                : `Sub-agents: ${formatCompactTokens(subTokens)} tokens (${fmtCalls(subRequests)})`;
            bbar.append(subFill);
          }
        }
      }

      item.append(top, bbar, el("div", "bk-meta num", metaText));
      list.append(item);
    }

    byModelCard.append(list);
    if (hasAnySubagents && !isSubagentFocused) {
      const overallFoot = el("div", "bk-overall-foot");
      overallFoot.append(
        el("span", null, "Overall session \u00b7 est. list price"),
        el(
          "span",
          "cost-foot-val num",
          sessionCosts.hasPricedModels ? formatUsd(sessionCosts.totalUsd) : "\u2014",
        ),
      );
      byModelCard.append(overallFoot);
    }
    frag.append(byModelCard);
  }

  return frag;
}
