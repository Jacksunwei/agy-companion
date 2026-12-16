import { buildAntigravityGroupGrid } from "./antigravity_quota.ts";
import {
  buildCodexLimitTiles,
  buildOllamaLimitTiles,
  localDayKey,
} from "./codex_limits.ts";
import { el } from "./dom.ts";
import { buildOpenCodeGoLimitTiles } from "./opencode_go.ts";
import type { AppState } from "./types.ts";

function isIsoElapsed(raw: string | null | undefined, nowMs: number): boolean {
  if (!raw) return false;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) && ms <= nowMs;
}

export function monitorLimitsSignature(state: AppState, nowMs = Date.now()): unknown {
  const snap = state.snapshot;
  const now = new Date(nowMs);
  const agy = snap?.antigravity_subscription ?? null;
  const agyResets = agy
    ? agy.groups.map((g) => g.buckets.map((b) => b.resets_at_ms !== null && b.resets_at_ms <= nowMs))
    : null;

  const ocgoConfigured = state.openCodeGoConfigured === true;
  const ocgoUsage = ocgoConfigured ? (state.openCodeGoUsage ?? null) : null;
  const ocgoResets = ocgoUsage
    ? [
        isIsoElapsed(ocgoUsage.rolling?.resets_at, nowMs),
        isIsoElapsed(ocgoUsage.weekly?.resets_at, nowMs),
        isIsoElapsed(ocgoUsage.monthly?.resets_at, nowMs),
      ]
    : null;

  const codexAuthed = snap?.config.providers.codex.authenticated === true;
  const codexLimits = codexAuthed ? (snap?.codex_usage_limits ?? null) : null;
  const codexResets = codexLimits
    ? [
        codexLimits.five_hour?.resets_at != null ? codexLimits.five_hour.resets_at * 1000 <= nowMs : null,
        codexLimits.weekly?.resets_at != null ? codexLimits.weekly.resets_at * 1000 <= nowMs : null,
      ]
    : null;

  const ollamaConfigured = snap?.config.providers.ollama.api_key_configured === true;
  const ollamaSnap = ollamaConfigured ? (snap?.ollama_balance?.snapshot ?? null) : null;
  const ollamaResets = ollamaSnap
    ? [
        ollamaSnap.included ? isIsoElapsed(ollamaSnap.included.period_until, nowMs) : null,
        ollamaSnap.session ? isIsoElapsed(ollamaSnap.session.resets_at, nowMs) : null,
        ollamaSnap.weekly ? isIsoElapsed(ollamaSnap.weekly.resets_at, nowMs) : null,
      ]
    : null;

  return [
    agy,
    agyResets,
    ocgoConfigured,
    ocgoUsage,
    ocgoConfigured ? (state.openCodeGoUsageError ?? null) : null,
    ocgoConfigured ? state.openCodeGoUsageLoading === true : false,
    ocgoResets,
    codexAuthed,
    codexLimits,
    codexResets,
    ollamaConfigured,
    ollamaSnap,
    ollamaResets,
    localDayKey(now),
  ];
}

function buildSectionHeader(
  badgeText: string,
  builtin: boolean,
  subtitle?: string,
): HTMLElement {
  const row = el("div", "sec-h");
  const left = el("span", "bk-name");
  left.append(el("span", builtin ? "tag" : "tag tag-brand", badgeText));
  if (subtitle) {
    left.append(el("span", "bk-name-text", subtitle));
  }
  row.append(left);
  return row;
}

export function buildMonitorLimitsCard(
  state: AppState,
  now = new Date(),
): HTMLElement | null {
  const snap = state.snapshot;
  const sections: HTMLElement[] = [];

  const appendSection = (header: HTMLElement, content: HTMLElement): void => {
    const sec = el("section", sections.length === 0 ? "monitor-limit-group" : "divider monitor-limit-group");
    sec.append(header, content);
    sections.push(sec);
  };

  const agy = snap?.antigravity_subscription ?? null;
  if (agy && agy.groups.length > 0) {
    for (const group of agy.groups) {
      appendSection(
        buildSectionHeader("Antigravity", true, group.display_name),
        buildAntigravityGroupGrid(group, now),
      );
    }
  }

  if (state.openCodeGoConfigured === true) {
    const ocgoUsage = state.openCodeGoUsage ?? null;
    const tiles = ocgoUsage ? buildOpenCodeGoLimitTiles(ocgoUsage, now) : [];
    const body = el("div");
    if (tiles.length > 0) {
      const grid = el("div", tiles.length >= 3 ? "quota-grid cols-3" : "quota-grid");
      grid.append(...tiles);
      body.append(grid);
    }
    const note =
      state.openCodeGoUsageError ??
      (tiles.length > 0
        ? null
        : state.openCodeGoUsageLoading
          ? "Loading usage limits\u2026"
          : "Usage limits unavailable");
    if (note) {
      body.append(el("p", "codex-limit-note", note));
    }
    appendSection(buildSectionHeader("OpenCode Go", false), body);
  }

  if (snap?.config.providers.codex.authenticated === true && snap.codex_usage_limits) {
    const tiles = buildCodexLimitTiles(snap.codex_usage_limits, now);
    if (tiles.length > 0) {
      const grid = el("div", "quota-grid");
      grid.append(...tiles);
      appendSection(buildSectionHeader("Codex", false), grid);
    }
  }

  if (snap?.config.providers.ollama.api_key_configured === true && snap.ollama_balance?.snapshot) {
    const tiles = buildOllamaLimitTiles(snap.ollama_balance.snapshot, now);
    if (tiles.length > 0) {
      const grid = el("div", "quota-grid");
      grid.append(...tiles);
      appendSection(buildSectionHeader("Ollama", false), grid);
    }
  }

  if (sections.length === 0) {
    return null;
  }

  const card = el("section", "card monitor-limits-card");
  const hdr = el("div", "sec-h");
  hdr.append(el("h2", "sec-t", "Usage limits"));
  card.append(hdr, ...sections);
  return card;
}
