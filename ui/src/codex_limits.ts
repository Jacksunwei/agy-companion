import { el } from "./dom.ts";
import type { CodexUsageLimits, CodexUsageWindow } from "./types.ts";

const STALE_AFTER_MS = 30 * 60_000;

function formatResetTime(reset: Date, now: Date): string {
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const nextWeek = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 7);
  const day = reset >= today && reset < tomorrow
    ? "today"
    : reset < nextWeek
      ? reset.toLocaleDateString(undefined, { weekday: "short" })
      : reset.toLocaleDateString(undefined, {
          month: "short",
          day: "numeric",
          year: reset.getFullYear() !== now.getFullYear() ? "numeric" : undefined,
        });
  const time = reset.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return `Resets ${day} at ${time}`;
}

export interface QuotaRowInput {
  label: string;
  ariaLabel: string;
  remainingPercent: number;
  resetsAtMs: number | null;
  disabled?: boolean;
  staleNoteId?: string | null;
}

export function formatRemainingPercent(remaining: number): string {
  const rounded = Math.round(remaining);
  return rounded === 0 && remaining > 0 ? "<1" :
    rounded === 100 && remaining < 100 ? ">99" : String(rounded);
}

function quotaRowClassName(input: QuotaRowInput): string {
  if (input.disabled) return "codex-limit is-disabled";
  if (input.staleNoteId) return "codex-limit";
  const rounded = Math.round(input.remainingPercent);
  if (rounded <= 5) return "codex-limit is-danger";
  if (rounded <= 20) return "codex-limit is-warn";
  return "codex-limit";
}

export function buildQuotaRow(input: QuotaRowInput, now: Date): HTMLElement {
  const row = el("div", quotaRowClassName(input));
  const meta = el("div", "codex-limit-meta");
  meta.append(el("span", "codex-limit-name", input.label));
  const reset = input.resetsAtMs == null ? null : new Date(input.resetsAtMs);
  const detail = el("div", "codex-limit-detail");
  detail.append(el("strong", null, `${formatRemainingPercent(input.remainingPercent)}% left`));
  if (reset !== null && reset > now) {
    detail.append(el("span", null, formatResetTime(reset, now)));
  }
  meta.append(detail);

  const progress = el("progress", "codex-limit-bar");
  progress.setAttribute("aria-label", input.ariaLabel);
  progress.setAttribute("max", "100");
  progress.setAttribute("value", String(input.remainingPercent));
  if (input.staleNoteId) progress.setAttribute("aria-describedby", input.staleNoteId);
  row.append(meta, progress);
  return row;
}

function buildLimitRow(label: string, window: CodexUsageWindow | null | undefined, now: Date) {
  if (!window) {
    const row = el("div", "codex-limit");
    const meta = el("div", "codex-limit-meta");
    meta.append(el("span", "codex-limit-name", label), el("span", "codex-limit-detail", "Unavailable"));
    row.append(meta);
    return { row, stale: false };
  }

  const resetsAtMs = window.resets_at == null ? null : window.resets_at * 1000;
  const resetElapsed = resetsAtMs !== null && resetsAtMs <= now.getTime();
  const ageMs = now.getTime() - window.observed_at_ms;
  const stale = resetElapsed || ageMs < 0 || ageMs > STALE_AFTER_MS;
  const row = buildQuotaRow({
    label,
    ariaLabel: `${label} remaining`,
    remainingPercent: 100 - window.used_percent,
    resetsAtMs,
    staleNoteId: stale ? "codex-limits-stale" : null,
  }, now);
  return { row, stale };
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
    root.hidden = !visible;
    body.replaceChildren();
    if (!visible) return;
    if (!limits?.five_hour && !limits?.weekly) {
      body.append(el("p", "codex-limit-note", "Usage limits unavailable"));
      return;
    }

    const now = new Date(Date.now());
    const fiveHour = buildLimitRow("5-hour limit", limits.five_hour, now);
    const weekly = buildLimitRow("Weekly limit", limits.weekly, now);
    body.append(fiveHour.row, weekly.row);
    if (fiveHour.stale || weekly.stale) {
      const note = el("p", "codex-limit-note", "Usage limits may be out of date");
      note.id = "codex-limits-stale";
      body.append(note);
    }
  };

  return { root, update };
}
