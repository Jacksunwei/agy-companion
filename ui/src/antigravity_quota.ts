import {
  buildQuotaRow,
  createDeferredQuotaRenderer,
  localDayKey,
} from "./codex_limits.ts";
import { el } from "./dom.ts";
import type {
  AntigravityQuotaGroup,
  AntigravityQuotaWindow,
  AntigravitySubscription,
  AntigravitySubscriptionState,
} from "./types.ts";

const WINDOW_LABELS: Record<AntigravityQuotaWindow, string> = {
  "5h": "5-hour limit",
  weekly: "Weekly limit",
};

const WINDOW_SHORT_LABELS: Record<AntigravityQuotaWindow, string> = {
  "5h": "5h",
  weekly: "Wk",
};

export function buildAntigravityGroupTiles(
  group: AntigravityQuotaGroup,
  now: Date,
  compact = false,
): HTMLElement[] {
  const weeklyExhausted = group.buckets.some(
    (b) => b.window === "weekly" && b.remaining_fraction <= 0,
  );
  return group.buckets.map((bucket) => {
    const label = WINDOW_LABELS[bucket.window];
    const cappedByWeekly = bucket.window === "5h" && weeklyExhausted;
    return buildQuotaRow(
      {
        label,
        shortLabel: compact ? WINDOW_SHORT_LABELS[bucket.window] : undefined,
        compact,
        ariaLabel: `${group.display_name} ${label} remaining`,
        remainingPercent: cappedByWeekly ? 0 : bucket.remaining_fraction * 100,
        resetsAtMs: bucket.resets_at_ms,
        disabled: cappedByWeekly
          ? bucket.disabled || bucket.remaining_fraction > 0
          : bucket.disabled,
      },
      now,
    );
  });
}

export function buildAntigravityGroupGrid(group: AntigravityQuotaGroup, now: Date): HTMLElement {
  const grid = el("div", "quota-grid");
  grid.append(...buildAntigravityGroupTiles(group, now, false));
  return grid;
}

export function formatAntigravityStatusBadge(sub: AntigravitySubscription): string {
  return sub.email ? `${sub.tier_name} \u00b7 ${sub.email}` : sub.tier_name;
}

type AntigravityRenderArgs =
  | { kind: "ready"; sub: AntigravitySubscription; now: Date }
  | { kind: "loading" }
  | { kind: "unavailable" };

export function createAntigravityCard() {
  const root = el("section", "card prov-card");
  root.setAttribute("data-provider", "antigravity");
  root.hidden = true;

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  const statusTag = el("span", "tag codex-status-tag");
  const statusDot = el("span", "sdot ok");
  statusDot.hidden = true;
  const statusText = el("span", "codex-status-text");
  statusTag.append(statusDot, statusText);
  provId.append(el("h3", "prov-title", "Antigravity"), statusTag);
  hdr.append(provId);
  const body = el("div");
  root.append(hdr, body);

  const renderer = createDeferredQuotaRenderer<AntigravityRenderArgs>({
    root,
    body,
    onClear: () => {
      statusTag.className = "tag codex-status-tag";
      statusDot.hidden = true;
      statusText.textContent = "";
      statusTag.removeAttribute("title");
    },
    onRender: (args) => {
      if (args.kind !== "ready") {
        statusTag.className = "tag codex-status-tag";
        statusDot.hidden = true;
        statusText.textContent =
          args.kind === "loading" ? "Loading\u2026" : "Unavailable";
        statusTag.removeAttribute("title");
        body.append(
          el(
            "p",
            "codex-limit-note",
            args.kind === "loading"
              ? "Loading usage limits\u2026"
              : "Usage limits unavailable",
          ),
        );
        return;
      }

      const { sub, now } = args;
      const badge = formatAntigravityStatusBadge(sub);
      statusTag.className = "tag tag-ok codex-status-tag";
      statusDot.hidden = false;
      statusText.textContent = badge;
      statusTag.title = badge;

      for (const group of sub.groups) {
        const section = el("section", "divider");
        section.append(el("h4", "sec-t", group.display_name), buildAntigravityGroupGrid(group, now));
        body.append(section);
      }
    },
  });

  const update = (
    sub: AntigravitySubscription | null | undefined,
    subState?: AntigravitySubscriptionState | null,
  ) => {
    if (sub) {
      const nowMs = Date.now();
      const now = new Date(nowMs);
      const resetFlags = sub.groups.map((g) =>
        g.buckets.map((b) => b.resets_at_ms !== null && b.resets_at_ms <= nowMs),
      );
      const sig = JSON.stringify(["ready", sub, resetFlags, localDayKey(now)]);
      renderer.update(true, sig, { kind: "ready", sub, now });
      return;
    }
    if (subState === "loading") {
      renderer.update(true, "loading", { kind: "loading" });
      return;
    }
    if (subState === "unavailable") {
      renderer.update(true, "unavailable", { kind: "unavailable" });
      return;
    }
    renderer.update(false, "hidden", undefined as never);
  };

  return { root, update, destroy: renderer.destroy };
}
