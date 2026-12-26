import {
  attachFloatingPopoverEvents,
  createDeferredQuotaRenderer,
  formatStaleDetail,
} from "./codex_limits.ts";
import { el } from "./dom.ts";
import type { OpenRouterKeyStatusSnapshot } from "./types.ts";

type SpendToneClass = "" | "is-warn" | "is-danger" | "is-disabled" | "is-stale";

export interface OpenRouterLimitsView {
  root: HTMLElement;
  update: (
    visible: boolean,
    status: OpenRouterKeyStatusSnapshot | null | undefined,
    staleError?: string | null,
    nowMs?: number,
  ) => void;
  destroy: () => void;
}

function formatExactUsd(v: number): string {
  const n = Number.isFinite(v) ? Math.max(0, v) : 0;
  return `$${n.toFixed(2)}`;
}

function formatCapUsd(v: number): string {
  const n = Number.isFinite(v) ? Math.max(0, v) : 0;
  return Number.isInteger(n) ? `$${n}` : `$${n.toFixed(2)}`;
}

function formatLimitCadence(limitReset: string | null, hasLimit: boolean): string {
  const raw = (limitReset ?? "").trim();
  if (raw) {
    const label = raw.charAt(0).toUpperCase() + raw.slice(1).toLowerCase();
    return `${label} reset`;
  }
  return hasLimit ? "No reset" : "No key cap";
}

function formatCachedAge(fetchedAtMs: number, nowMs: number): string {
  if (!Number.isFinite(fetchedAtMs) || fetchedAtMs <= 0 || !Number.isFinite(nowMs)) {
    return "Cached";
  }
  const elapsedMs = Math.max(0, nowMs - fetchedAtMs);
  const mins = Math.floor(elapsedMs / 60_000);
  if (mins < 1) return "Cached <1m ago";
  if (mins < 60) return `Cached ${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `Cached ${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `Cached ${days}d ago`;
}

function buildPopoverNodes(
  title: string,
  badge: string,
  tone: SpendToneClass,
  lines: ReadonlyArray<string>,
): HTMLElement[] {
  const hdr = el("div", "quota-pop-hdr");
  hdr.append(
    el("span", null, title),
    el("span", tone ? `quota-pop-pct ${tone}` : "quota-pop-pct", badge),
  );
  const nodes: HTMLElement[] = [hdr];
  for (const line of lines) {
    if (line.trim().length > 0) {
      nodes.push(el("p", "quota-pop-detail", line));
    }
  }
  return nodes;
}

interface SpendTileSpec {
  label: string;
  value: string;
  subtext?: string | null;
  resetText?: string | null;
  fillPct?: number | null;
  tone: SpendToneClass;
  popoverTitle: string;
  popoverBadge: string;
  popoverLines: ReadonlyArray<string>;
}

function buildSpendTile(spec: SpendTileSpec): HTMLElement {
  const cls = spec.tone ? `codex-limit ${spec.tone}` : "codex-limit";
  const tile = el("div", cls);
  tile.setAttribute("tabindex", "0");

  if (spec.fillPct !== null && spec.fillPct !== undefined) {
    const safePct = Number.isFinite(spec.fillPct) ? spec.fillPct : 0;
    const clamped = Math.max(0, Math.min(100, safePct));
    tile.setAttribute("role", "progressbar");
    tile.setAttribute("aria-label", `${spec.label} remaining`);
    tile.setAttribute("aria-valuemin", "0");
    tile.setAttribute("aria-valuemax", "100");
    tile.setAttribute("aria-valuenow", String(Math.round(clamped)));
    const fill = el("div", "quota-fill");
    fill.style.width = `${clamped}%`;
    tile.append(fill);
  } else {
    tile.setAttribute("aria-label", `${spec.label} ${spec.value}`);
  }

  const top = el("div", "quota-top");
  top.append(
    el("span", "quota-label", spec.label),
    el("strong", "quota-pct num", spec.value),
  );
  tile.append(top);

  if (spec.subtext || spec.resetText) {
    const bot = el("div", "quota-bottom");
    if (spec.subtext) {
      bot.append(el("span", "quota-subtext", spec.subtext));
    }
    if (spec.resetText) {
      bot.append(el("span", "quota-reset", spec.resetText));
    }
    tile.append(bot);
  }

  attachFloatingPopoverEvents(tile, () =>
    buildPopoverNodes(
      spec.popoverTitle,
      spec.popoverBadge,
      spec.tone,
      spec.popoverLines,
    ),
  );
  return tile;
}

function buildMonitorSpendCell(spec: {
  label: string;
  value: string;
  ariaLabel: string;
  fillPct?: number | null;
  tone: SpendToneClass;
  stale?: boolean;
  staleDetail?: string | null;
  popoverTitle: string;
  popoverBadge: string;
  popoverLines: ReadonlyArray<string>;
}): HTMLElement {
  const clsParts = ["monitor-limit-cell"];
  if (spec.tone) clsParts.push(spec.tone);
  if (spec.stale && spec.tone !== "is-stale") clsParts.push("is-stale");
  const cell = el("div", clsParts.join(" "));
  cell.setAttribute("tabindex", "0");

  const top = el("div", "mlim-top");
  top.append(
    el("span", "mlim-label", spec.label),
    el("strong", "mlim-pct num", spec.value),
  );
  cell.append(top);

  if (spec.fillPct !== null && spec.fillPct !== undefined) {
    const safePct = Number.isFinite(spec.fillPct) ? spec.fillPct : 0;
    const clamped = Math.max(0, Math.min(100, safePct));
    cell.setAttribute("role", "progressbar");
    cell.setAttribute("aria-label", spec.ariaLabel);
    cell.setAttribute("aria-valuemin", "0");
    cell.setAttribute("aria-valuemax", "100");
    cell.setAttribute("aria-valuenow", String(Math.round(clamped)));
    const track = el("div", "mlim-track");
    const fill = el("div", "mlim-fill");
    fill.style.width = `${clamped}%`;
    track.append(fill);
    cell.append(track);
  } else {
    cell.setAttribute("aria-label", spec.ariaLabel);
  }

  attachFloatingPopoverEvents(cell, () => {
    const nodes = buildPopoverNodes(
      spec.popoverTitle,
      spec.popoverBadge,
      spec.tone,
      spec.popoverLines,
    );
    if (spec.stale && spec.staleDetail) {
      nodes.push(el("p", "quota-pop-note is-stale", spec.staleDetail));
    }
    return nodes;
  });
  return cell;
}

export function buildOpenRouterMonitorTiles(
  status: OpenRouterKeyStatusSnapshot,
  staleError?: string | null,
  nowMs = Date.now(),
): HTMLElement[] {
  if (!Number.isFinite(status.fetched_at_ms) || status.fetched_at_ms <= 0) {
    return [];
  }
  const effectiveError = (staleError ?? "").trim() || (status.last_error ?? "").trim() || null;
  const isStale = effectiveError !== null;
  const staleTone: SpendToneClass = isStale ? "is-stale" : "";
  const staleDetail = effectiveError
    ? formatStaleDetail(status.fetched_at_ms, effectiveError, nowMs)
    : null;
  const hasLimit = status.limit_usd !== null && Number.isFinite(status.limit_usd);
  const byokPolicyLine = status.include_byok_in_limit
    ? "include_byok_in_limit = true: BYOK inference counts toward Key Limit."
    : "include_byok_in_limit = false: BYOK spend is tracked separately from Key Limit.";

  if (hasLimit && status.limit_usd !== null) {
    const limitUsd = status.limit_usd;
    const effectiveRemaining =
      limitUsd <= 0
        ? 0
        : status.limit_remaining_usd !== null && Number.isFinite(status.limit_remaining_usd)
          ? Math.max(0, Math.min(limitUsd, status.limit_remaining_usd))
          : Math.max(0, Math.min(limitUsd, limitUsd - status.usage_usd));
    const remainingPct =
      limitUsd <= 0 ? 0 : Math.max(0, Math.min(100, (effectiveRemaining / limitUsd) * 100));
    const rounded = Math.round(remainingPct);

    let limitTone: SpendToneClass = staleTone;
    if (limitUsd <= 0 || remainingPct <= 0 || rounded <= 5) {
      limitTone = "is-danger";
    } else if (rounded <= 20) {
      limitTone = "is-warn";
    }

    const cadenceDesc = status.limit_reset
      ? `${status.limit_reset.toLowerCase()} reset`
      : "no reset cadence";

    return [
      buildMonitorSpendCell({
        label: "1d",
        value: formatExactUsd(status.usage_daily_usd),
        ariaLabel: `Today's OpenRouter spend ${formatExactUsd(status.usage_daily_usd)}`,
        fillPct: null,
        tone: staleTone,
        stale: isStale,
        staleDetail,
        popoverTitle: "Today's spend (UTC)",
        popoverBadge: formatExactUsd(status.usage_daily_usd),
        popoverLines: [
          status.byok_usage_daily_usd > 0
            ? `OpenRouter credits: ${formatExactUsd(status.usage_daily_usd)} \u00b7 BYOK: ${formatExactUsd(status.byok_usage_daily_usd)}`
            : "Direct OpenRouter credit spend since 00:00 UTC.",
          byokPolicyLine,
        ],
      }),
      buildMonitorSpendCell({
        label: "Cap",
        value: `${rounded}%`,
        ariaLabel: "OpenRouter key credit limit remaining",
        fillPct: remainingPct,
        tone: limitTone,
        stale: isStale,
        staleDetail,
        popoverTitle: "Key credit limit",
        popoverBadge: `${rounded}% left`,
        popoverLines: [
          `${formatExactUsd(effectiveRemaining)} remaining of ${formatCapUsd(limitUsd)} (${cadenceDesc}).`,
          byokPolicyLine,
        ],
      }),
    ];
  }

  return [
    buildMonitorSpendCell({
      label: "1d",
      value: formatExactUsd(status.usage_daily_usd),
      ariaLabel: `Today's OpenRouter spend ${formatExactUsd(status.usage_daily_usd)}`,
      fillPct: null,
      tone: staleTone,
      stale: isStale,
      staleDetail,
      popoverTitle: "Today's spend (UTC)",
      popoverBadge: formatExactUsd(status.usage_daily_usd),
      popoverLines: [
        "Key has no per-key credit cap (limit == null).",
        "Spend draws from account credit balance.",
      ],
    }),
    buildMonitorSpendCell({
      label: "7d",
      value: formatExactUsd(status.usage_weekly_usd),
      ariaLabel: `7-day OpenRouter spend ${formatExactUsd(status.usage_weekly_usd)}`,
      fillPct: null,
      tone: staleTone,
      stale: isStale,
      staleDetail,
      popoverTitle: "7-day spend",
      popoverBadge: formatExactUsd(status.usage_weekly_usd),
      popoverLines: ["OpenRouter weekly spend window (Mon 00:00 UTC)."],
    }),
    buildMonitorSpendCell({
      label: "30d",
      value: formatExactUsd(status.usage_monthly_usd),
      ariaLabel: `30-day OpenRouter spend ${formatExactUsd(status.usage_monthly_usd)}`,
      fillPct: null,
      tone: staleTone,
      stale: isStale,
      staleDetail,
      popoverTitle: "30-day spend",
      popoverBadge: formatExactUsd(status.usage_monthly_usd),
      popoverLines: [
        "OpenRouter monthly spend window (1st of month UTC).",
        "No progress bar shown when limit == null.",
      ],
    }),
  ];
}

export function createOpenRouterLimitsView(): OpenRouterLimitsView {
  const root = el("section", "divider codex-limits");
  const hdr = el("div", "sec-h");
  const heading = el("h4", "sec-t", "Spend & credit limit");
  heading.id = "openrouter-limits-title";
  const cadenceEl = el("span", "sec-right sec-count", "");
  hdr.append(heading, cadenceEl);
  root.setAttribute("aria-labelledby", heading.id);
  root.append(hdr);
  root.hidden = true;

  const body = el("div");
  root.append(body);

  const renderer = createDeferredQuotaRenderer<{
    status: OpenRouterKeyStatusSnapshot | null | undefined;
    effectiveError: string | null;
    cachedAge: string | null;
  }>({
    root,
    body,
    onClear: () => {
      cadenceEl.textContent = "";
      cadenceEl.hidden = true;
    },
    onRender: ({ status, effectiveError, cachedAge }) => {
      if (!status || !Number.isFinite(status.fetched_at_ms) || status.fetched_at_ms <= 0) {
        cadenceEl.textContent = "";
        cadenceEl.hidden = true;
        body.append(el("p", "codex-limit-note", effectiveError));
        return;
      }

      const isStale = effectiveError !== null;
      const staleTone: SpendToneClass = isStale ? "is-disabled" : "";
      const hasLimit = status.limit_usd !== null && Number.isFinite(status.limit_usd);

      cadenceEl.textContent = formatLimitCadence(status.limit_reset, hasLimit);
      cadenceEl.hidden = false;

      const byokPolicyLine = status.include_byok_in_limit
        ? "include_byok_in_limit = true: BYOK inference counts toward Key Limit."
        : "include_byok_in_limit = false: BYOK spend is tracked separately from Key Limit.";

      const grid = el("div", "quota-grid cols-3");

      if (hasLimit && status.limit_usd !== null) {
        const limitUsd = status.limit_usd;
        const effectiveRemaining =
          limitUsd <= 0
            ? 0
            : status.limit_remaining_usd !== null && Number.isFinite(status.limit_remaining_usd)
              ? Math.max(0, Math.min(limitUsd, status.limit_remaining_usd))
              : Math.max(0, Math.min(limitUsd, limitUsd - status.usage_usd));
        const remainingPct =
          limitUsd <= 0
            ? 0
            : Math.max(0, Math.min(100, (effectiveRemaining / limitUsd) * 100));
        const rounded = Math.round(remainingPct);

        let limitTone: SpendToneClass = staleTone;
        if (!isStale) {
          if (limitUsd <= 0 || remainingPct <= 0 || rounded <= 5) {
            limitTone = "is-danger";
          } else if (rounded <= 20) {
            limitTone = "is-warn";
          }
        }

        const daySub =
          status.byok_usage_daily_usd > 0
            ? `+${formatExactUsd(status.byok_usage_daily_usd)} BYOK`
            : cachedAge ?? "Key spend";
        const monthSub =
          status.byok_usage_monthly_usd > 0
            ? `+${formatExactUsd(status.byok_usage_monthly_usd)} BYOK`
            : cachedAge ?? "UTC month";

        const cadenceDesc = status.limit_reset
          ? `${status.limit_reset.toLowerCase()} reset`
          : "no reset cadence";

        grid.append(
          buildSpendTile({
            label: "Today",
            value: formatExactUsd(status.usage_daily_usd),
            subtext: daySub,
            fillPct: null,
            tone: staleTone,
            popoverTitle: "Today's spend (UTC)",
            popoverBadge: formatExactUsd(status.usage_daily_usd),
            popoverLines: [
              status.byok_usage_daily_usd > 0
                ? `OpenRouter credits: ${formatExactUsd(status.usage_daily_usd)} \u00b7 BYOK: ${formatExactUsd(status.byok_usage_daily_usd)}`
                : "Direct OpenRouter credit spend since 00:00 UTC.",
              byokPolicyLine,
            ],
          }),
          buildSpendTile({
            label: "This Month",
            value: formatExactUsd(status.usage_monthly_usd),
            subtext: monthSub,
            fillPct: null,
            tone: staleTone,
            popoverTitle: "Monthly spend (UTC)",
            popoverBadge: formatExactUsd(status.usage_monthly_usd),
            popoverLines: [
              status.byok_usage_monthly_usd > 0
                ? `OpenRouter credits: ${formatExactUsd(status.usage_monthly_usd)} \u00b7 BYOK: ${formatExactUsd(status.byok_usage_monthly_usd)}`
                : `7-day rolling spend: ${formatExactUsd(status.usage_weekly_usd)}.`,
              byokPolicyLine,
            ],
          }),
          buildSpendTile({
            label: "Key Limit",
            value: formatExactUsd(effectiveRemaining),
            subtext: `left of ${formatCapUsd(limitUsd)}`,
            resetText: `${rounded}% left`,
            fillPct: remainingPct,
            tone: limitTone,
            popoverTitle: "Key credit limit",
            popoverBadge: `${rounded}% left`,
            popoverLines: [
              `${formatExactUsd(effectiveRemaining)} remaining of ${formatCapUsd(limitUsd)} (${cadenceDesc}).`,
              byokPolicyLine,
            ],
          }),
        );
      } else {
        const daySub =
          status.byok_usage_daily_usd > 0
            ? `+${formatExactUsd(status.byok_usage_daily_usd)} BYOK`
            : cachedAge ?? "No key cap";
        const weekSub =
          status.byok_usage_weekly_usd > 0
            ? `+${formatExactUsd(status.byok_usage_weekly_usd)} BYOK`
            : cachedAge ?? "Mon\u2013Sun UTC";
        const monthSub =
          status.byok_usage_monthly_usd > 0
            ? `+${formatExactUsd(status.byok_usage_monthly_usd)} BYOK`
            : cachedAge ?? "Unlimited key";

        grid.append(
          buildSpendTile({
            label: "Today",
            value: formatExactUsd(status.usage_daily_usd),
            subtext: daySub,
            fillPct: null,
            tone: staleTone,
            popoverTitle: "Today's spend (UTC)",
            popoverBadge: formatExactUsd(status.usage_daily_usd),
            popoverLines: [
              "Key has no per-key credit cap (limit == null).",
              "Spend draws from account credit balance.",
            ],
          }),
          buildSpendTile({
            label: "7 Days",
            value: formatExactUsd(status.usage_weekly_usd),
            subtext: weekSub,
            fillPct: null,
            tone: staleTone,
            popoverTitle: "7-day spend",
            popoverBadge: formatExactUsd(status.usage_weekly_usd),
            popoverLines: ["OpenRouter weekly spend window (Mon 00:00 UTC)."],
          }),
          buildSpendTile({
            label: "30 Days",
            value: formatExactUsd(status.usage_monthly_usd),
            subtext: monthSub,
            fillPct: null,
            tone: staleTone,
            popoverTitle: "30-day spend",
            popoverBadge: formatExactUsd(status.usage_monthly_usd),
            popoverLines: [
              "OpenRouter monthly spend window (1st of month UTC).",
              "No progress bar shown when limit == null.",
            ],
          }),
        );
      }

      body.append(grid);

      if (effectiveError) {
        const noteText = cachedAge
          ? `${effectiveError} (${cachedAge})`
          : effectiveError;
        body.append(el("p", "codex-limit-note", noteText));
      }
    },
  });

  const update = (
    visible: boolean,
    status: OpenRouterKeyStatusSnapshot | null | undefined,
    staleError?: string | null,
    nowMs = Date.now(),
  ): void => {
    const effectiveError =
      (staleError ?? "").trim() || (status?.last_error ?? "").trim() || null;
    const shouldShow = visible && Boolean(status || effectiveError);
    const cachedAge =
      shouldShow && effectiveError !== null && status
        ? formatCachedAge(status.fetched_at_ms, nowMs)
        : null;
    const sig = shouldShow
      ? JSON.stringify([true, status ?? null, effectiveError, cachedAge])
      : "hidden";
    renderer.update(shouldShow, sig, { status, effectiveError, cachedAge });
  };

  return { root, update, destroy: renderer.destroy };
}
