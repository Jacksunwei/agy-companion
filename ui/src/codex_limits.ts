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

function buildLimitRow(label: string, window: CodexUsageWindow | null | undefined, now: Date) {
  const row = el("div", "codex-limit");
  const meta = el("div", "codex-limit-meta");
  meta.append(el("span", "codex-limit-name", label));
  row.append(meta);
  if (!window) {
    meta.append(el("span", "codex-limit-detail", "Unavailable"));
    return { row, stale: false };
  }

  const remaining = 100 - window.used_percent;
  const rounded = Math.round(remaining);
  const percent = rounded === 0 && remaining > 0 ? "<1" :
    rounded === 100 && window.used_percent > 0 ? ">99" : String(rounded);
  const reset = window.resets_at == null ? null : new Date(window.resets_at * 1000);
  const resetElapsed = reset !== null && reset <= now;
  const ageMs = now.getTime() - window.observed_at_ms;
  const stale = resetElapsed || ageMs < 0 || ageMs > STALE_AFTER_MS;
  const detail = el("div", "codex-limit-detail");
  detail.append(el("strong", null, `${percent}% left`));
  if (reset !== null && !resetElapsed) {
    detail.append(el("span", null, formatResetTime(reset, now)));
  }
  meta.append(detail);

  const progress = el("progress", "codex-limit-bar");
  progress.setAttribute("aria-label", `${label} remaining`);
  progress.setAttribute("max", "100");
  progress.setAttribute("value", String(remaining));
  if (stale) progress.setAttribute("aria-describedby", "codex-limits-stale");
  row.append(progress);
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
