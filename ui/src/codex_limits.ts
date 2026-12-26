import { el } from "./dom.ts";
import type {
  CodexUsageLimits,
  CodexUsageWindow,
  OllamaBalanceSnapshot,
  OllamaBalanceStatus,
} from "./types.ts";

const POPOVER_ID = "quota-popover";

function formatDayPart(reset: Date, now: Date): string {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const nextWeek = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 7);
  if (reset >= today && reset < tomorrow) return "today";
  if (reset < nextWeek) return reset.toLocaleDateString(undefined, { weekday: "short" });
  return reset.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: reset.getFullYear() !== now.getFullYear() ? "numeric" : undefined,
  });
}

function formatResetTime(reset: Date, now: Date): string {
  const day = formatDayPart(reset, now);
  const time = reset.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return `Resets ${day} at ${time}`;
}

function formatCompactResetTime(reset: Date, now: Date): string {
  const day = formatDayPart(reset, now);
  const time = reset.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return day === "today" ? time : `${day} ${time}`;
}

function formatSubtextResetTime(reset: Date, now: Date): string {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const nextWeek = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 7);
  const time = reset.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (reset >= today && reset < tomorrow) return `Resets ${time}`;
  if (reset < nextWeek) {
    const weekday = reset.toLocaleDateString(undefined, { weekday: "short" });
    return `Resets ${weekday} ${time}`;
  }
  const farOut = reset.getTime() - now.getTime() >= 180 * 86_400_000;
  const monthDayOrYear = reset.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: farOut ? "numeric" : undefined,
  });
  return `Resets ${monthDayOrYear} ${time}`;
}

function compactLimitLabel(label: string, compact = false): string {
  if (compact) {
    if (label === "5-hour limit") return "5h";
    if (label === "Weekly limit" || label === "Weekly") return "Wk";
    if (label === "Monthly limit") return "Mo";
    if (label === "Included credits") return "Inc";
    if (label === "Session") return "Ses";
  }
  if (label === "5-hour limit") return "5h limit";
  if (label === "Included credits") return "Included";
  return label;
}

export interface QuotaRowInput {
  label: string;
  shortLabel?: string;
  compact?: boolean;
  ariaLabel: string;
  remainingPercent: number;
  resetsAtMs: number | null;
  disabled?: boolean;
  stale?: boolean;
  staleDetail?: string | null;
  subtext?: string | null;
  detailLines?: ReadonlyArray<string>;
}

export interface StaleTileOptions {
  stale?: boolean;
  staleDetail?: string | null;
}

export function formatStaleDetail(
  fetchedAtMs: number | null | undefined,
  error: string,
  nowMs: number,
): string {
  const cleanErr = error.trim();
  if (
    fetchedAtMs == null ||
    !Number.isFinite(fetchedAtMs) ||
    nowMs < fetchedAtMs
  ) {
    return cleanErr;
  }
  const diffMs = nowMs - fetchedAtMs;
  const age =
    diffMs < 60_000
      ? "just now"
      : diffMs < 3_600_000
        ? `${Math.floor(diffMs / 60_000)}m ago`
        : diffMs < 86_400_000
          ? `${Math.floor(diffMs / 3_600_000)}h ago`
          : `${Math.floor(diffMs / 86_400_000)}d ago`;
  return cleanErr ? `Cached ${age} \u00b7 ${cleanErr}` : `Cached ${age}`;
}

export function formatRemainingPercent(remaining: number): string {
  const rounded = Math.round(remaining);
  return rounded === 0 && remaining > 0 ? "<1" :
    rounded === 100 && remaining < 100 ? ">99" : String(rounded);
}

type QuotaToneClass = "" | "is-warn" | "is-danger" | "is-disabled";

function quotaToneClass(remainingPercent: number, disabled?: boolean): QuotaToneClass {
  if (disabled) return "is-disabled";
  const rounded = Math.round(remainingPercent);
  if (remainingPercent <= 0 || rounded <= 5) return "is-danger";
  if (rounded <= 20) return "is-warn";
  return "";
}

interface QuotaPopoverState {
  pop: HTMLElement;
  activeTile: HTMLElement | null;
  onKeyDown: (e: Event) => void;
  onDismiss: () => void;
  onToggle: (e: Event) => void;
}

const popoverStates = new WeakMap<Document, QuotaPopoverState>();
const popoverHideListeners = new WeakMap<
  Document,
  Set<(focusRelatedTarget?: EventTarget | null) => void>
>();

function notifyPopoverHide(
  doc: Document,
  focusRelatedTarget?: EventTarget | null,
): void {
  const listeners = popoverHideListeners.get(doc);
  if (!listeners || listeners.size === 0) return;
  for (const listener of [...listeners]) {
    listener(focusRelatedTarget);
  }
}

function hidePopoverState(
  state: QuotaPopoverState,
  doc?: Document,
  focusRelatedTarget?: EventTarget | null,
): void {
  const wasOpen =
    state.activeTile !== null || state.pop.classList.contains("visible");
  if (state.activeTile) {
    state.activeTile.removeAttribute("aria-describedby");
    state.activeTile = null;
  }
  state.pop.classList.remove("visible");
  state.pop.setAttribute("aria-hidden", "true");
  if (wasOpen) {
    const targetDoc =
      doc ?? state.pop.ownerDocument ?? (typeof document !== "undefined" ? document : null);
    if (targetDoc) {
      notifyPopoverHide(targetDoc, focusRelatedTarget);
    }
  }
}

function getOrCreatePopoverState(doc: Document): QuotaPopoverState {
  const existing = popoverStates.get(doc);
  if (existing) {
    if (existing.pop.parentNode !== doc.body && doc.body) {
      doc.body.append(existing.pop);
    }
    return existing;
  }

  const pop = el("div", "quota-popover");
  pop.id = POPOVER_ID;
  pop.setAttribute("role", "tooltip");
  pop.setAttribute("aria-hidden", "true");

  const state: QuotaPopoverState = {
    pop,
    activeTile: null,
    onKeyDown: (e: Event) => {
      if ((e as KeyboardEvent).key === "Escape" && state.activeTile) {
        hidePopoverState(state, doc);
      }
    },
    onDismiss: () => {
      if (state.activeTile) {
        hidePopoverState(state, doc);
      }
    },
    onToggle: (e: Event) => {
      const toggleEv = e as Event & { newState?: unknown };
      if (toggleEv.newState === "closed") {
        const wasOpen =
          state.activeTile !== null || state.pop.classList.contains("visible");
        if (wasOpen) {
          hidePopoverState(state, doc);
        } else {
          notifyPopoverHide(doc);
        }
      }
    },
  };

  doc.body?.append(pop);
  doc.addEventListener("keydown", state.onKeyDown);
  doc.addEventListener("scroll", state.onDismiss, { capture: true, passive: true });
  pop.addEventListener("toggle", state.onToggle);
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("resize", state.onDismiss);
  }

  popoverStates.set(doc, state);
  return state;
}

export function hideQuotaPopover(): void {
  if (typeof document === "undefined") return;
  const state = popoverStates.get(document);
  if (state) hidePopoverState(state, document);
}

export function hideQuotaPopoverIfInside(ancestor: HTMLElement): void {
  const doc = ancestor.ownerDocument ?? (typeof document !== "undefined" ? document : null);
  if (!doc) return;
  const state = popoverStates.get(doc);
  if (state?.activeTile && ancestor.contains(state.activeTile)) {
    hidePopoverState(state, doc);
  }
}

export function isQuotaPopoverOpenInside(ancestor: HTMLElement): boolean {
  const doc = ancestor.ownerDocument ?? (typeof document !== "undefined" ? document : null);
  if (!doc) return false;
  const state = popoverStates.get(doc);
  return (
    state !== undefined &&
    state.activeTile !== null &&
    state.pop.classList.contains("visible") &&
    ancestor.contains(state.activeTile)
  );
}

export function onQuotaPopoverHide(
  doc: Document | null,
  listener: (focusRelatedTarget?: EventTarget | null) => void,
): () => void {
  const targetDoc = doc ?? (typeof document !== "undefined" ? document : null);
  if (!targetDoc) {
    return () => {};
  }
  let listeners = popoverHideListeners.get(targetDoc);
  if (!listeners) {
    listeners = new Set();
    popoverHideListeners.set(targetDoc, listeners);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function destroyQuotaPopover(): void {
  if (typeof document === "undefined") return;
  const state = popoverStates.get(document);
  if (state) {
    hidePopoverState(state, document);
    document.removeEventListener("keydown", state.onKeyDown);
    document.removeEventListener("scroll", state.onDismiss, true);
    state.pop.removeEventListener("toggle", state.onToggle);
    if (typeof window !== "undefined" && typeof window.removeEventListener === "function") {
      window.removeEventListener("resize", state.onDismiss);
    }
    state.pop.remove();
    popoverStates.delete(document);
  }
  popoverHideListeners.delete(document);
}

export function localDayKey(now: Date): string {
  return `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
}

export function createDeferredQuotaRenderer<T>(opts: {
  root: HTMLElement;
  body: HTMLElement;
  onRender: (args: T) => void;
  onClear?: () => void;
}): {
  update: (visible: boolean, sig: string, args: T) => void;
  destroy: () => void;
} {
  let lastSig = "hidden";
  let pending: { sig: string; args: T } | null = null;
  let destroyed = false;
  let unsubscribeHide: (() => void) | null = null;

  const doc = opts.body.ownerDocument ?? (typeof document !== "undefined" ? document : null);

  const isFocusInside = (excludedRelatedTarget?: EventTarget | null): boolean => {
    if (excludedRelatedTarget !== undefined) {
      return Boolean(excludedRelatedTarget && opts.body.contains(excludedRelatedTarget as Node));
    }
    const active = doc?.activeElement ?? null;
    return active !== null && opts.body.contains(active as Node);
  };

  const commit = (sig: string, args: T): void => {
    pending = null;
    hideQuotaPopoverIfInside(opts.body);
    opts.root.hidden = false;
    opts.body.replaceChildren();
    lastSig = sig;
    opts.onRender(args);
  };

  const flushIfIdle = (excludedRelatedTarget?: EventTarget | null): void => {
    if (destroyed || pending === null) return;
    if (isQuotaPopoverOpenInside(opts.body) || isFocusInside(excludedRelatedTarget)) {
      return;
    }
    const { sig, args } = pending;
    pending = null;
    if (sig !== lastSig) {
      commit(sig, args);
    }
  };

  const onFocusOut = (event: Event): void => {
    const related = (event as { relatedTarget?: EventTarget | null }).relatedTarget ?? null;
    flushIfIdle(related);
  };

  opts.body.addEventListener("focusout", onFocusOut);
  if (doc) {
    unsubscribeHide = onQuotaPopoverHide(doc, (related) => flushIfIdle(related));
  }

  return {
    update: (visible: boolean, sig: string, args: T): void => {
      if (destroyed) return;
      if (!visible) {
        pending = null;
        hideQuotaPopoverIfInside(opts.body);
        opts.root.hidden = true;
        opts.body.replaceChildren();
        opts.onClear?.();
        lastSig = "hidden";
        return;
      }
      if (sig === lastSig) {
        pending = null;
        return;
      }
      if (isQuotaPopoverOpenInside(opts.body) || isFocusInside()) {
        pending = { sig, args };
        return;
      }
      commit(sig, args);
    },
    destroy: (): void => {
      if (destroyed) return;
      destroyed = true;
      pending = null;
      opts.body.removeEventListener("focusout", onFocusOut);
      unsubscribeHide?.();
      unsubscribeHide = null;
    },
  };
}

function positionAndShowPopover(
  tile: HTMLElement,
  nodes: ReadonlyArray<HTMLElement>,
): void {
  const doc = tile.ownerDocument ?? document;
  const state = getOrCreatePopoverState(doc);

  if (state.activeTile && state.activeTile !== tile) {
    state.activeTile.removeAttribute("aria-describedby");
  }
  state.activeTile = tile;
  tile.setAttribute("aria-describedby", POPOVER_ID);
  state.pop.replaceChildren(...nodes);

  // Position and clamp within viewport
  state.pop.style.left = "0px";
  state.pop.style.top = "0px";
  const popRect = state.pop.getBoundingClientRect();
  const tileRect = tile.getBoundingClientRect();

  const vw =
    typeof window !== "undefined" && Number.isFinite(window.innerWidth) && window.innerWidth > 0
      ? window.innerWidth
      : (doc.documentElement?.clientWidth || 460);
  const vh =
    typeof window !== "undefined" && Number.isFinite(window.innerHeight) && window.innerHeight > 0
      ? window.innerHeight
      : (doc.documentElement?.clientHeight || 800);

  const pad = 10;
  const gap = 6;
  const headerClearance = 48;
  const footerClearance = 42;

  let top = tileRect.top - popRect.height - gap;
  if (top < headerClearance) {
    top = tileRect.bottom + gap;
  }
  const maxTop = vh - footerClearance - popRect.height;
  if (top > maxTop) {
    top = Math.max(headerClearance, maxTop);
  }

  let left = tileRect.left + (tileRect.width - popRect.width) / 2;
  const maxLeft = Math.max(pad, vw - popRect.width - pad);
  left = Math.max(pad, Math.min(left, maxLeft));

  state.pop.style.left = `${Math.round(left)}px`;
  state.pop.style.top = `${Math.round(top)}px`;
  state.pop.setAttribute("aria-hidden", "false");
  state.pop.classList.add("visible");
}

export function showFloatingPopover(
  anchor: HTMLElement,
  nodes: ReadonlyArray<HTMLElement>,
): void {
  positionAndShowPopover(anchor, nodes);
}

export function attachFloatingPopoverEvents(
  anchor: HTMLElement,
  buildNodes: () => ReadonlyArray<HTMLElement>,
): void {
  attachQuotaPopoverEvents(anchor, () => {
    positionAndShowPopover(anchor, buildNodes());
  });
}

function attachQuotaPopoverEvents(tile: HTMLElement, onShow: () => void): void {
  const onHide = (event?: Event) => {
    const doc = tile.ownerDocument ?? document;
    const state = popoverStates.get(doc);
    if (state?.activeTile === tile) {
      const focusRelatedTarget =
        event?.type === "blur"
          ? ((event as { relatedTarget?: EventTarget | null }).relatedTarget ?? null)
          : undefined;
      hidePopoverState(state, doc, focusRelatedTarget);
    }
  };
  tile.addEventListener("mouseenter", onShow);
  tile.addEventListener("mouseleave", onHide);
  tile.addEventListener("focus", onShow);
  tile.addEventListener("blur", onHide);
}

function showQuotaPopover(
  tile: HTMLElement,
  input: QuotaRowInput,
  clampedPct: number,
  toneCls: QuotaToneClass,
  fullResetText: string | null,
): void {
  const hdr = el("div", "quota-pop-hdr");
  const title = el("span", null, input.label);
  const pct = el(
    "span",
    toneCls ? `quota-pop-pct ${toneCls}` : "quota-pop-pct",
    `${formatRemainingPercent(clampedPct)}% left`,
  );
  hdr.append(title, pct);

  const nodes: HTMLElement[] = [hdr];
  const detailLines = (input.detailLines ?? []).filter((line) => line.length > 0);
  for (const line of detailLines) {
    nodes.push(el("p", "quota-pop-detail", line));
  }
  if (fullResetText) {
    nodes.push(el("p", "quota-pop-detail", fullResetText));
  } else if (detailLines.length === 0) {
    nodes.push(el("p", "quota-pop-detail is-muted", "No active reset window"));
  }
  if (input.disabled) {
    nodes.push(el("p", "quota-pop-note", "Blocked by weekly limit"));
  } else if (input.stale && input.staleDetail) {
    nodes.push(el("p", "quota-pop-note is-stale", input.staleDetail));
  }
  positionAndShowPopover(tile, nodes);
}

export function buildQuotaRow(input: QuotaRowInput, now: Date): HTMLElement {
  const clampedPct = Math.max(
    0,
    Math.min(100, Number.isFinite(input.remainingPercent) ? input.remainingPercent : 0),
  );
  const toneCls = quotaToneClass(clampedPct, input.disabled);
  const staleCls = input.stale && !input.disabled ? "is-stale" : "";
  const pctText = `${formatRemainingPercent(clampedPct)}%`;
  const labelText = input.shortLabel ?? compactLimitLabel(input.label, input.compact);
  const reset = input.resetsAtMs == null ? null : new Date(input.resetsAtMs);
  const hasUpcomingReset = reset !== null && Number.isFinite(reset.getTime()) && reset > now;
  const fullResetText = hasUpcomingReset ? formatResetTime(reset, now) : null;

  let tile: HTMLElement;
  if (input.compact) {
    tile = el(
      "div",
      ["monitor-limit-cell", toneCls, staleCls].filter(Boolean).join(" "),
    );
    const top = el("div", "mlim-top");
    top.append(el("span", "mlim-label", labelText), el("span", "mlim-pct num", pctText));
    const track = el("div", "mlim-track");
    const fill = el("div", ["mlim-fill", toneCls, staleCls].filter(Boolean).join(" "));
    fill.style.width = `${clampedPct}%`;
    track.append(fill);
    tile.append(top, track);
  } else {
    tile = el("div", ["codex-limit", toneCls, staleCls].filter(Boolean).join(" "));
    const fill = el("div", "quota-fill");
    fill.style.width = `${clampedPct}%`;

    const top = el("div", "quota-top");
    top.append(
      el("span", "quota-label", labelText),
      el("strong", "quota-pct", pctText),
    );
    tile.append(fill, top);

    const subtext = input.subtext?.trim() ? input.subtext : null;
    const compactResetText = hasUpcomingReset
      ? subtext
        ? formatSubtextResetTime(reset, now)
        : formatCompactResetTime(reset, now)
      : null;
    if (subtext || compactResetText) {
      const bottom = el("div", "quota-bottom");
      if (subtext) {
        bottom.append(el("span", "quota-subtext", subtext));
      }
      if (compactResetText) {
        bottom.append(el("span", "quota-reset", compactResetText));
      }
      tile.append(bottom);
    }
  }

  tile.setAttribute("role", "progressbar");
  tile.setAttribute("aria-valuemin", "0");
  tile.setAttribute("aria-valuemax", "100");
  tile.setAttribute("aria-valuenow", String(Math.round(clampedPct)));
  tile.setAttribute("aria-label", input.ariaLabel);
  tile.setAttribute("tabindex", "0");

  attachQuotaPopoverEvents(tile, () => {
    showQuotaPopover(tile, input, clampedPct, toneCls, fullResetText);
  });

  return tile;
}

function effectiveCodexWindow(window: CodexUsageWindow, now: Date): {
  remainingPercent: number;
  resetsAtMs: number | null;
} {
  const rawResetsAtMs = window.resets_at == null ? null : window.resets_at * 1000;
  const resetElapsed = rawResetsAtMs !== null && rawResetsAtMs <= now.getTime();
  return {
    remainingPercent: resetElapsed ? 100 : 100 - window.used_percent,
    resetsAtMs: resetElapsed ? null : rawResetsAtMs,
  };
}

function buildLimitRow(
  label: string,
  shortLabel: string,
  window: CodexUsageWindow | null | undefined,
  now: Date,
  cappedByWeekly = false,
  compact = false,
): HTMLElement | null {
  if (!window) {
    if (compact) return null;
    const tile = el("div", "codex-limit is-disabled");
    const top = el("div", "quota-top");
    top.append(el("span", "quota-label", compactLimitLabel(label)));
    tile.append(top, el("span", "quota-reset", "Unavailable"));
    return tile;
  }

  const effective = effectiveCodexWindow(window, now);
  return buildQuotaRow({
    label,
    shortLabel: compact ? shortLabel : undefined,
    compact,
    ariaLabel: `${label} remaining`,
    remainingPercent: cappedByWeekly ? 0 : effective.remainingPercent,
    resetsAtMs: effective.resetsAtMs,
    disabled: cappedByWeekly ? effective.remainingPercent > 0 : false,
  }, now);
}

export function buildCodexLimitTiles(
  limits: CodexUsageLimits,
  now: Date,
  compact = false,
): HTMLElement[] {
  if (!limits.five_hour && !limits.weekly) return [];
  const weeklyEffective = limits.weekly ? effectiveCodexWindow(limits.weekly, now) : null;
  const weeklyExhausted = weeklyEffective !== null && weeklyEffective.remainingPercent <= 0;
  return [
    buildLimitRow("5-hour limit", "5h", limits.five_hour, now, weeklyExhausted, compact),
    buildLimitRow("Weekly limit", "Wk", limits.weekly, now, false, compact),
  ].filter((t): t is HTMLElement => t !== null);
}

export function createCodexLimitsView() {
  const root = el("section", "divider codex-limits");
  const heading = el("h4", "sec-t", "Usage limits");
  heading.id = "codex-limits-title";
  root.setAttribute("aria-labelledby", heading.id);
  root.append(heading);
  root.hidden = true;
  const body = el("div");
  root.append(body);

  const renderer = createDeferredQuotaRenderer<{
    limits: CodexUsageLimits | null | undefined;
    now: Date;
  }>({
    root,
    body,
    onRender: ({ limits, now }) => {
      const tiles = limits ? buildCodexLimitTiles(limits, now) : [];
      if (tiles.length === 0) {
        body.append(el("p", "codex-limit-note", "Usage limits unavailable"));
        return;
      }
      const grid = el("div", "quota-grid");
      grid.append(...tiles);
      body.append(grid);
    },
  });

  const update = (visible: boolean, limits: CodexUsageLimits | null | undefined) => {
    const nowMs = Date.now();
    const now = new Date(nowMs);
    const resetFlags = limits
      ? [
          limits.five_hour?.resets_at != null ? limits.five_hour.resets_at * 1000 <= nowMs : null,
          limits.weekly?.resets_at != null ? limits.weekly.resets_at * 1000 <= nowMs : null,
        ]
      : null;
    const sig = visible
      ? JSON.stringify([visible, limits ?? null, resetFlags, localDayKey(now)])
      : "hidden";
    renderer.update(visible, sig, { limits, now });
  };

  return { root, update, destroy: renderer.destroy };
}

function formatExactUsd(usd: number): string {
  const safe = Number.isFinite(usd) ? Math.max(0, usd) : 0;
  return `$${safe.toFixed(2)}`;
}

function parseIsoTimestampMs(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const parsed = Date.parse(raw);
  return Number.isFinite(parsed) ? parsed : null;
}

function buildPurchasedCreditsTile(
  purchasedUsd: number,
  compact = false,
  opts?: StaleTileOptions,
): HTMLElement {
  const isStale = opts?.stale === true;
  const baseCls = compact ? "monitor-limit-cell is-balance" : "codex-limit";
  const tile = el("div", isStale ? `${baseCls} is-stale` : baseCls);
  tile.setAttribute("aria-label", "Purchased credits balance");
  tile.setAttribute("tabindex", "0");

  const formatted = formatExactUsd(purchasedUsd);
  if (compact) {
    const top = el("div", "mlim-top");
    top.append(el("span", "mlim-label", "Top-up"), el("span", "mlim-pct num", formatted));
    tile.append(top);
  } else {
    const top = el("div", "quota-top");
    top.append(
      el("span", "quota-label", "Purchased"),
      el("strong", "quota-pct", formatted),
    );
    tile.append(top, el("span", "quota-reset", "Top-up balance"));
  }

  attachQuotaPopoverEvents(tile, () => {
    const hdr = el("div", "quota-pop-hdr");
    hdr.append(
      el("span", null, "Purchased credits"),
      el("span", isStale ? "quota-pop-pct is-stale" : "quota-pop-pct", formatted),
    );
    const nodes: HTMLElement[] = [
      hdr,
      el(
        "p",
        "quota-pop-detail",
        "Purchased credits drain after monthly included credits.",
      ),
    ];
    if (isStale && opts?.staleDetail) {
      nodes.push(el("p", "quota-pop-note is-stale", opts.staleDetail));
    }
    positionAndShowPopover(tile, nodes);
  });

  return tile;
}

function isIsoResetElapsed(raw: string | null | undefined, nowMs: number): boolean {
  const ms = parseIsoTimestampMs(raw);
  return ms !== null && ms <= nowMs;
}

export function buildOllamaLimitTiles(
  snap: OllamaBalanceSnapshot,
  now: Date,
  compact = false,
  opts?: StaleTileOptions,
): HTMLElement[] {
  const tiles: HTMLElement[] = [];

  if (snap.included && snap.included.allowance_usd > 0) {
    const allowance = snap.included.allowance_usd;
    const balance = Math.max(0, Math.min(allowance, snap.included.balance_usd));
    const remainingPercent = (balance / allowance) * 100;
    const resetsAtMs = parseIsoTimestampMs(snap.included.period_until);
    const subtext = `${formatExactUsd(snap.included.balance_usd)} / ${formatExactUsd(allowance)}`;
    tiles.push(
      buildQuotaRow(
        {
          label: "Included credits",
          shortLabel: compact ? "Inc" : undefined,
          compact,
          ariaLabel: "Included credits remaining",
          remainingPercent,
          resetsAtMs,
          stale: opts?.stale,
          staleDetail: opts?.staleDetail,
          subtext,
          detailLines: [`${subtext} remaining`],
        },
        now,
      ),
    );
  }

  if (snap.purchased_balance_usd != null && snap.purchased_balance_usd > 0) {
    tiles.push(buildPurchasedCreditsTile(snap.purchased_balance_usd, compact, opts));
  }

  if (snap.session) {
    tiles.push(
      buildQuotaRow(
        {
          label: "Session",
          shortLabel: compact ? "Ses" : undefined,
          compact,
          ariaLabel: "Session remaining",
          remainingPercent: snap.session.remaining_percent,
          resetsAtMs: parseIsoTimestampMs(snap.session.resets_at),
          stale: opts?.stale,
          staleDetail: opts?.staleDetail,
        },
        now,
      ),
    );
  }

  if (snap.weekly) {
    tiles.push(
      buildQuotaRow(
        {
          label: "Weekly",
          shortLabel: compact ? "Wk" : undefined,
          compact,
          ariaLabel: "Weekly remaining",
          remainingPercent: snap.weekly.remaining_percent,
          resetsAtMs: parseIsoTimestampMs(snap.weekly.resets_at),
          stale: opts?.stale,
          staleDetail: opts?.staleDetail,
        },
        now,
      ),
    );
  }

  return tiles;
}

export function createOllamaLimitsView() {
  const root = el("section", "divider codex-limits");
  const heading = el("h4", "sec-t", "Usage limits");
  heading.id = "ollama-limits-title";
  root.setAttribute("aria-labelledby", heading.id);
  root.append(heading);
  root.hidden = true;
  const body = el("div");
  root.append(body);

  const renderer = createDeferredQuotaRenderer<{
    status: OllamaBalanceStatus | null | undefined;
    now: Date;
  }>({
    root,
    body,
    onRender: ({ status, now }) => {
      const snap: OllamaBalanceSnapshot | null = status?.snapshot ?? null;
      if (!snap) {
        if (status?.refreshing) {
          body.append(el("p", "codex-limit-note", "Loading usage limits\u2026"));
          return;
        }
        if (status?.last_error) {
          body.append(el("p", "codex-limit-note", status.last_error));
          return;
        }
        body.append(el("p", "codex-limit-note", "Usage limits unavailable"));
        return;
      }

      const lastError = status?.last_error?.trim() || null;
      const staleDetail = lastError
        ? formatStaleDetail(status?.fetched_at_ms, lastError, now.getTime())
        : null;
      const tiles = buildOllamaLimitTiles(
        snap,
        now,
        false,
        lastError ? { stale: true, staleDetail } : undefined,
      );

      if (tiles.length > 0) {
        const grid = el("div", "quota-grid");
        grid.append(...tiles);
        body.append(grid);
        if (lastError) {
          body.append(el("p", "codex-limit-note", lastError));
        }
      } else {
        body.append(el("p", "codex-limit-note", lastError ?? "Usage limits unavailable"));
      }
    },
  });

  const update = (visible: boolean, status: OllamaBalanceStatus | null | undefined) => {
    const nowMs = Date.now();
    const now = new Date(nowMs);
    const snap = status?.snapshot ?? null;
    const resetFlags = snap
      ? [
          snap.included ? isIsoResetElapsed(snap.included.period_until, nowMs) : null,
          snap.session ? isIsoResetElapsed(snap.session.resets_at, nowMs) : null,
          snap.weekly ? isIsoResetElapsed(snap.weekly.resets_at, nowMs) : null,
        ]
      : null;
    const sig = visible
      ? JSON.stringify([visible, status ?? null, resetFlags, localDayKey(now)])
      : "hidden";
    renderer.update(visible, sig, { status, now });
  };

  return { root, update, destroy: renderer.destroy };
}
