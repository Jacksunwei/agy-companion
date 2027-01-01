import { formatAntigravityStatusBadge } from "./antigravity_quota.ts";
import {
  DEFAULT_ENABLED_CODEX_MODELS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
  DEFAULT_OLLAMA_LOCAL_CONFIG,
} from "./catalogs.ts";
import { formatCodexPlanLabel } from "./codex_settings.ts";
import { MAX_CUSTOM_ENDPOINTS } from "./custom_endpoints_decoders.ts";
import { buildDeepSeekMasterQuotaItems } from "./deepseek_balance.ts";
import {
  createIcon,
  el,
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
  | { kind: "deepseek" }
  | { kind: "custom"; id: string }
  | { kind: "custom-add" }
  | { kind: "advanced" };

export function isDeepSeekOfficialHost(baseUrl: string): boolean {
  try {
    const host = new URL(baseUrl).hostname.toLowerCase();
    return host === "deepseek.com" || host.endsWith(".deepseek.com");
  } catch {
    return false;
  }
}

export function findPromotedDeepSeekEndpoint(
  endpoints: ReadonlyArray<RedactedCustomEndpointConfig>,
): RedactedCustomEndpointConfig | null {
  const official = endpoints.filter((ep) => isDeepSeekOfficialHost(ep.base_url));
  return (
    official.find((ep) => ep.id === "deepseek") ??
    official.find((ep) => ep.preset === "deepseek") ??
    official[0] ??
    null
  );
}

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

function createUtilityIcon(kind: "updates" | "plus"): SVGElement {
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
  if (kind === "updates") {
    svg.append(
      svgEl("path", { d: "M13 8 A5 5 0 1 1 11.2 4.2" }),
      svgEl("path", { d: "M11.5 2 V4.6 H8.9" }),
    );
  } else {
    svg.append(svgEl("path", { d: "M8 3.2 V12.8 M3.2 8 H12.8", "stroke-width": 1.9 }));
  }
  return svg;
}

function buildQuotaMicroRow(items: ReadonlyArray<QuotaMicroItem>, groupLabel?: string): HTMLElement {
  const isEndAligned = !groupLabel && items.length > 0 && items.every((item) => item.pct === null);
  const row = el("div", isEndAligned ? "l1-quota-row is-end" : "l1-quota-row");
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
    const balanceText = formatExactUsd(balance);
    const capText = formatCapUsd(snap.included.allowance_usd);
    items.push({
      label: "Inc",
      pct,
      valText: `${balanceText} / ${capText}`,
      tooltipTitle: `Included allowance \u00b7 ${balanceText} remaining of ${capText}`,
    });
  }
  if (
    snap.purchased_balance_usd != null &&
    Number.isFinite(snap.purchased_balance_usd) &&
    snap.purchased_balance_usd > 0
  ) {
    const extraText = formatExactUsd(snap.purchased_balance_usd);
    items.push({
      label: "Extra",
      pct: null,
      valText: extraText,
      tooltipTitle: `Purchased extra balance \u00b7 ${extraText}`,
    });
  }
  if (snap.session && Number.isFinite(snap.session.remaining_percent)) {
    const pct = Math.max(0, Math.min(100, snap.session.remaining_percent));
    const pctText = formatPctText(pct);
    items.push({
      label: "Ses",
      pct,
      valText: pctText,
      tooltipTitle: `Session limit \u00b7 ${pctText} remaining`,
    });
  }
  if (snap.weekly && Number.isFinite(snap.weekly.remaining_percent)) {
    const pct = Math.max(0, Math.min(100, snap.weekly.remaining_percent));
    const pctText = formatPctText(pct);
    items.push({
      label: "Wk",
      pct,
      valText: pctText,
      tooltipTitle: `Weekly limit \u00b7 ${pctText} remaining`,
    });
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
    const remText = formatExactUsd(remaining);
    const capText = formatCapUsd(limitUsd);
    return [
      {
        label: "Cap",
        pct,
        valText: `${remText} / ${capText}`,
        tooltipTitle: `Key spend limit \u00b7 ${remText} remaining of ${capText}`,
      },
    ];
  }
  const dailyText = formatExactUsd(status.usage_daily_usd);
  const monthlyText = formatExactUsd(status.usage_monthly_usd);
  return [
    {
      label: "1d",
      pct: null,
      valText: dailyText,
      tooltipTitle: `Today's spend \u00b7 ${dailyText}`,
    },
    {
      label: "30d",
      pct: null,
      valText: monthlyText,
      tooltipTitle: `30-day spend \u00b7 ${monthlyText}`,
    },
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

  // 1. Antigravity (built-in static read-only Level-1 summary section)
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

  // 2. Subscriptions (OpenAI Codex + OpenCode Go + Ollama)
  const subSec = el("section", "master-sec");
  subSec.append(el("h2", "sec-kicker", "Subscriptions"));
  const subGroup = el("div", "list-group");

  const codexRow = createProviderMasterRow("codex", "OpenAI Codex", "codex", () => {
    deps.onNavigate({ kind: "codex" });
  });
  const openCodeGoRow = createProviderMasterRow("opencode-go", "OpenCode Go", "opencode-go", () => {
    deps.onNavigate({ kind: "opencode-go" });
  });
  const ollamaRow = createProviderMasterRow("ollama", "Ollama", "ollama", () => {
    deps.onNavigate({ kind: "ollama" });
  });

  subGroup.append(codexRow.button, openCodeGoRow.button, ollamaRow.button);
  subSec.append(subGroup);

  // 3. Pay-as-you-go (Google AI Studio + OpenRouter + promoted DeepSeek)
  const apiKeysSec = el("section", "master-sec");
  apiKeysSec.append(el("h2", "sec-kicker", "Pay-as-you-go"));
  const apiKeysGroup = el("div", "list-group");

  const geminiRow = createProviderMasterRow("gemini", "Google AI Studio", "gemini", () => {
    deps.onNavigate({ kind: "gemini" });
  });
  const openRouterRow = createProviderMasterRow("openrouter", "OpenRouter", "openrouter", () => {
    deps.onNavigate({ kind: "openrouter" });
  });
  const deepseekRow = createProviderMasterRow("deepseek", "DeepSeek", "deepseek", () => {
    deps.onNavigate({ kind: "deepseek" });
  });

  apiKeysGroup.append(geminiRow.button, openRouterRow.button, deepseekRow.button);
  apiKeysSec.append(apiKeysGroup);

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

  // 4. General & Advanced (2 non-overlapping rows: inline Auto-check + single Advanced drill-down)
  const advSec = el("section", "master-sec");
  advSec.append(el("h2", "sec-kicker", "General & Advanced"));
  const advGroup = el("div", "list-group");

  const updRow = el("div", "list-row is-static");
  updRow.dataset.settingsRow = "auto-check-updates";
  const updIc = el("span", "row-icon");
  updIc.append(createUtilityIcon("updates"));
  const updMain = el("div", "row-main");
  updMain.append(el("span", "row-title", "Auto-check for updates"));
  const updEnvSub = el("span", "opt-sub", "Disabled by environment variable");
  updEnvSub.hidden = true;
  updMain.append(updEnvSub);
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

  const advRow = el("button", "list-row");
  advRow.type = "button";
  advRow.dataset.settingsRow = "advanced";
  const advIc = el("span", "row-icon ic-gear");
  advIc.append(createIcon("gear"));
  const advMain = el("div", "row-main");
  const advTop = el("div", "row-top-line");
  advTop.append(el("span", "row-title", "Advanced"));
  const advMetaEl = el("span", "row-status-meta", "Auto");
  advTop.append(advMetaEl);
  advMain.append(advTop);
  const advChev = createIcon("chev");
  advChev.setAttribute("class", "row-chev");
  advRow.append(advIc, advMain, advChev);
  advRow.addEventListener("click", () => deps.onNavigate({ kind: "advanced" }));

  advGroup.append(updRow, advRow);
  advSec.append(advGroup);

  root.append(agSec, subSec, apiKeysSec, ceSec, advSec);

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
      const customHint = `${ep.preset ?? ""} ${ep.name}`.trim();
      ic.append(
        createProviderLogoSvg("custom", {
          size: 15,
          baseUrl: ep.base_url,
          customHint,
        }),
      );

      const main = el("div", "row-main");
      const topLine = el("div", "row-top-line");
      topLine.append(el("span", "row-title", ep.name));

      const meta = el("span", ep.enabled ? "row-status-meta num" : "row-status-meta is-muted");
      meta.append(el("span", ep.enabled ? "sdot ok" : "sdot"));
      const text = !ep.enabled ? "Disabled" : formatModelCount(ep.enabled_models.length);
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

    // 1. Antigravity (static Level-1 top section)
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
      const planLabel = formatCodexPlanLabel(codex?.plan_type);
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
    if (ollamaCloudOn && ollamaLocalOn) {
      updateRowMeta(
        ollamaRow,
        "ok",
        `${formatModelCount(ollamaCloudCount + ollamaLocalCount)} (cloud & local)`,
      );
    } else if (ollamaCloudOn) {
      updateRowMeta(ollamaRow, "ok", `${formatModelCount(ollamaCloudCount)} (cloud)`);
    } else if (ollamaLocalOn) {
      updateRowMeta(ollamaRow, "ok", `${formatModelCount(ollamaLocalCount)} (local)`);
    } else {
      updateRowMeta(ollamaRow, "muted", "Not set");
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
        formatModelCount(ocCount),
      );
      updateRowQuotaItems(
        openCodeGoRow,
        sidecarHealthy ? buildOpenCodeGoQuotaItems(state.openCodeGoUsage) : [],
      );
    } else {
      updateRowMeta(openCodeGoRow, "muted", "Not set");
      updateRowQuotaItems(openCodeGoRow, []);
    }

    // 2f. Promoted DeepSeek (under Pay-as-you-go, backed by custom_endpoints DeepSeek preset)
    const allCustomEndpoints = snap?.config.providers.custom_endpoints ?? [];
    const deepseekEp = findPromotedDeepSeekEndpoint(allCustomEndpoints);
    if (deepseekEp) {
      if (deepseekEp.enabled) {
        updateRowMeta(deepseekRow, "ok", formatModelCount(deepseekEp.enabled_models.length));
        updateRowQuotaItems(
          deepseekRow,
          sidecarHealthy
            ? buildDeepSeekMasterQuotaItems(snap?.deepseek_balance, deepseekEp.id)
            : [],
        );
      } else {
        updateRowMeta(deepseekRow, "muted", "Disabled");
        updateRowQuotaItems(deepseekRow, []);
      }
    } else {
      updateRowMeta(deepseekRow, "muted", "Not set");
      updateRowQuotaItems(deepseekRow, []);
    }

    // 3. Custom Endpoints (exclude only the single promoted DeepSeek endpoint so a second key stays accessible)
    const promotedId = deepseekEp?.id ?? null;
    const otherCustomEndpoints =
      promotedId !== null
        ? allCustomEndpoints.filter((ep) => ep.id !== promotedId)
        : allCustomEndpoints;
    updateCustomRows(otherCustomEndpoints, allCustomEndpoints.length < MAX_CUSTOM_ENDPOINTS);
    ceAddRow.disabled = !canCall || writeBusy;

    // 4. General & Advanced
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
    updEnvSub.hidden = !envDisabled;
    updSwitch.setAttribute("aria-checked", String(autoCheckEnabled));
    updSwitch.disabled = !canCall || isWriteInFlight(state) || envDisabled;

    const planMode = snap?.account_plan.mode ?? "auto";
    const planShort =
      planMode === "personal"
        ? "Personal"
        : planMode === "organization"
          ? "Organization"
          : "Auto";
    const platform = snap?.platform ?? "macos";
    const hostSurface = snap?.host_surface ?? "desktop_sidecar";
    const li = snap?.launcher_integration ?? null;
    const showProxy = Boolean(snap) && platform !== "windows" && li?.state !== "unsupported";
    if (!showProxy) {
      advMetaEl.textContent = planShort;
    } else if (li?.state === "manual_required") {
      advMetaEl.textContent = `${planShort} \u00b7 Proxy manual`;
    } else if (li?.enabled === true) {
      const proxyLabel = li.hybrid_active
        ? "Proxy active"
        : hostSurface === "hub_sidecar"
          ? "Restart needed"
          : "Reopen needed";
      advMetaEl.textContent = `${planShort} \u00b7 ${proxyLabel}`;
    } else {
      advMetaEl.textContent = `${planShort} \u00b7 Proxy disabled`;
    }
  };

  return { root, update };
}
