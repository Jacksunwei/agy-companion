import { createDeferredQuotaRenderer } from "./codex_limits.ts";
import { el } from "./dom.ts";
import type {
  DeepSeekBalanceSnapshot,
  DeepSeekBalanceStatus,
  DeepSeekCurrencyBalance,
} from "./types.ts";

export interface DeepSeekMasterQuotaItem {
  label: string;
  pct: null;
  valText: string;
  toneOverride?: "" | "is-danger";
  tooltipTitle: string;
}

export interface DeepSeekBalanceView {
  root: HTMLElement;
  update: (
    visible: boolean,
    status: DeepSeekBalanceStatus | null | undefined,
    endpointId: string,
    nowMs?: number,
  ) => void;
  destroy: () => void;
}

export function formatDeepSeekCurrency(currency: string, amount: number): string {
  const n = Number.isFinite(amount) ? Math.max(0, amount) : 0;
  const code = currency.trim().toUpperCase();
  if (code === "USD") return `$${n.toFixed(2)}`;
  if (code === "CNY" || code === "RMB") return `\u00a5${n.toFixed(2)}`;
  return code ? `${code} ${n.toFixed(2)}` : n.toFixed(2);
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

function isBalanceDepleted(snap: DeepSeekBalanceSnapshot): boolean {
  return (
    !snap.is_available ||
    snap.balance_infos.length === 0 ||
    snap.balance_infos.every((b) => b.total_balance <= 0)
  );
}

export function buildDeepSeekMasterQuotaItems(
  status: DeepSeekBalanceStatus | null | undefined,
  endpointId: string,
): DeepSeekMasterQuotaItem[] {
  const snap = status?.snapshot ?? null;
  if (!snap || snap.endpoint_id !== endpointId || snap.balance_infos.length === 0) {
    return [];
  }
  const depleted = isBalanceDepleted(snap);
  const infos = snap.balance_infos.slice(0, 2);
  return infos.map((info, idx) => {
    const code = info.currency.trim().toUpperCase();
    const total = formatDeepSeekCurrency(code, info.total_balance);
    const toppedUp = formatDeepSeekCurrency(code, info.topped_up_balance);
    const granted = formatDeepSeekCurrency(code, info.granted_balance);
    const tooltipParts = [
      `DeepSeek balance (${code || "credit"})`,
      `Topped up ${toppedUp}`,
      `Granted ${granted}`,
    ];
    if (!snap.is_available) {
      tooltipParts.push("Balance unavailable");
    }
    return {
      label: idx === 0 ? "Balance" : code || "Balance",
      pct: null,
      valText: total,
      toneOverride: depleted ? "is-danger" : "",
      tooltipTitle: tooltipParts.join(" \u00b7 "),
    };
  });
}

function buildBalanceTile(
  label: string,
  value: string,
  tone: "" | "is-danger" | "is-disabled",
): HTMLElement {
  const tile = el("div", tone ? `codex-limit ${tone}` : "codex-limit");
  tile.setAttribute("aria-label", `${label} ${value}`);
  const top = el("div", "quota-top");
  top.append(
    el("span", "quota-label", label),
    el("strong", "quota-pct num", value),
  );
  tile.append(top);
  return tile;
}

function buildCurrencyGrid(
  info: DeepSeekCurrencyBalance,
  showCurrencySuffix: boolean,
  tone: "" | "is-danger" | "is-disabled",
): HTMLElement {
  const code = info.currency.trim().toUpperCase();
  const suffix = showCurrencySuffix && code ? ` (${code})` : "";
  const grid = el("div", "quota-grid cols-3 ds-balance-grid");
  grid.append(
    buildBalanceTile(`Total${suffix}`, formatDeepSeekCurrency(code, info.total_balance), tone),
    buildBalanceTile("Topped up", formatDeepSeekCurrency(code, info.topped_up_balance), tone),
    buildBalanceTile("Granted", formatDeepSeekCurrency(code, info.granted_balance), tone),
  );
  return grid;
}

export function createDeepSeekBalanceView(): DeepSeekBalanceView {
  const root = el("section", "divider codex-limits");
  root.setAttribute("data-deepseek-balance", "true");
  const hdr = el("div", "sec-h");
  const heading = el("h4", "sec-t", "Balance");
  heading.id = "deepseek-balance-title";
  const rightMetaEl = el("span", "sec-right sec-count", "");
  hdr.append(heading, rightMetaEl);
  root.setAttribute("aria-labelledby", heading.id);
  root.append(hdr);
  root.hidden = true;

  const body = el("div");
  root.append(body);

  const renderer = createDeferredQuotaRenderer<{
    snap: DeepSeekBalanceSnapshot | null;
    effectiveError: string | null;
    cachedAge: string | null;
  }>({
    root,
    body,
    onClear: () => {
      rightMetaEl.textContent = "";
      rightMetaEl.hidden = true;
    },
    onRender: ({ snap, effectiveError, cachedAge }) => {
      if (!snap || snap.balance_infos.length === 0) {
        rightMetaEl.textContent = "";
        rightMetaEl.hidden = true;
        if (effectiveError) {
          body.append(el("p", "codex-limit-note", effectiveError));
        }
        return;
      }

      const infos = snap.balance_infos.slice(0, 2);
      const depleted = isBalanceDepleted(snap);
      const isStale = effectiveError !== null;
      const tone: "" | "is-danger" | "is-disabled" = depleted
        ? "is-danger"
        : isStale
          ? "is-disabled"
          : "";

      const codes = infos.map((b) => b.currency.trim().toUpperCase()).filter(Boolean);
      rightMetaEl.textContent = !snap.is_available
        ? "Unavailable"
        : codes.join(" \u00b7 ");
      rightMetaEl.hidden = rightMetaEl.textContent.length === 0;

      const multiCurrency = infos.length > 1;
      for (const info of infos) {
        body.append(buildCurrencyGrid(info, multiCurrency, tone));
      }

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
    status: DeepSeekBalanceStatus | null | undefined,
    endpointId: string,
    nowMs = Date.now(),
  ): void => {
    const rawSnap = status?.snapshot ?? null;
    const snap = rawSnap && rawSnap.endpoint_id === endpointId ? rawSnap : null;
    const effectiveError = (status?.last_error ?? "").trim() || null;
    const shouldShow = visible && Boolean((snap && snap.balance_infos.length > 0) || effectiveError);
    const cachedAge =
      shouldShow && effectiveError !== null && snap
        ? formatCachedAge(snap.fetched_at_ms, nowMs)
        : null;
    const sig = shouldShow
      ? JSON.stringify([true, snap, effectiveError, cachedAge])
      : "hidden";
    renderer.update(shouldShow, sig, { snap, effectiveError, cachedAge });
  };

  return { root, update, destroy: renderer.destroy };
}
