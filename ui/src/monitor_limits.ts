import { buildAntigravityGroupTiles } from "./antigravity_quota.ts";
import {
  buildCodexLimitTiles,
  buildOllamaLimitTiles,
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

  const ocgoEnabled = state.openCodeGoConfigured === true && state.openCodeGoEnabled === true;
  const ocgoUsage = ocgoEnabled ? (state.openCodeGoUsage ?? null) : null;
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
  const ollamaSnap = ollamaEnabled ? (snap?.ollama_balance?.snapshot ?? null) : null;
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
    ? (state.openrouterKeyStatus ?? snap?.openrouter_key_status ?? null)
    : null;
  const openrouterError = openrouterEnabled
    ? ((state.openrouterKeyStaleError ?? openrouterStatus?.last_error ?? "").trim() || null)
    : null;

  return [
    agy,
    agyResets,
    ocgoEnabled,
    ocgoUsage,
    ocgoEnabled ? (state.openCodeGoUsageError ?? null) : null,
    ocgoEnabled ? state.openCodeGoUsageLoading === true : false,
    ocgoResets,
    codexEnabled,
    codexLimits,
    codexResets,
    ollamaEnabled,
    ollamaSnap,
    ollamaResets,
    openrouterEnabled,
    openrouterStatus,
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
    snap.config.providers.ollama.enabled_models.length > 0 &&
    snap.ollama_balance?.snapshot
  ) {
    const pills = buildOllamaLimitTiles(snap.ollama_balance.snapshot, now, true);
    if (pills.length > 0) {
      rows.push(buildLimitRowStrip("Ollama", true, pills));
    }
  }

  if (
    snap?.config.providers.openrouter.api_key_configured === true &&
    snap.config.providers.openrouter.enabled_models.length > 0
  ) {
    const openrouterStatus = state.openrouterKeyStatus ?? snap.openrouter_key_status ?? null;
    const openrouterError =
      (state.openrouterKeyStaleError ?? openrouterStatus?.last_error ?? "").trim() || null;
    const pills = openrouterStatus
      ? buildOpenRouterMonitorTiles(openrouterStatus, state.openrouterKeyStaleError)
      : [];
    if (pills.length > 0 || openrouterError) {
      rows.push(buildLimitRowStrip("OpenRouter", true, pills, openrouterError));
    }
  }

  if (state.openCodeGoConfigured === true && state.openCodeGoEnabled === true) {
    const ocgoUsage = state.openCodeGoUsage ?? null;
    const pills = ocgoUsage ? buildOpenCodeGoLimitTiles(ocgoUsage, now, true) : [];
    const note =
      state.openCodeGoUsageError ??
      (pills.length > 0
        ? null
        : state.openCodeGoUsageLoading
          ? "Loading\u2026"
          : "Unavailable");
    if (pills.length > 0 || note) {
      rows.push(buildLimitRowStrip("OpenCode Go", true, pills, note));
    }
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
