import { formatAntigravityStatusBadge } from "./antigravity_quota.ts";
import {
  DEFAULT_ENABLED_CODEX_MODELS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
  DEFAULT_OLLAMA_LOCAL_CONFIG,
} from "./catalogs.ts";
import { MAX_CUSTOM_ENDPOINTS } from "./custom_endpoints_decoders.ts";
import {
  createIcon,
  el,
  formatAccountPlanSummary,
  svgEl,
} from "./dom.ts";
import {
  createProviderLogoSvg,
  type KnownProviderLogoId,
} from "./provider_logos.ts";
import { isWriteInFlight } from "./state.ts";
import type {
  AntigravityQuotaGroup,
  AppState,
  CodexUsageLimits,
  OllamaBalanceSnapshot,
  OpenCodeGoUsage,
  OpenRouterKeyStatusSnapshot,
  RedactedCustomEndpointConfig,
} from "./types.ts";

export type SettingsDetailRoute =
  | { kind: "master" }
  | { kind: "gemini" }
  | { kind: "codex" }
  | { kind: "ollama" }
  | { kind: "openrouter" }
  | { kind: "opencode-go" }
  | { kind: "custom"; id: string }
  | { kind: "custom-add" }
  | { kind: "advanced" };

export interface SettingsMasterDeps {
  onNavigate: (route: SettingsDetailRoute) => void;
  onToggleAutoCheckUpdates: (enabled: boolean) => void;
}

export interface SettingsMasterController {
  root: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
}

interface QuotaMicroItem {
  label: string;
  pct: number | null;
  valText: string;
  toneOverride?: QuotaMicroTone;
  tooltipTitle?: string;
}

type QuotaMicroTone = "" | "is-warn" | "is-danger" | "is-disabled";

function quotaMicroTone(pct: number, disabled = false): QuotaMicroTone {
  if (disabled) return "is-disabled";
  const rounded = Math.round(pct);
  if (pct <= 0 || rounded <= 5) return "is-danger";
  if (rounded <= 20) return "is-warn";
  return "";
}

function formatPctText(pct: number): string {
  const rounded = Math.round(pct);
  if (rounded === 0 && pct > 0) return "<1%";
  if (rounded === 100 && pct < 100) return ">99%";
  return `${rounded}%`;
}

function formatExactUsd(v: number): string {
  const n = Number.isFinite(v) ? Math.max(0, v) : 0;
  return `$${n.toFixed(2)}`;
}

function formatCapUsd(v: number): string {
  const n = Number.isFinite(v) ? Math.max(0, v) : 0;
  return Number.isInteger(n) ? `$${n}` : `$${n.toFixed(2)}`;
}

function isLoopbackBaseUrl(raw: string): boolean {
  try {
    const host = new URL(raw).hostname.toLowerCase();
    return host === "127.0.0.1" || host === "localhost";
  } catch {
    return false;
  }
}

function createUtilityIcon(kind: "plan" | "updates" | "proxy" | "plus"): SVGElement {
  const svg = svgEl("svg", {
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    "stroke-width": 1.65,
    "stroke-linecap": "round",
    "stroke-linejoin": "round",
    "aria-hidden": "true",
    focusable: "false",
  });
  if (kind === "plan") {
    svg.append(
      svgEl("circle", { cx: 8, cy: 5.5, r: 2.5 }),
      svgEl("path", { d: "M3 13.2 C3.6 10.5 5.4 9.5 8 9.5 C10.6 9.5 12.4 10.5 13 13.2" }),
    );
  } else if (kind === "updates") {
    svg.append(
      svgEl("path", { d: "M13 8 A5 5 0 1 1 11.2 4.2" }),
      svgEl("path", { d: "M11.5 2 V4.6 H8.9" }),
    );
  } else if (kind === "proxy") {
    svg.append(
      svgEl("path", { d: "M3 5.5 H13 M10.5 3 L13 5.5 L10.5 8" }),
      svgEl("path", { d: "M13 10.5 H3 M5.5 8 L3 10.5 L5.5 13" }),
    );
  } else {
    svg.append(svgEl("path", { d: "M8 3.2 V12.8 M3.2 8 H12.8", "stroke-width": 1.9 }));
  }
  return svg;
}

function buildQuotaMicroRow(items: ReadonlyArray<QuotaMicroItem>, groupLabel?: string): HTMLElement {
  const row = el("div", "l1-quota-row");
  if (groupLabel) {
    row.append(el("span", "l1-quota-grp", groupLabel));
  }
  for (const item of items) {
    const tone =
      item.toneOverride ??
      (item.pct !== null ? quotaMicroTone(item.pct) : "");
    const cell = el("span", tone ? `l1-q-item ${tone}` : "l1-q-item");
    if (item.tooltipTitle) {
      cell.title = item.tooltipTitle;
    }
    cell.append(el("span", "l1-q-lbl", item.label));
    if (item.pct !== null) {
      const clamped = Math.max(0, Math.min(100, item.pct));
      const track = el("span", "l1-q-track");
      const fill = el("span", "l1-q-fill");
      fill.style.width = `${clamped}%`;
      track.append(fill);
      cell.append(track);
    }
    cell.append(el("span", "l1-q-val num", item.valText));
    row.append(cell);
  }
  return row;
}

function shortAntigravityGroupLabel(displayName: string): string {
  const lower = displayName.toLowerCase();
  if (lower.includes("gemini")) return "Gemini";
  if (lower.includes("claude") && lower.includes("gpt")) return "Claude & GPT";
  if (lower.includes("claude")) return "Claude";
  return displayName;
}

function formatResetTooltip(resetsAtMs: number | null, now: Date): string | null {
  if (resetsAtMs === null || !Number.isFinite(resetsAtMs) || resetsAtMs <= 0) return null;
  const reset = new Date(resetsAtMs);
  if (Number.isNaN(reset.getTime())) return null;
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
  const nextWeek = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 7);
  const day =
    reset >= today && reset < tomorrow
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

function buildAntigravityQuotaRows(
  groups: ReadonlyArray<AntigravityQuotaGroup>,
  now: Date,
): HTMLElement[] {
  const rows: HTMLElement[] = [];
  for (const group of groups) {
    const weeklyExhausted = group.buckets.some(
      (b) => b.window === "weekly" && b.remaining_fraction <= 0,
    );
    const items: QuotaMicroItem[] = group.buckets.map((bucket) => {
      const capped = bucket.window === "5h" && weeklyExhausted;
      const pct = capped ? 0 : Math.max(0, Math.min(100, bucket.remaining_fraction * 100));
      const disabled = capped ? bucket.disabled || bucket.remaining_fraction > 0 : bucket.disabled;
      const windowName = bucket.window === "5h" ? "5-hour limit" : "Weekly limit";
      const pctText = formatPctText(pct);
      const resetText = formatResetTooltip(bucket.resets_at_ms, now);
      const tooltipParts = [`${group.display_name} \u00b7 ${windowName}`, `${pctText} remaining`];
      if (resetText) tooltipParts.push(resetText);
      return {
        label: bucket.window === "5h" ? "5h" : "Wk",
        pct,
        valText: pctText,
        toneOverride: quotaMicroTone(pct, disabled),
        tooltipTitle: tooltipParts.join(" \u00b7 "),
      };
    });
    if (items.length > 0) {
      rows.push(buildQuotaMicroRow(items, shortAntigravityGroupLabel(group.display_name)));
    }
  }
  return rows;
}

function buildCodexQuotaItems(limits: CodexUsageLimits | null | undefined): QuotaMicroItem[] {
  if (!limits) return [];
  const items: QuotaMicroItem[] = [];
  const addWindow = (label: string, w: { used_percent: number } | null | undefined): void => {
    if (!w || !Number.isFinite(w.used_percent)) return;
    const remaining = Math.max(0, Math.min(100, 100 - w.used_percent));
    items.push({ label, pct: remaining, valText: formatPctText(remaining) });
  };
  addWindow("5h", limits.five_hour);
  addWindow("Wk", limits.weekly);
  return items;
}

function buildOllamaQuotaItems(snap: OllamaBalanceSnapshot | null | undefined): QuotaMicroItem[] {
  if (!snap) return [];
  const items: QuotaMicroItem[] = [];
  if (snap.included && snap.included.allowance_usd > 0) {
    const balance = Math.max(0, Math.min(snap.included.allowance_usd, snap.included.balance_usd));
    const pct = (balance / snap.included.allowance_usd) * 100;
    items.push({
      label: "Inc",
      pct,
      valText: `${formatExactUsd(balance)} / ${formatCapUsd(snap.included.allowance_usd)}`,
    });
  }
  if (snap.session && Number.isFinite(snap.session.remaining_percent)) {
    const pct = Math.max(0, Math.min(100, snap.session.remaining_percent));
    items.push({ label: "Ses", pct, valText: formatPctText(pct) });
  }
  if (snap.weekly && Number.isFinite(snap.weekly.remaining_percent)) {
    const pct = Math.max(0, Math.min(100, snap.weekly.remaining_percent));
    items.push({ label: "Wk", pct, valText: formatPctText(pct) });
  }
  return items.slice(0, 3);
}

function buildOpenRouterQuotaItems(
  status: OpenRouterKeyStatusSnapshot | null | undefined,
): QuotaMicroItem[] {
  if (!status || !Number.isFinite(status.fetched_at_ms) || status.fetched_at_ms <= 0) {
    return [];
  }
  if (status.limit_usd !== null && Number.isFinite(status.limit_usd)) {
    const limitUsd = status.limit_usd;
    const remaining =
      limitUsd <= 0
        ? 0
        : status.limit_remaining_usd !== null && Number.isFinite(status.limit_remaining_usd)
          ? Math.max(0, Math.min(limitUsd, status.limit_remaining_usd))
          : Math.max(0, Math.min(limitUsd, limitUsd - status.usage_usd));
    const pct = limitUsd <= 0 ? 0 : Math.max(0, Math.min(100, (remaining / limitUsd) * 100));
    return [
      {
        label: "Cap",
        pct,
        valText: `${formatExactUsd(remaining)} / ${formatCapUsd(limitUsd)}`,
      },
    ];
  }
  return [
    { label: "1d", pct: null, valText: formatExactUsd(status.usage_daily_usd) },
    { label: "30d", pct: null, valText: formatExactUsd(status.usage_monthly_usd) },
  ];
}

function buildOpenCodeGoQuotaItems(usage: OpenCodeGoUsage | null | undefined): QuotaMicroItem[] {
  if (!usage) return [];
  const items: QuotaMicroItem[] = [];
  const addWindow = (label: string, w: { percent: number } | null | undefined): void => {
    if (!w || !Number.isFinite(w.percent)) return;
    const remaining = Math.max(0, Math.min(100, 100 - w.percent));
    items.push({ label, pct: remaining, valText: formatPctText(remaining) });
  };
  addWindow("5h", usage.rolling);
  addWindow("Wk", usage.weekly);
  addWindow("Mo", usage.monthly);
  return items;
}

function formatModelCount(n: number): string {
  return `${n} ${n === 1 ? "model" : "models"}`;
}

interface ProviderMasterRow {
  button: HTMLButtonElement;
  metaEl: HTMLSpanElement;
  dotEl: HTMLSpanElement;
  metaTextEl: HTMLSpanElement;
  quotaStack: HTMLDivElement;
  lastQuotaSig: string;
}

function createProviderMasterRow(
  logoId: KnownProviderLogoId,
  title: string,
  rowKey: string,
  onClick: () => void,
): ProviderMasterRow {
  const button = el("button", "list-row");
  button.type = "button";
  button.dataset.settingsRow = rowKey;

  const ic = el("span", logoId === "antigravity" ? "row-icon ic-ag" : "row-icon ic-brand");
  ic.append(createProviderLogoSvg(logoId, { size: logoId === "antigravity" ? 26 : 15 }));

  const main = el("div", "row-main");
  const topLine = el("div", "row-top-line");
  topLine.append(el("span", "row-title", title));

  const metaEl = el("span", "row-status-meta is-muted");
  const dotEl = el("span", "sdot");
  const metaTextEl = el("span", null, "Not set");
  metaEl.append(dotEl, metaTextEl);
  topLine.append(metaEl);

  const quotaStack = el("div", "l1-quota-stack");
  quotaStack.hidden = true;
  main.append(topLine, quotaStack);

  const chev = createIcon("chev");
  chev.setAttribute("class", "row-chev");
  button.append(ic, main, chev);
  button.addEventListener("click", onClick);

  return { button, metaEl, dotEl, metaTextEl, quotaStack, lastQuotaSig: "" };
}

function updateRowMeta(
  row: ProviderMasterRow,
  tone: "ok" | "warn" | "muted",
  text: string,
  showDot = true,
): void {
  row.metaEl.className = tone === "muted" ? "row-status-meta is-muted" : "row-status-meta num";
  row.dotEl.hidden = !showDot;
  row.dotEl.className = tone === "ok" ? "sdot ok" : tone === "warn" ? "sdot warn" : "sdot";
  row.metaTextEl.textContent = text;
}

function updateRowQuotaItems(row: ProviderMasterRow, items: ReadonlyArray<QuotaMicroItem>): void {
  const sig = JSON.stringify(items);
  if (sig === row.lastQuotaSig) return;
  row.lastQuotaSig = sig;
  if (items.length === 0) {
    row.quotaStack.hidden = true;
    row.quotaStack.replaceChildren();
    row.button.classList.remove("has-quota");
    return;
  }
  row.quotaStack.replaceChildren(buildQuotaMicroRow(items));
  row.quotaStack.hidden = false;
  row.button.classList.add("has-quota");
}

export function createSettingsMasterView(deps: SettingsMasterDeps): SettingsMasterController {
  const root = el("div", "master-body");
  root.setAttribute("data-settings-view", "master");

  // 1. Antigravity Subscription (static read-only Level-1 summary card — no Level-2 drill-down)
  const agSec = el("section", "master-sec");
  agSec.hidden = true;
  agSec.append(el("h2", "sec-kicker", "Antigravity"));
  const agGroup = el("div", "list-group");
  const agCard = el("div", "list-row is-static");
  agCard.dataset.settingsRow = "antigravity";
  agCard.setAttribute("data-provider", "antigravity");
  const agIc = el("span", "row-icon ic-ag");
  agIc.append(createProviderLogoSvg("antigravity", { size: 26 }));
  const agMain = el("div", "row-main");
  const agTopLine = el("div", "row-top-line");
  agTopLine.append(el("span", "row-title", "Antigravity"));
  const agMetaEl = el("span", "row-status-meta row-status-meta-ag is-muted");
  agTopLine.append(agMetaEl);
  const agQuotaStack = el("div", "l1-quota-stack");
  agQuotaStack.hidden = true;
  const agNoteEl = el("div", "opt-sub ag-l1-note");
  agNoteEl.hidden = true;
  agMain.append(agTopLine, agQuotaStack, agNoteEl);
  agCard.append(agIc, agMain);
  agGroup.append(agCard);
  agSec.append(agGroup);

  // 2. Built-in Providers (5 rows)
  const provSec = el("section", "master-sec");
  provSec.append(el("h2", "sec-kicker", "Providers"));
  const provGroup = el("div", "list-group");

  const geminiRow = createProviderMasterRow("gemini", "Google AI Studio", "gemini", () => {
    deps.onNavigate({ kind: "gemini" });
  });
  const codexRow = createProviderMasterRow("codex", "OpenAI Codex", "codex", () => {
    deps.onNavigate({ kind: "codex" });
  });
  const ollamaRow = createProviderMasterRow("ollama", "Ollama", "ollama", () => {
    deps.onNavigate({ kind: "ollama" });
  });
  const openRouterRow = createProviderMasterRow("openrouter", "OpenRouter", "openrouter", () => {
    deps.onNavigate({ kind: "openrouter" });
  });
  const openCodeGoRow = createProviderMasterRow("opencode-go", "OpenCode Go", "opencode-go", () => {
    deps.onNavigate({ kind: "opencode-go" });
  });

  provGroup.append(
    geminiRow.button,
    codexRow.button,
    ollamaRow.button,
    openRouterRow.button,
    openCodeGoRow.button,
  );
  provSec.append(provGroup);

  // 3. Custom Endpoints (dynamic 0..=16 rows + "+ Add")
  const ceSec = el("section", "master-sec");
  const ceKickerRow = el("div", "sec-kicker-row");
  ceKickerRow.append(el("h2", "sec-kicker", "Custom Endpoints"));
  const ceCountEl = el("span", "sec-kicker-meta num", `0 / ${MAX_CUSTOM_ENDPOINTS}`);
  ceKickerRow.append(ceCountEl);
  ceSec.append(ceKickerRow);

  const ceGroup = el("div", "list-group");
  ceSec.append(ceGroup);

  const ceAddRow = el("button", "list-row is-add-row");
  ceAddRow.type = "button";
  ceAddRow.dataset.settingsRow = "custom-add";
  const ceAddIc = el("span", "row-icon ic-add");
  ceAddIc.append(createUtilityIcon("plus"));
  const ceAddMain = el("div", "row-main");
  ceAddMain.append(el("span", "row-title", "Add OpenAI-compatible endpoint"));
  const ceAddChev = createIcon("chev");
  ceAddChev.setAttribute("class", "row-chev");
  ceAddRow.append(ceAddIc, ceAddMain, ceAddChev);
  ceAddRow.addEventListener("click", () => {
    deps.onNavigate({ kind: "custom-add" });
  });

  // 4. General & Advanced
  const advSec = el("section", "master-sec");
  advSec.append(el("h2", "sec-kicker", "General & Advanced"));
  const advGroup = el("div", "list-group");

  const planRow = el("button", "list-row");
  planRow.type = "button";
  planRow.dataset.settingsRow = "advanced-plan";
  const planIc = el("span", "row-icon");
  planIc.append(createUtilityIcon("plan"));
  const planMain = el("div", "row-main");
  const planTop = el("div", "row-top-line");
  planTop.append(el("span", "row-title", "Antigravity plan"));
  const planValueEl = el("span", "row-value", "Auto-detect");
  planTop.append(planValueEl);
  planMain.append(planTop);
  const planChev = createIcon("chev");
  planChev.setAttribute("class", "row-chev");
  planRow.append(planIc, planMain, planChev);
  planRow.addEventListener("click", () => deps.onNavigate({ kind: "advanced" }));

  const updRow = el("div", "list-row is-static");
  updRow.dataset.settingsRow = "auto-check-updates";
  const updIc = el("span", "row-icon");
  updIc.append(createUtilityIcon("updates"));
  const updMain = el("div", "row-main");
  updMain.append(el("span", "row-title", "Auto-check for updates"));
  const updSwitch = el("button", "ui-switch is-ok");
  updSwitch.type = "button";
  updSwitch.setAttribute("role", "switch");
  updSwitch.setAttribute("aria-label", "Auto-check for updates");
  updSwitch.setAttribute("aria-checked", "true");
  const updThumb = el("span", "ui-switch-thumb");
  updThumb.setAttribute("aria-hidden", "true");
  updSwitch.append(updThumb);
  updSwitch.addEventListener("click", () => {
    if (updSwitch.disabled) return;
    const currentlyOn = updSwitch.getAttribute("aria-checked") === "true";
    deps.onToggleAutoCheckUpdates(!currentlyOn);
  });
  updRow.append(updIc, updMain, updSwitch);

  const proxyRow = el("button", "list-row");
  proxyRow.type = "button";
  proxyRow.dataset.settingsRow = "advanced-proxy";
  const proxyIc = el("span", "row-icon");
  proxyIc.append(createUtilityIcon("proxy"));
  const proxyMain = el("div", "row-main");
  const proxyTop = el("div", "row-top-line");
  proxyTop.append(el("span", "row-title", "Local proxy"));
  const proxyTagEl = el("span", "tag tag-ok", "Active");
  proxyTop.append(proxyTagEl);
  proxyMain.append(proxyTop);
  const proxyChev = createIcon("chev");
  proxyChev.setAttribute("class", "row-chev");
  proxyRow.append(proxyIc, proxyMain, proxyChev);
  proxyRow.addEventListener("click", () => deps.onNavigate({ kind: "advanced" }));

  advGroup.append(planRow, updRow, proxyRow);
  advSec.append(advGroup);

  root.append(agSec, provSec, ceSec, advSec);

  let lastAgQuotaSig = "";
  let lastCustomSig = "";

  const updateCustomRows = (
    endpoints: ReadonlyArray<RedactedCustomEndpointConfig>,
    canAdd: boolean,
  ): void => {
    ceCountEl.textContent = `${endpoints.length} / ${MAX_CUSTOM_ENDPOINTS}`;
    const sig = JSON.stringify([
      canAdd,
      endpoints.map((ep) => [
        ep.id,
        ep.name,
        ep.base_url,
        ep.preset ?? "",
        ep.enabled,
        ep.enabled_models.length,
      ]),
    ]);
    if (sig === lastCustomSig) return;
    lastCustomSig = sig;

    const nodes: HTMLElement[] = [];
    for (const ep of endpoints) {
      const row = el("button", "list-row");
      row.type = "button";
      row.dataset.settingsRow = `custom:${ep.id}`;

      const ic = el("span", "row-icon ic-brand");
      const customHint = `${ep.preset ?? ""} ${ep.name} ${ep.base_url}`.trim();
      ic.append(createProviderLogoSvg("custom", { size: 15, customHint }));

      const main = el("div", "row-main");
      const topLine = el("div", "row-top-line");
      topLine.append(el("span", "row-title", ep.name));

      const meta = el("span", ep.enabled ? "row-status-meta num" : "row-status-meta is-muted");
      meta.append(el("span", ep.enabled ? "sdot ok" : "sdot"));
      const loopTag = isLoopbackBaseUrl(ep.base_url) ? " \u00b7 Loopback" : "";
      const text = !ep.enabled
        ? "Disabled"
        : `${formatModelCount(ep.enabled_models.length)}${loopTag}`;
      meta.append(el("span", null, text));
      topLine.append(meta);
      main.append(topLine);

      const chev = createIcon("chev");
      chev.setAttribute("class", "row-chev");
      row.append(ic, main, chev);
      row.addEventListener("click", () => deps.onNavigate({ kind: "custom", id: ep.id }));
      nodes.push(row);
    }

    if (canAdd) {
      nodes.push(ceAddRow);
    }
    ceGroup.replaceChildren(...nodes);
  };

  const update = (state: AppState, writeBusy: boolean): void => {
    const snap = state.snapshot;
    const canCall = state.connected && !state.standalone;
    const sidecarHealthy =
      state.sidecarStatus !== "session_expired" &&
      state.sidecarStatus !== "disconnected";

    // 1. Antigravity (static Level-1 card)
    const agSub = snap?.antigravity_subscription ?? null;
    const agState = sidecarHealthy ? snap?.antigravity_subscription_state ?? null : null;
    if (agSub) {
      agSec.hidden = false;
      const badge = formatAntigravityStatusBadge(agSub);
      agMetaEl.className = "row-status-meta row-status-meta-ag num";
      agMetaEl.textContent = badge;
      agMetaEl.title = badge;
      agNoteEl.hidden = true;
      agNoteEl.textContent = "";
      const now = new Date();
      const dayKey = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
      const qSig = JSON.stringify([agSub.groups, dayKey]);
      if (qSig !== lastAgQuotaSig) {
        lastAgQuotaSig = qSig;
        const rows = buildAntigravityQuotaRows(agSub.groups, now);
        if (rows.length > 0) {
          agQuotaStack.replaceChildren(...rows);
          agQuotaStack.hidden = false;
          agCard.classList.add("has-quota");
        } else {
          agQuotaStack.hidden = true;
          agQuotaStack.replaceChildren();
          agCard.classList.remove("has-quota");
        }
      }
    } else if (agState === "loading" || agState === "unavailable") {
      agSec.hidden = false;
      agMetaEl.className = "row-status-meta row-status-meta-ag is-muted";
      agMetaEl.textContent = agState === "loading" ? "Loading\u2026" : "Unavailable";
      agMetaEl.removeAttribute("title");
      agNoteEl.textContent =
        agState === "loading" ? "Loading usage limits\u2026" : "Usage limits unavailable";
      agNoteEl.hidden = false;
      if (lastAgQuotaSig !== "none") {
        lastAgQuotaSig = "none";
        agQuotaStack.hidden = true;
        agQuotaStack.replaceChildren();
        agCard.classList.remove("has-quota");
      }
    } else {
      agSec.hidden = true;
    }

    // 2a. Google AI Studio (clean single-line, zero placeholder bars)
    const gemini = snap?.config.providers.gemini;
    const geminiConfigured = gemini?.api_key_configured === true;
    const geminiCount = (gemini?.enabled_models ?? DEFAULT_ENABLED_MODELS).length;
    updateRowMeta(
      geminiRow,
      geminiConfigured ? "ok" : "muted",
      geminiConfigured ? formatModelCount(geminiCount) : "Not set",
    );

    // 2b. OpenAI Codex
    const codex = snap?.config.providers.codex;
    const codexAuth = codex?.authenticated === true;
    const codexPending =
      snap?.codex_login_pending === true ||
      (!codexAuth && state.codexAuthorizeUrl !== null);
    const codexCount = (codex?.enabled_models ?? DEFAULT_ENABLED_CODEX_MODELS).length;
    if (codexPending) {
      updateRowMeta(codexRow, "warn", "Signing in\u2026");
      updateRowQuotaItems(codexRow, []);
    } else if (codexAuth) {
      const rawPlan = (codex?.plan_type ?? "").trim();
      const planLabel = rawPlan
        ? rawPlan.charAt(0).toUpperCase() + rawPlan.slice(1).toLowerCase()
        : "";
      const meta = planLabel
        ? `${planLabel} \u00b7 ${formatModelCount(codexCount)}`
        : formatModelCount(codexCount);
      updateRowMeta(codexRow, "ok", meta);
      updateRowQuotaItems(
        codexRow,
        sidecarHealthy ? buildCodexQuotaItems(snap?.codex_usage_limits) : [],
      );
    } else {
      updateRowMeta(codexRow, "muted", "Not signed in");
      updateRowQuotaItems(codexRow, []);
    }

    // 2c. Ollama (Unified Cloud + Local)
    const ollama = snap?.config.providers.ollama;
    const ollamaCloudOn = ollama?.api_key_configured === true;
    const ollamaCloudCount = (ollama?.enabled_models ?? DEFAULT_ENABLED_OLLAMA_MODELS).length;
    const ollamaLocal = snap?.config.providers.ollama_local ?? DEFAULT_OLLAMA_LOCAL_CONFIG;
    const ollamaLocalOn = ollamaLocal.enabled === true;
    const ollamaLocalCount = ollamaLocal.enabled_models.length;
    const ollamaParts: string[] = [];
    if (ollamaCloudOn) ollamaParts.push(`Cloud ${ollamaCloudCount}`);
    if (ollamaLocalOn) ollamaParts.push(`Local ${ollamaLocalCount}`);
    if (ollamaParts.length > 0) {
      updateRowMeta(ollamaRow, "ok", ollamaParts.join(" \u00b7 "));
    } else {
      updateRowMeta(ollamaRow, "muted", "Off");
    }
    updateRowQuotaItems(
      ollamaRow,
      ollamaCloudOn && sidecarHealthy
        ? buildOllamaQuotaItems(snap?.ollama_balance?.snapshot)
        : [],
    );

    // 2d. OpenRouter
    const orCfg = snap?.config.providers.openrouter;
    const orConfigured = orCfg?.api_key_configured === true;
    const orCount = (orCfg?.enabled_models ?? DEFAULT_ENABLED_OPENROUTER_MODELS).length;
    const orZdr = orCfg?.zdr_only === true;
    if (orConfigured) {
      const orText = orZdr
        ? `${formatModelCount(orCount)} \u00b7 ZDR`
        : formatModelCount(orCount);
      updateRowMeta(openRouterRow, "ok", orText);
      updateRowQuotaItems(
        openRouterRow,
        sidecarHealthy ? buildOpenRouterQuotaItems(snap?.openrouter_key_status) : [],
      );
    } else {
      updateRowMeta(openRouterRow, "muted", "Not set");
      updateRowQuotaItems(openRouterRow, []);
    }

    // 2e. OpenCode Go
    const ocConfigured = state.openCodeGoConfigured === true;
    const ocCount = snap?.config.providers.opencode_go?.enabled_models.length ?? 0;
    if (ocConfigured) {
      updateRowMeta(
        openCodeGoRow,
        "ok",
        ocCount > 0 ? formatModelCount(ocCount) : "Connected",
      );
      updateRowQuotaItems(
        openCodeGoRow,
        sidecarHealthy ? buildOpenCodeGoQuotaItems(state.openCodeGoUsage) : [],
      );
    } else {
      updateRowMeta(openCodeGoRow, "muted", "Not set");
      updateRowQuotaItems(openCodeGoRow, []);
    }

    // 3. Custom Endpoints
    const customEndpoints = snap?.config.providers.custom_endpoints ?? [];
    updateCustomRows(customEndpoints, customEndpoints.length < MAX_CUSTOM_ENDPOINTS);
    ceAddRow.disabled = !canCall || writeBusy;

    // 4. General & Advanced
    planValueEl.textContent = snap ? formatAccountPlanSummary(snap.account_plan) : "Auto-detect";

    const updateSnap = snap?.update ?? null;
    const envDisabled =
      updateSnap?.auto_check_disabled_by_env === true ||
      updateSnap?.state === "disabled";
    const autoCheckEnabled = envDisabled
      ? false
      : updateSnap?.auto_check_enabled !== undefined
        ? updateSnap.auto_check_enabled
        : snap?.config.check_for_updates !== undefined &&
            snap.config.check_for_updates !== null
          ? snap.config.check_for_updates
          : true;
    updSwitch.setAttribute("aria-checked", String(autoCheckEnabled));
    updSwitch.disabled = !canCall || isWriteInFlight(state) || envDisabled;

    const platform = snap?.platform ?? "macos";
    const hostSurface = snap?.host_surface ?? "desktop_sidecar";
    const li = snap?.launcher_integration ?? null;
    proxyRow.hidden = !snap || platform === "windows" || li?.state === "unsupported";
    if (!proxyRow.hidden) {
      if (li?.state === "manual_required") {
        proxyTagEl.className = "tag tag-warn";
        proxyTagEl.textContent = "Manual";
      } else if (li?.enabled === true) {
        proxyTagEl.className = li.hybrid_active ? "tag tag-ok" : "tag tag-warn";
        proxyTagEl.textContent = li.hybrid_active
          ? "Active"
          : hostSurface === "hub_sidecar"
            ? "Restart"
            : "Reopen";
      } else {
        proxyTagEl.className = "tag tag-warn";
        proxyTagEl.textContent = "Disabled";
      }
    }
  };

  return { root, update };
}
