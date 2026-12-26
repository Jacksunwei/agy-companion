import { buildAntigravityGroupTiles } from "./antigravity_quota.ts";
import {
  buildCodexLimitTiles,
  buildOllamaLimitTiles,
  formatStaleDetail,
  localDayKey,
} from "./codex_limits.ts";
import { el } from "./dom.ts";
import { buildOpenCodeGoLimitTiles } from "./opencode_go.ts";
import { buildOpenRouterMonitorTiles } from "./openrouter_limits.ts";
import type { AppState } from "./types.ts";

function isIsoElapsed(raw: string | null | undefined, nowMs: number): boolean {
  if (!raw) return false;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) && ms <= nowMs;
}

function formatAntigravityRowLabel(displayName: string): string {
  return displayName
    .trim()
    .replace(/\s+models$/i, "")
    .replace(/\s+and\s+/i, " & ");
}

export function monitorLimitsSignature(state: AppState, nowMs = Date.now()): unknown {
  const snap = state.snapshot;
  const now = new Date(nowMs);
  const agy = snap?.antigravity_subscription ?? null;
  const agyResets = agy
    ? agy.groups.map((g) => g.buckets.map((b) => b.resets_at_ms !== null && b.resets_at_ms <= nowMs))
    : null;

  const ocgoSnap = snap?.opencode_go_usage ?? null;
  const ocgoEnabled =
    (state.openCodeGoConfigured === true && state.openCodeGoEnabled === true) ||
    (state.openCodeGoConfigured === undefined && ocgoSnap !== null);
  const ocgoUsage = ocgoEnabled ? (ocgoSnap?.usage ?? state.openCodeGoUsage ?? null) : null;
  const ocgoError = ocgoEnabled
    ? ((state.openCodeGoUsageError ?? (ocgoSnap?.last_failed ? "Usage unavailable" : null))?.trim() ||
      null)
    : null;
  const ocgoResets = ocgoUsage
    ? [
        isIsoElapsed(ocgoUsage.rolling?.resets_at, nowMs),
        isIsoElapsed(ocgoUsage.weekly?.resets_at, nowMs),
        isIsoElapsed(ocgoUsage.monthly?.resets_at, nowMs),
      ]
    : null;

  const codexEnabled =
    snap?.config.providers.codex.authenticated === true &&
    snap.config.providers.codex.enabled_models.length > 0;
  const codexLimits = codexEnabled ? (snap?.codex_usage_limits ?? null) : null;
  const codexResets = codexLimits
    ? [
        codexLimits.five_hour?.resets_at != null ? codexLimits.five_hour.resets_at * 1000 <= nowMs : null,
        codexLimits.weekly?.resets_at != null ? codexLimits.weekly.resets_at * 1000 <= nowMs : null,
      ]
    : null;

  const ollamaEnabled =
    snap?.config.providers.ollama.api_key_configured === true &&
    snap.config.providers.ollama.enabled_models.length > 0;
  const ollamaStatus = ollamaEnabled ? (snap?.ollama_balance ?? null) : null;
  const ollamaSnap = ollamaStatus?.snapshot ?? null;
  const ollamaError = ollamaStatus?.last_error?.trim() || null;
  const ollamaRefreshing = ollamaStatus?.refreshing === true;
  const ollamaResets = ollamaSnap
    ? [
        ollamaSnap.included ? isIsoElapsed(ollamaSnap.included.period_until, nowMs) : null,
        ollamaSnap.session ? isIsoElapsed(ollamaSnap.session.resets_at, nowMs) : null,
        ollamaSnap.weekly ? isIsoElapsed(ollamaSnap.weekly.resets_at, nowMs) : null,
      ]
    : null;

  const openrouterEnabled =
    snap?.config.providers.openrouter.api_key_configured === true &&
    snap.config.providers.openrouter.enabled_models.length > 0;
  const openrouterStatus = openrouterEnabled
    ? (snap?.openrouter_key_status ?? null)
    : null;
  const openrouterError = openrouterEnabled
    ? ((openrouterStatus?.last_error ?? "").trim() || null)
    : null;
  const openrouterSig = openrouterStatus
    ? { ...openrouterStatus, next_allowed_poll_at_ms: 0 }
    : null;

  // Exclude volatile poll timestamps (last_attempt_at_ms, next_allowed_poll_at_ms) so
  // background poll ticks never trigger unnecessary DOM rebuilds.
  return [
    agy,
    agyResets,
    ocgoEnabled,
    ocgoUsage,
    ocgoError,
    ocgoEnabled ? state.openCodeGoUsageLoading === true : false,
    ocgoResets,
    codexEnabled,
    codexLimits,
    codexResets,
    ollamaEnabled,
    ollamaSnap,
    ollamaError,
    ollamaRefreshing,
    ollamaResets,
    openrouterEnabled,
    openrouterSig,
    openrouterError,
    localDayKey(now),
  ];
}

function buildLimitRowStrip(
  label: string,
  isProvider: boolean,
  pills: HTMLElement[],
  note?: string | null,
  isSubrow = false,
): HTMLElement {
  const row = el("div", isSubrow ? "monitor-limit-row is-subrow" : "monitor-limit-row");
  const labelEl = el(
    "span",
    isProvider ? "monitor-limit-label is-provider" : "monitor-limit-label",
    label,
  );
  labelEl.title = label;
  const pillsWrap = el("div", "monitor-limit-pills");
  if (pills.length > 0) {
    pillsWrap.append(...pills);
  } else if (note) {
    pillsWrap.append(el("span", "monitor-limit-note", note));
  }
  row.append(labelEl, pillsWrap);
  return row;
}

export function buildMonitorLimitsCard(
  state: AppState,
  now = new Date(),
): HTMLElement | null {
  const snap = state.snapshot;
  const rows: HTMLElement[] = [];

  const agy = snap?.antigravity_subscription ?? null;
  if (agy && agy.groups.length > 0) {
    const agyRows: HTMLElement[] = [];
    for (const group of agy.groups) {
      const pills = buildAntigravityGroupTiles(group, now, true);
      if (pills.length > 0) {
        agyRows.push(
          buildLimitRowStrip(formatAntigravityRowLabel(group.display_name), false, pills, null, true),
        );
      }
    }
    if (agyRows.length > 0) {
      const groupWrap = el("div", "monitor-limit-group");
      const groupRows = el("div", "monitor-limit-group-rows");
      groupRows.append(...agyRows);
      groupWrap.append(el("div", "monitor-limit-group-hdr", "Antigravity"), groupRows);
      rows.push(groupWrap);
    }
  }

  if (
    snap?.config.providers.codex.authenticated === true &&
    snap.config.providers.codex.enabled_models.length > 0 &&
    snap.codex_usage_limits
  ) {
    const pills = buildCodexLimitTiles(snap.codex_usage_limits, now, true);
    if (pills.length > 0) {
      rows.push(buildLimitRowStrip("Codex", true, pills));
    }
  }

  if (
    snap?.config.providers.ollama.api_key_configured === true &&
    snap.config.providers.ollama.enabled_models.length > 0
  ) {
    const ollamaStatus = snap.ollama_balance ?? null;
    const ollamaSnap = ollamaStatus?.snapshot ?? null;
    const ollamaError = ollamaStatus?.last_error?.trim() || null;
    const staleDetail = ollamaError
      ? formatStaleDetail(ollamaStatus?.fetched_at_ms, ollamaError, now.getTime())
      : null;
    const pills = ollamaSnap
      ? buildOllamaLimitTiles(
          ollamaSnap,
          now,
          true,
          ollamaError ? { stale: true, staleDetail } : undefined,
        )
      : [];
    const note =
      pills.length > 0
        ? null
        : ollamaStatus?.refreshing
          ? "Loading\u2026"
          : (ollamaError ?? "Unavailable");
    rows.push(buildLimitRowStrip("Ollama", true, pills, note));
  }

  if (
    snap?.config.providers.openrouter.api_key_configured === true &&
    snap.config.providers.openrouter.enabled_models.length > 0
  ) {
    const openrouterStatus = snap.openrouter_key_status ?? null;
    const openrouterError = (openrouterStatus?.last_error ?? "").trim() || null;
    const pills = openrouterStatus
      ? buildOpenRouterMonitorTiles(openrouterStatus, openrouterError, now.getTime())
      : [];
    const note = pills.length > 0 ? null : (openrouterError ?? "Unavailable");
    rows.push(buildLimitRowStrip("OpenRouter", true, pills, note));
  }

  const ocgoSnap = snap?.opencode_go_usage ?? null;
  const ocgoRowVisible =
    (state.openCodeGoConfigured === true && state.openCodeGoEnabled === true) ||
    (state.openCodeGoConfigured === undefined && ocgoSnap !== null);
  if (ocgoRowVisible) {
    const ocgoUsage = ocgoSnap?.usage ?? state.openCodeGoUsage ?? null;
    const ocgoError =
      (state.openCodeGoUsageError ?? (ocgoSnap?.last_failed ? "Usage unavailable" : null))?.trim() ||
      null;
    const observedMs =
      ocgoSnap?.observed_at_utc != null ? ocgoSnap.observed_at_utc * 1_000 : null;
    const staleDetail = ocgoError
      ? formatStaleDetail(observedMs, ocgoError, now.getTime())
      : null;
    const pills = ocgoUsage
      ? buildOpenCodeGoLimitTiles(
          ocgoUsage,
          now,
          true,
          ocgoError ? { stale: true, staleDetail } : undefined,
        )
      : [];
    const note =
      pills.length > 0
        ? null
        : state.openCodeGoUsageLoading
          ? "Loading\u2026"
          : (ocgoError ?? "Unavailable");
    rows.push(buildLimitRowStrip("OpenCode Go", true, pills, note));
  }

  if (rows.length === 0) {
    return null;
  }

  const card = el("section", "card monitor-limits-card");
  const hdr = el("div", "sec-h");
  hdr.append(el("h2", "sec-t", "Usage limits"));
  const list = el("div", "monitor-limits-list");
  list.append(...rows);
  card.append(hdr, list);
  return card;
}
