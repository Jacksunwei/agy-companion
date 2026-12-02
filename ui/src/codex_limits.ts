import { el } from "./dom.ts";
import type { CodexUsageLimits, CodexUsageWindow } from "./types.ts";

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

function compactLimitLabel(label: string): string {
  return label === "5-hour limit" ? "5h limit" : label;
}

export interface QuotaRowInput {
  label: string;
  ariaLabel: string;
  remainingPercent: number;
  resetsAtMs: number | null;
  disabled?: boolean;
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
}

const popoverStates = new WeakMap<Document, QuotaPopoverState>();

function hidePopoverState(state: QuotaPopoverState): void {
  if (state.activeTile) {
    state.activeTile.removeAttribute("aria-describedby");
    state.activeTile = null;
  }
  state.pop.classList.remove("visible");
  state.pop.setAttribute("aria-hidden", "true");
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
        hidePopoverState(state);
      }
    },
    onDismiss: () => {
      if (state.activeTile) {
        hidePopoverState(state);
      }
    },
  };

  doc.body?.append(pop);
  doc.addEventListener("keydown", state.onKeyDown);
  doc.addEventListener("scroll", state.onDismiss, { capture: true, passive: true });
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("resize", state.onDismiss);
  }

  popoverStates.set(doc, state);
  return state;
}

export function hideQuotaPopover(): void {
  if (typeof document === "undefined") return;
  const state = popoverStates.get(document);
  if (state) hidePopoverState(state);
}

export function hideQuotaPopoverIfInside(ancestor: HTMLElement): void {
  const doc = ancestor.ownerDocument ?? (typeof document !== "undefined" ? document : null);
  if (!doc) return;
  const state = popoverStates.get(doc);
  if (state?.activeTile && ancestor.contains(state.activeTile)) {
    hidePopoverState(state);
  }
}

export function destroyQuotaPopover(): void {
  if (typeof document === "undefined") return;
  const state = popoverStates.get(document);
  if (!state) return;
  hidePopoverState(state);
  document.removeEventListener("keydown", state.onKeyDown);
  document.removeEventListener("scroll", state.onDismiss, true);
  if (typeof window !== "undefined" && typeof window.removeEventListener === "function") {
    window.removeEventListener("resize", state.onDismiss);
  }
  state.pop.remove();
  popoverStates.delete(document);
}

function showQuotaPopover(
  tile: HTMLElement,
  input: QuotaRowInput,
  clampedPct: number,
  toneCls: QuotaToneClass,
  fullResetText: string | null,
): void {
  const doc = tile.ownerDocument ?? document;
  const state = getOrCreatePopoverState(doc);

  if (state.activeTile && state.activeTile !== tile) {
    state.activeTile.removeAttribute("aria-describedby");
  }
  state.activeTile = tile;
  tile.setAttribute("aria-describedby", POPOVER_ID);

  const hdr = el("div", "quota-pop-hdr");
  const title = el("span", null, input.label);
  const pct = el(
    "span",
    toneCls ? `quota-pop-pct ${toneCls}` : "quota-pop-pct",
    `${formatRemainingPercent(clampedPct)}% left`,
  );
  hdr.append(title, pct);

  const detail = el(
    "p",
    fullResetText ? "quota-pop-detail" : "quota-pop-detail is-muted",
    fullResetText ?? "No active reset window",
  );

  const nodes: HTMLElement[] = [hdr, detail];
  if (input.disabled) {
    nodes.push(el("p", "quota-pop-note", "Blocked by weekly limit"));
  }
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

export function buildQuotaRow(input: QuotaRowInput, now: Date): HTMLElement {
  const clampedPct = Math.max(
    0,
    Math.min(100, Number.isFinite(input.remainingPercent) ? input.remainingPercent : 0),
  );
  const toneCls = quotaToneClass(clampedPct, input.disabled);
  const tile = el("div", toneCls ? `codex-limit ${toneCls}` : "codex-limit");
  tile.setAttribute("role", "progressbar");
  tile.setAttribute("aria-valuemin", "0");
  tile.setAttribute("aria-valuemax", "100");
  tile.setAttribute("aria-valuenow", String(Math.round(clampedPct)));
  tile.setAttribute("aria-label", input.ariaLabel);
  tile.setAttribute("tabindex", "0");

  const fill = el("div", "quota-fill");
  fill.style.width = `${clampedPct}%`;

  const top = el("div", "quota-top");
  top.append(
    el("span", "quota-label", compactLimitLabel(input.label)),
    el("strong", "quota-pct", `${formatRemainingPercent(clampedPct)}%`),
  );

  tile.append(fill, top);

  const reset = input.resetsAtMs == null ? null : new Date(input.resetsAtMs);
  const hasUpcomingReset = reset !== null && reset > now;
  const fullResetText = hasUpcomingReset ? formatResetTime(reset, now) : null;
  if (hasUpcomingReset) {
    tile.append(el("span", "quota-reset", formatCompactResetTime(reset, now)));
  }

  const onShow = () => showQuotaPopover(tile, input, clampedPct, toneCls, fullResetText);
  const onHide = () => {
    const doc = tile.ownerDocument ?? document;
    const state = popoverStates.get(doc);
    if (state?.activeTile === tile) {
      hidePopoverState(state);
    }
  };
  tile.addEventListener("mouseenter", onShow);
  tile.addEventListener("mouseleave", onHide);
  tile.addEventListener("focus", onShow);
  tile.addEventListener("blur", onHide);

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
  window: CodexUsageWindow | null | undefined,
  now: Date,
  cappedByWeekly = false,
): HTMLElement {
  if (!window) {
    const tile = el("div", "codex-limit is-disabled");
    const top = el("div", "quota-top");
    top.append(el("span", "quota-label", compactLimitLabel(label)));
    tile.append(top, el("span", "quota-reset", "Unavailable"));
    return tile;
  }

  const effective = effectiveCodexWindow(window, now);
  return buildQuotaRow({
    label,
    ariaLabel: `${label} remaining`,
    remainingPercent: cappedByWeekly ? 0 : effective.remainingPercent,
    resetsAtMs: effective.resetsAtMs,
    disabled: cappedByWeekly ? effective.remainingPercent > 0 : false,
  }, now);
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

  const update = (visible: boolean, limits: CodexUsageLimits | null | undefined) => {
    hideQuotaPopoverIfInside(body);
    root.hidden = !visible;
    body.replaceChildren();
    if (!visible) return;
    if (!limits?.five_hour && !limits?.weekly) {
      body.append(el("p", "codex-limit-note", "Usage limits unavailable"));
      return;
    }

    const now = new Date(Date.now());
    const weeklyEffective = limits.weekly ? effectiveCodexWindow(limits.weekly, now) : null;
    const weeklyExhausted = weeklyEffective !== null && weeklyEffective.remainingPercent <= 0;
    const grid = el("div", "quota-grid");
    grid.append(
      buildLimitRow("5-hour limit", limits.five_hour, now, weeklyExhausted),
      buildLimitRow("Weekly limit", limits.weekly, now),
    );
    body.append(grid);
  };

  return { root, update };
}
