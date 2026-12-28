import { safeNonNeg } from "./breakdown.ts";
import {
  hideQuotaPopoverIfInside,
  isQuotaPopoverOpenInside,
  onQuotaPopoverHide,
} from "./codex_limits.ts";
import {
  buildOverallUsageCard,
  buildProxySessionFallbackCard,
  buildSessionTilesAndCost,
  latestCallCachePct,
  setSegmentWidth,
} from "./monitor_fallback.ts";
import { buildMonitorLimitsCard, monitorLimitsSignature } from "./monitor_limits.ts";
import {
  createIcon,
  el,
  formatCompactTokens,
  formatLatencyMs,
  formatTimeHHMM,
  quitReopenCapitalized,
  type TooltipContent,
  type TooltipController,
  type TooltipTitleTone,
} from "./dom.ts";
import {
  formatModelLabel,
  formatProviderBadge,
  getLiveOpenCodeGoPriceRevision,
  getLiveOpenRouterPriceRevision,
  getModelContextWindow,
  isBuiltinProvider,
} from "./pricing.ts";
import {
  DEFAULT_CODEX_MODEL_PRESETS,
  DEFAULT_MODEL_PRESETS,
  DEFAULT_OLLAMA_MODEL_PRESETS,
} from "./catalogs.ts";
import type {
  AppState,
  ModelPreset,
  ModelSessionStats,
  RecentCallSnapshot,
  SessionUsage,
  StatsSnapshot,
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
  update: (state: AppState, scoped?: boolean) => void;
  clearPending: () => void;
  destroy: () => void;
}

export function createMonitorController(
  panel: HTMLElement,
  tooltip: TooltipController,
): MonitorController {
  let lastSig: string | null = null;
  let pendingState: AppState | null = null;
  let pendingScoped = true;
  let resizeObserver: ResizeObserver | null = null;
  let destroyed = false;
  const doc = panel.ownerDocument ?? (typeof document !== "undefined" ? document : null);

  const isFocusInside = (excludedRelatedTarget?: EventTarget | null): boolean => {
    if (excludedRelatedTarget !== undefined) {
      return Boolean(excludedRelatedTarget && panel.contains(excludedRelatedTarget as Node));
    }
    const active = doc?.activeElement ?? null;
    return active !== null && panel.contains(active as Node);
  };

  const disconnectObserver = (): void => {
    if (resizeObserver) {
      resizeObserver.disconnect();
      resizeObserver = null;
    }
  };

  const commit = (state: AppState, scoped = true): void => {
    disconnectObserver();
    tooltip.hideIfInside(panel);
    hideQuotaPopoverIfInside(panel);
    panel.replaceChildren(buildMonitorView(state, tooltip, scoped));
    lastSig = computeMonitorSignature(state, scoped);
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

  const flushPending = (excludedRelatedTarget?: EventTarget | null): void => {
    if (destroyed || panel.hidden || pendingState === null) return;
    if (
      tooltip.isOpenInside(panel) ||
      isQuotaPopoverOpenInside(panel) ||
      isFocusInside(excludedRelatedTarget)
    ) {
      return;
    }
    const next = pendingState;
    const nextScoped = pendingScoped;
    pendingState = null;
    if (computeMonitorSignature(next, nextScoped) !== lastSig) {
      commit(next, nextScoped);
    }
  };
  const onFocusOut = (event: Event): void => {
    flushPending((event as { relatedTarget?: EventTarget | null }).relatedTarget ?? null);
  };
  panel.addEventListener("focusout", onFocusOut);
  const unsubscribeHide = tooltip.onHide((related) => flushPending(related));
  const unsubscribeQuotaHide = onQuotaPopoverHide(doc, (related) => flushPending(related));

  return {
    update: (state: AppState, scoped = true): void => {
      if (destroyed) return;
      const sig = computeMonitorSignature(state, scoped);
      if (sig === lastSig) {
        pendingState = null;
        return;
      }
      if (tooltip.isOpenInside(panel) || isQuotaPopoverOpenInside(panel) || isFocusInside()) {
        pendingState = state;
        pendingScoped = scoped;
        return;
      }
      commit(state, scoped);
    },
    clearPending: (): void => {
      pendingState = null;
    },
    destroy: (): void => {
      destroyed = true;
      pendingState = null;
      disconnectObserver();
      panel.removeEventListener("focusout", onFocusOut);
      hideQuotaPopoverIfInside(panel);
      unsubscribeHide();
      unsubscribeQuotaHide();
    },
  };
}

/** The pixel-affecting part of a session payload: everything except the timestamps. */
function sessionSignature(session: SessionUsage | null): unknown {
  if (!session) return null;
  return { scope: session.scope ?? null, totals: session.totals, by_model: session.by_model };
}

export function computeMonitorSignature(state: AppState, scoped = true): string {
  const snap = state.snapshot;
  const stats = snap?.stats ?? null;
  return JSON.stringify([
    snap?.platform ?? "macos",
    snap?.host_surface ?? "desktop_sidecar",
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
    // The conversation totals are what the panel now prints, so a change in them must
    // repaint even when the live fold is unchanged. Only the parts that affect pixels:
    // `generated_at_utc` changes on every read and would drop focus/observers every poll.
    sessionSignature(snap?.session_usage ?? null),
    monitorLimitsSignature(state),
    scoped,
    getLiveOpenRouterPriceRevision(),
    getLiveOpenCodeGoPriceRevision(),
  ]);
}

function formatFullWindow(raw: number): string {
  const n = Number.isFinite(raw) && raw > 0 ? Math.round(raw) : 0;
  if (n >= 1_000_000) {
    return `${(n / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  return formatCompactTokens(n);
}

const UNAVAILABLE_COPY = "Usage log unavailable \u00b7 partial";
const NO_CALLS_COPY = "No calls yet \u00b7 waiting for your first response";

const MAX_TRACKED_CONVERSATIONS = 64;

/** Requests rendered last time, per conversation. Used only to *flag* a decrease; the
 * number itself is never clamped — a total that falls is a scope bug and must be visible. */
const lastRenderedRequests = new Map<string, number>();
/** The tree total, tracked separately so a sub-agent drop is caught too. */
const lastRenderedTreeRequests = new Map<string, number>();

function setBoundedConversationRequests(
  map: Map<string, number>,
  conversationId: string,
  requests: number,
): void {
  if (!map.has(conversationId) && map.size >= MAX_TRACKED_CONVERSATIONS) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) {
      map.delete(oldest);
    }
  }
  map.set(conversationId, requests);
}

/** Test hook: forget the monotonicity observations of previous renders. */
export function resetMonitorTotalsGuard(): void {
  lastRenderedRequests.clear();
  lastRenderedTreeRequests.clear();
}

function modelPresets(snap: AppState["snapshot"]): ModelPreset[] {
  return [
    ...(snap && snap.supported_models.length > 0 ? snap.supported_models : DEFAULT_MODEL_PRESETS),
    ...(snap && snap.supported_codex_models.length > 0
      ? snap.supported_codex_models
      : DEFAULT_CODEX_MODEL_PRESETS),
    ...(snap && snap.supported_ollama_models.length > 0
      ? snap.supported_ollama_models
      : DEFAULT_OLLAMA_MODEL_PRESETS),
  ];
}

function statusCard(title: string, body: string, extraClass: string): HTMLElement {
  const card = el("section", `card empty-card${extraClass ? ` ${extraClass}` : ""}`);
  card.append(el("h2", "empty-title", title));
  if (body) card.append(el("div", "empty-sub", body));
  return card;
}

/** Live gauges only: what the current prompt looks like, cache/cold-start health, and the
 * compaction window. It may read `stats`; it must never produce a session total. */
export function buildLiveCard(
  stats: StatsSnapshot | null,
  presets: ReturnType<typeof modelPresets>,
  isSubagentFocus: boolean,
  tooltip?: TooltipController,
): DocumentFragment {
  const frag = document.createDocumentFragment();
  const usage = stats?.usage ?? null;
  if (!usage || safeNonNeg(usage.requests) <= 0) return frag;

  const recentCalls = stats?.recent_calls ?? [];
  const byModel = stats?.by_model ?? [];
  const latest = recentCalls.length > 0 ? recentCalls[recentCalls.length - 1] : null;
  const topModel = byModel[0] ?? null;

  const activeProvider = latest?.provider ?? topModel?.provider ?? "antigravity";
  const activeSource = latest?.source ?? topModel?.source ?? "builtin";
  const activeModelId = latest?.model ?? topModel?.model ?? "antigravity-builtin";
  const activeModelDisplayName =
    byModel.find(
      (m) =>
        m.provider === activeProvider && m.source === activeSource && m.model === activeModelId,
    )?.model_display_name ?? null;
  const activeModelLabel = formatModelLabel(
    activeModelId,
    presets,
    activeModelDisplayName,
    activeProvider,
  );
  const providerBadgeText = formatProviderBadge(activeProvider, activeSource);
  const badgeClass = isBuiltinProvider(activeProvider, activeSource) ? "tag" : "tag tag-brand";

  const mHdr = el("div", "mon-model-hdr");
  const hdrScope = el("div", "mon-hdr-scope");
  hdrScope.append(el("h2", "sec-t mon-scope-title", isSubagentFocus ? "Sub-agent" : "Main"));
  const latestTime = latest ? formatTimeHHMM(latest.timestamp_ms) : "";
  if (latestTime) {
    const sep = el("span", "mon-meta-sep", "\u00b7");
    sep.setAttribute("aria-hidden", "true");
    hdrScope.append(sep, el("span", "mon-time mono num", latestTime));
  }
  const hdrModel = el("div", "mon-hdr-model");
  hdrModel.append(
    el("span", badgeClass, providerBadgeText),
    el("span", "mon-model-name", activeModelLabel),
  );
  mHdr.append(hdrScope, hdrModel);
  frag.append(mHdr);

  // Latest prompt context & cache breakdown bar
  const latestInput = latest ? Math.max(0, latest.input_tokens) : Math.max(0, usage.prompt_tokens);
  const latestCached = latest
    ? Math.min(latestInput, Math.max(0, latest.cached_tokens))
    : Math.min(latestInput, Math.max(0, usage.cached_tokens));
  const latestNew = Math.max(0, latestInput - latestCached);
  const latestOutput = latest ? Math.max(0, latest.output_tokens) : Math.max(0, usage.output_tokens);
  const liveMaxCtx =
    stats?.max_context_tokens != null &&
    Number.isFinite(stats.max_context_tokens) &&
    stats.max_context_tokens > 0
      ? stats.max_context_tokens
      : null;
  const modelMaxCtx = getModelContextWindow(activeModelId, activeProvider);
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
      infoBtn.addEventListener("blur", (e) => tooltip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null));
    }
    windowLimit.append(infoBtn);
  }
  heroRow.append(heroLeft, el("span", "hero-pct num", `${ctxPct}%`));
  frag.append(ctxLbl, heroRow);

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
  frag.append(bar);

  const legend = el("div", "legend-row num");
  const addLeg = (cls: string, text: string) => {
    const item = el("span", "legend-item");
    item.append(el("span", `ldot ${cls}`), el("span", null, text));
    legend.append(item);
  };
  addLeg("seg-cache", `${formatCompactTokens(latestCached)} from cache`);
  addLeg("seg-new", `${formatCompactTokens(latestNew)} new`);
  addLeg("seg-out", `${formatCompactTokens(latestOutput)} output`);
  frag.append(legend);

  if (recentCalls.length > 0) {
    frag.append(buildCallStrip(recentCalls, byModel, presets, tooltip));
  }
  return frag;
}

/** Call health dot strip (chronological oldest -> newest; cold_start vs cache_break). */
function buildCallStrip(
  recentCalls: RecentCallSnapshot[],
  byModel: ModelSessionStats[],
  presets: ReturnType<typeof modelPresets>,
  tooltip?: TooltipController,
): HTMLElement {
  const stripRow = el("div", "call-strip-row");
  const callCountLabel = recentCalls.length === 1 ? "Last 1 call" : `Last ${recentCalls.length} calls`;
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
        (m) => m.provider === call.provider && m.source === call.source && m.model === call.model,
      )?.model_display_name ?? null;
    const baseModelLabel = formatModelLabel(
      call.model,
      presets,
      callModelDisplayName,
      call.provider,
    );
    const modelDesc = isBuiltinProvider(call.provider, call.source)
      ? baseModelLabel
      : `${baseModelLabel} (${formatProviderBadge(call.provider, call.source)})`;
    const latencyText =
      Number.isFinite(call.latency_ms) && call.latency_ms > 0 ? formatLatencyMs(call.latency_ms) : "";
    const descLine = latencyText ? `${modelDesc} \u00b7 ${latencyText}` : modelDesc;

    const callInput = safeNonNeg(call.input_tokens);
    const callCached = Math.min(callInput, safeNonNeg(call.cached_tokens));
    const callOutput = safeNonNeg(call.output_tokens);
    const callReasoning = safeNonNeg(call.reasoning_tokens);
    const callCacheWrite = safeNonNeg(call.cache_write_tokens ?? 0);
    const inputPart =
      callInput > 0
        ? `${formatCompactTokens(callInput)} in (${Math.round((callCached / callInput) * 100)}% cache)`
        : `${formatCompactTokens(callInput)} in`;
    const metaParts = [inputPart, `${formatCompactTokens(callOutput)} out`];
    if (callReasoning > 0) metaParts.push(`${formatCompactTokens(callReasoning)} think`);
    if (callCacheWrite > 0) metaParts.push(`${formatCompactTokens(callCacheWrite)} cache write`);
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
      dot.addEventListener("blur", (e) => tooltip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null));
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
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    const visiblePills = pillBtns.filter((btn) => !btn.hidden);
    if (visiblePills.length === 0) return;

    const activeIdx = visiblePills.findIndex((btn) => btn === document.activeElement);
    const currentIdx =
      activeIdx !== -1
        ? activeIdx
        : Math.max(0, visiblePills.findIndex((btn) => btn.getAttribute("tabindex") === "0"));
    let nextIdx = currentIdx;
    if (event.key === "ArrowLeft") nextIdx = Math.max(0, currentIdx - 1);
    else if (event.key === "ArrowRight") nextIdx = Math.min(visiblePills.length - 1, currentIdx + 1);
    else if (event.key === "Home") nextIdx = 0;
    else nextIdx = visiblePills.length - 1;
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
  return stripRow;
}

/** Main-thread rows: each row minus its sub-agent slice. Rows that are pure sub-agent
 * spend drop out, so the top card answers "what did this conversation itself spend?".
 * Derived from the log rows only — never from the fold. */
function mainThreadRows(byModel: ReadonlyArray<ModelSessionStats>): ModelSessionStats[] {
  const rows: ModelSessionStats[] = [];
  for (const row of byModel) {
    const sub = row.subagent;
    if (!sub) {
      rows.push(row);
      continue;
    }
    const requests = Math.max(0, safeNonNeg(row.requests) - safeNonNeg(sub.requests));
    if (requests === 0) continue;
    const input = Math.max(0, safeNonNeg(row.input_tokens) - safeNonNeg(sub.input_tokens));
    const mainCached = Math.min(
      input,
      Math.max(0, safeNonNeg(row.cached_tokens) - safeNonNeg(sub.cached_tokens)),
    );
    const mainCacheWrite = Math.min(
      Math.max(0, input - mainCached),
      Math.max(0, safeNonNeg(row.cache_write_tokens ?? 0) - safeNonNeg(sub.cache_write_tokens ?? 0)),
    );
    rows.push({
      ...row,
      requests,
      input_tokens: input,
      cached_tokens: mainCached,
      ...(mainCacheWrite > 0 ? { cache_write_tokens: mainCacheWrite } : { cache_write_tokens: undefined }),
      output_tokens: Math.max(0, safeNonNeg(row.output_tokens) - safeNonNeg(sub.output_tokens)),
      reasoning_tokens: Math.max(
        0,
        safeNonNeg(row.reasoning_tokens) - safeNonNeg(sub.reasoning_tokens),
      ),
      subagent: null,
    });
  }
  return rows;
}

function sumRows(rows: ReadonlyArray<ModelSessionStats>): {
  requests: number;
  input: number;
  cached: number;
  output: number;
  reasoning: number;
} {
  let requests = 0;
  let input = 0;
  let cached = 0;
  let output = 0;
  let reasoning = 0;
  for (const row of rows) {
    requests += safeNonNeg(row.requests);
    input += safeNonNeg(row.input_tokens);
    cached += safeNonNeg(row.cached_tokens);
    output += safeNonNeg(row.output_tokens);
    reasoning += safeNonNeg(row.reasoning_tokens);
  }
  return { requests, input, cached: Math.min(cached, input), output, reasoning };
}

/** The conversation (top) card: the **main thread only**, from the log payload. */
export function buildConversationCard(
  session: SessionUsage,
  latestCachePct: number | null,
  tooltip?: TooltipController,
  titleOverride?: string,
): DocumentFragment {
  const mainRows = mainThreadRows(session.by_model ?? []);
  const totals = sumRows(mainRows);
  const requests = totals.requests;
  const conversationId = session.scope?.conversation_id ?? "";

  // A total that falls is a scope bug: render it as-is and mark it, never clamp it. Both
  // scopes are watched, because a sub-agent can drop out without the main thread moving.
  const treeRequests = safeNonNeg(session.totals.requests);
  let previous: number | undefined;
  let previousTree: number | undefined;
  if (conversationId !== "") {
    previous = lastRenderedRequests.get(conversationId);
    previousTree = lastRenderedTreeRequests.get(conversationId);
    setBoundedConversationRequests(lastRenderedRequests, conversationId, requests);
    setBoundedConversationRequests(lastRenderedTreeRequests, conversationId, treeRequests);
  }
  const decreasing =
    (previous !== undefined && requests < previous) ||
    (previousTree !== undefined && treeRequests < previousTree);
  if (decreasing) {
    console.warn(
      `session totals for ${conversationId} fell (main ${previous ?? "?"}\u2192${requests}, tree ${previousTree ?? "?"}\u2192${treeRequests}); rendering as-is`,
    );
  }

  const costLabel = session.scope?.is_subagent
    ? `Sub-agent of ${(session.scope?.root_conversation_id ?? "").slice(0, 8)} \u00b7 est. cost`
    : "Est. cost";
  return buildSessionTilesAndCost({
    requests,
    input: totals.input,
    cached: totals.cached,
    output: totals.output,
    reasoning: totals.reasoning,
    latestCachePct,
    rows: mainRows,
    costLabel,
    title: titleOverride,
    titleDivider: Boolean(titleOverride),
    decreasing,
    tooltip,
  });
}

/** Per-model rows for the conversation scope. The main/sub split is already in each row
 * (`total = main + subagent`), so nothing is subtracted here. */
function buildByModelCard(
  session: SessionUsage,
  presets: ReturnType<typeof modelPresets>,
): HTMLElement | null {
  return buildOverallUsageCard(session.by_model ?? [], presets);
}

export function buildMonitorView(
  state: AppState,
  tooltip?: TooltipController,
  scoped = true,
): DocumentFragment {
  const frag = document.createDocumentFragment();
  const snap = state.snapshot;
  const platform = snap?.platform ?? "macos";
  const hostSurface = snap?.host_surface ?? "desktop_sidecar";
  const telemetryConnected =
    snap?.ls_telemetry_active === true || snap?.launcher_integration?.hybrid_active === true;
  const stats = snap?.stats ?? null;
  const session = snap?.session_usage ?? null;
  const waitingTitle =
    hostSurface === "hub_sidecar" ? "Waiting for agy --hub to connect"
    : hostSurface === "standalone_browser" ? "Waiting for a request"
    : "Waiting for Antigravity to connect";
  const waitingBody = `${quitReopenCapitalized(platform, hostSurface)} so requests route through the local proxy. Live monitoring works for built-in ${hostSurface === "desktop_sidecar" ? "Antigravity " : ""}models even without an API key.`;

  const appendLimits = (target: DocumentFragment): DocumentFragment => {
    const limitsCard = buildMonitorLimitsCard(state);
    if (limitsCard) target.append(limitsCard);
    return target;
  };

  const hasLiveStatsFallback =
    !scoped && stats !== null && safeNonNeg(stats.usage?.requests ?? 0) > 0;

  // The log is the only source of a session number, so its states come first — but the
  // cause decides the copy: no scope or no telemetry is not "the log is broken".
  if (!session || !session.totals) {
    if (hasLiveStatsFallback && stats) {
      const presets = modelPresets(snap);
      const card = el("section", "card");
      card.append(buildLiveCard(stats, presets, false, tooltip));
      frag.append(card, buildProxySessionFallbackCard(stats, presets, tooltip));
      return appendLimits(frag);
    }
    if (!telemetryConnected) {
      const card = statusCard(waitingTitle, waitingBody, "");
      const live = buildLiveCard(stats, modelPresets(snap), false, tooltip);
      if (live.childNodes.length > 0) card.append(live);
      frag.append(card);
      return appendLimits(frag);
    }
    if (!scoped) {
      const card = statusCard(NO_CALLS_COPY, "", "");
      const live = buildLiveCard(stats, modelPresets(snap), false, tooltip);
      if (live.childNodes.length > 0) card.append(live);
      frag.append(card);
      return appendLimits(frag);
    }
    frag.append(statusCard(UNAVAILABLE_COPY, "", "is-partial"));
    if (stats && safeNonNeg(stats.usage?.requests ?? 0) > 0) {
      const card = el("section", "card");
      card.append(buildLiveCard(stats, modelPresets(snap), false, tooltip));
      frag.append(card);
    }
    return appendLimits(frag);
  }

  if (safeNonNeg(session.totals.requests) <= 0) {
    if (hasLiveStatsFallback && stats) {
      const presets = modelPresets(snap);
      const card = el("section", "card");
      card.append(buildLiveCard(stats, presets, false, tooltip));
      frag.append(card, buildProxySessionFallbackCard(stats, presets, tooltip));
      return appendLimits(frag);
    }
    const title = telemetryConnected ? NO_CALLS_COPY : waitingTitle;
    const sendPrefix =
      hostSurface === "hub_sidecar" ? "Send a message"
      : hostSurface === "standalone_browser" ? "Send a message in agy or Antigravity"
      : "Send a message in Antigravity";
    const body = telemetryConnected
      ? `${sendPrefix} to see live context usage, cache hit health, and cost estimates \u2014 works for built-in models as well as your own API keys.`
      : waitingBody;
    const card = statusCard(title, body, "");
    if (telemetryConnected) {
      const live = buildLiveCard(stats, modelPresets(snap), false, tooltip);
      if (live.childNodes.length > 0) card.append(live);
    }
    frag.append(card);
    return appendLimits(frag);
  }

  const presets = modelPresets(snap);
  const card = el("section", "card");
  card.append(buildLiveCard(stats, presets, session.scope?.is_subagent === true, tooltip));
  const sessionTitle =
    !scoped && hostSurface !== "desktop_sidecar" ? "Latest session" : undefined;
  card.append(buildConversationCard(session, latestCallCachePct(stats), tooltip, sessionTitle));
  frag.append(card);

  const byModelCard = buildByModelCard(session, presets);
  if (byModelCard) frag.append(byModelCard);

  return appendLimits(frag);
}
