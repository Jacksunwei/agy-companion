import {
  buildQuotaRow,
  createDeferredQuotaRenderer,
  localDayKey,
} from "./codex_limits.ts";
import { el } from "./dom.ts";
import type { AntigravityQuotaWindow, AntigravitySubscription } from "./types.ts";

const WINDOW_LABELS: Record<AntigravityQuotaWindow, string> = {
  "5h": "5-hour limit",
  weekly: "Weekly limit",
};

export function formatAntigravityStatusBadge(sub: AntigravitySubscription): string {
  return sub.email ? `${sub.tier_name} \u00b7 ${sub.email}` : sub.tier_name;
}

export function createAntigravityCard() {
  const root = el("section", "card prov-card");
  root.setAttribute("data-provider", "antigravity");
  root.hidden = true;

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  const statusTag = el("span", "tag tag-ok");
  const statusText = el("span");
  statusTag.append(el("span", "sdot ok"), statusText);
  provId.append(el("h3", "prov-title", "Antigravity"), statusTag);
  hdr.append(provId);
  const body = el("div");
  root.append(hdr, body);

  const renderer = createDeferredQuotaRenderer<{
    sub: AntigravitySubscription;
    now: Date;
  }>({
    root,
    body,
    onRender: ({ sub, now }) => {
      const badge = formatAntigravityStatusBadge(sub);
      statusText.textContent = badge;
      statusTag.title = badge;

      for (const group of sub.groups) {
        const section = el("section", "divider");
        section.append(el("h4", "sec-t", group.display_name));
        const grid = el("div", "quota-grid");
        const weeklyExhausted = group.buckets.some(
          (b) => b.window === "weekly" && b.remaining_fraction <= 0,
        );
        for (const bucket of group.buckets) {
          const label = WINDOW_LABELS[bucket.window];
          const cappedByWeekly = bucket.window === "5h" && weeklyExhausted;
          grid.append(
            buildQuotaRow(
              {
                label,
                ariaLabel: `${group.display_name} ${label} remaining`,
                remainingPercent: cappedByWeekly ? 0 : bucket.remaining_fraction * 100,
                resetsAtMs: bucket.resets_at_ms,
                disabled: cappedByWeekly
                  ? bucket.disabled || bucket.remaining_fraction > 0
                  : bucket.disabled,
              },
              now,
            ),
          );
        }
        section.append(grid);
        body.append(section);
      }
    },
  });

  const update = (sub: AntigravitySubscription | null | undefined) => {
    if (!sub) {
      renderer.update(false, "hidden", undefined as never);
      return;
    }
    const nowMs = Date.now();
    const now = new Date(nowMs);
    const resetFlags = sub.groups.map((g) =>
      g.buckets.map((b) => b.resets_at_ms !== null && b.resets_at_ms <= nowMs),
    );
    const sig = JSON.stringify([true, sub, resetFlags, localDayKey(now)]);
    renderer.update(true, sig, { sub, now });
  };

  return { root, update, destroy: renderer.destroy };
}
