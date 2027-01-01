import {
  CODEX_COMPACTION_OPTIONS,
  CURATED_CODEX_MODEL_CATALOG,
  DEFAULT_CODEX_COMPACTION_WINDOW,
  DEFAULT_ENABLED_CODEX_MODELS,
  formatCodexCompactionLabel,
} from "./catalogs.ts";
import { createCodexLimitsView } from "./codex_limits.ts";
import { createIcon, el, type TooltipContent, type TooltipController } from "./dom.ts";
import { createModelChipStrip, type ModelChipItem } from "./provider_card.ts";
import type { AppState } from "./types.ts";

const CODEX_CTX_TOOLTIP: TooltipContent = {
  title: "Compaction window",
  badge: "1.05M max",
  desc: "When Codex chats auto-compact. 258k matches official Codex and stays under the 272k long-context tier; larger windows use quota faster.",
  meta: "GPT-6.x Codex models",
};

export interface CodexSettingsActions {
  onStartCodexLogin: () => void;
  onOpenPendingCodexUrl: () => void;
  onCopyPendingCodexUrl: () => void;
  onCancelCodexLogin: () => void;
  onToggleCodexFallbackOpen: (open: boolean) => void;
  onCodexManualInputChange: (draft: string) => void;
  onCompleteCodexLogin: () => void;
  onTestCodexConnection: () => void;
  onToggleCodexSignOutConfirm: () => void;
  onCancelCodexSignOut: () => void;
  onDisconnectCodex: () => void;
  onToggleCodexModel: (modelId: string) => void;
  onRestoreDefaultCodexModels: () => void;
  onSelectCodexCompactionWindow: (tokens: number) => void;
}

export interface CodexSettingsController {
  root: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
  clearManualInputDom: () => void;
  destroy: () => void;
}

const KNOWN_CODEX_PLAN_LABELS: Record<string, string> = {
  prolite: "Pro Lite",
  pro_lite: "Pro Lite",
  plus: "Plus",
  pro: "Pro",
  team: "Team",
  enterprise: "Enterprise",
};

export function formatCodexPlanLabel(raw: string | null | undefined): string {
  const trimmed = (raw ?? "").trim();
  if (!trimmed) return "";
  const key = trimmed.toLowerCase();
  if (KNOWN_CODEX_PLAN_LABELS[key]) return KNOWN_CODEX_PLAN_LABELS[key];
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1).toLowerCase();
}

export function formatCodexStatusBadge(
  planType: string | null | undefined,
  accountHint: string | null | undefined,
): string {
  const plan = formatCodexPlanLabel(planType);
  const hint = (accountHint ?? "").trim();
  if (plan && hint) return `${plan} \u00b7 ${hint}`;
  if (plan) return plan;
  if (hint) return hint;
  return "Signed in";
}

export function createCodexSettingsCard(
  actions: CodexSettingsActions,
  tooltip: TooltipController,
): CodexSettingsController {
  const codexCard = el("section", "card prov-card");
  codexCard.setAttribute("data-provider", "codex");

  const codexHdr = el("div", "prov-hdr");
  const codexProvId = el("div", "prov-id");
  codexProvId.append(el("h3", "prov-title", "OpenAI Codex"));

  const codexStatusTag = el("span", "tag codex-status-tag");
  const codexStatusDot = el("span", "sdot ok");
  codexStatusDot.hidden = true;
  const codexStatusText = el("span", "codex-status-text", "Not signed in");
  codexStatusTag.append(codexStatusDot, codexStatusText);
  const codexInlineFeedbackEl = el("span", "prov-inline-status");
  codexInlineFeedbackEl.setAttribute("role", "status");
  codexInlineFeedbackEl.hidden = true;
  codexProvId.append(codexStatusTag, codexInlineFeedbackEl);

  const codexActions = el("div", "prov-actions");
  const codexSignInBtn = el("button", "btn btn-primary btn-sm", "Sign in with ChatGPT \u2197");
  codexSignInBtn.type = "button";
  codexSignInBtn.addEventListener("click", () => actions.onStartCodexLogin());

  const codexTestBtn = el("button", "btn btn-sm", "Test");
  codexTestBtn.type = "button";
  codexTestBtn.hidden = true;
  codexTestBtn.addEventListener("click", () => actions.onTestCodexConnection());

  const codexSignOutBtn = el("button", "lnk-danger", "Sign out");
  codexSignOutBtn.type = "button";
  codexSignOutBtn.hidden = true;
  codexSignOutBtn.addEventListener("click", () => actions.onToggleCodexSignOutConfirm());

  codexActions.append(codexSignInBtn, codexTestBtn, codexSignOutBtn);
  codexHdr.append(codexProvId, codexActions);
  codexCard.append(codexHdr);

  // State 2: Pending sign-in panel (2s poll + sync open + copy + cancel + inline paste fallback)
  const codexPendingWrap = el("div", "codex-pending");
  codexPendingWrap.hidden = true;
  codexPendingWrap.append(
    el("div", "opt-sub codex-pending-msg", "Complete sign-in in your browser\u2026"),
  );

  const codexPendingActRow = el("div", "act-row");
  const codexOpenPageBtn = el("button", "btn btn-primary btn-sm", "Open sign-in page \u2197");
  codexOpenPageBtn.type = "button";
  codexOpenPageBtn.addEventListener("click", () => actions.onOpenPendingCodexUrl());

  const codexCopyLinkBtn = el("button", "btn btn-sm", "Copy link");
  codexCopyLinkBtn.type = "button";
  codexCopyLinkBtn.addEventListener("click", () => actions.onCopyPendingCodexUrl());

  const codexCancelLoginBtn = el("button", "btn btn-sm", "Cancel");
  codexCancelLoginBtn.type = "button";
  codexCancelLoginBtn.addEventListener("click", () => actions.onCancelCodexLogin());

  codexPendingActRow.append(codexOpenPageBtn, codexCopyLinkBtn, codexCancelLoginBtn);
  codexPendingWrap.append(codexPendingActRow);

  const codexFallbackDetails = el("details", "codex-fallback");
  codexFallbackDetails.open = false;
  codexFallbackDetails.addEventListener("toggle", () => {
    actions.onToggleCodexFallbackOpen(codexFallbackDetails.open);
  });
  const codexFallbackSum = el(
    "summary",
    "codex-fallback-sum",
    "Having trouble? Paste callback URL",
  );
  codexFallbackDetails.append(codexFallbackSum);

  const codexFallbackBody = el("div", "codex-fallback-body key-row");
  const codexManualLabel = el(
    "label",
    "visually-hidden",
    "OpenAI Codex callback URL or authorization code",
  );
  codexManualLabel.setAttribute("for", "codex-callback-input");
  const codexManualInput = el("input", "inp mono");
  codexManualInput.id = "codex-callback-input";
  codexManualInput.type = "text";
  codexManualInput.autocomplete = "off";
  codexManualInput.spellcheck = false;
  codexManualInput.placeholder = "Paste http://localhost:1455/auth/callback?code=...";
  codexManualInput.addEventListener("input", () => {
    actions.onCodexManualInputChange(codexManualInput.value);
  });
  codexManualInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      if (!codexCompleteBtn.disabled) {
        actions.onCompleteCodexLogin();
      }
    }
  });

  const codexFallbackActRow = el("div", "act-row key-act-row");
  const codexCompleteBtn = el("button", "btn btn-primary btn-sm", "Complete sign-in");
  codexCompleteBtn.type = "button";
  codexCompleteBtn.disabled = true;
  codexCompleteBtn.addEventListener("click", () => actions.onCompleteCodexLogin());
  codexFallbackActRow.append(codexCompleteBtn);
  codexFallbackBody.append(codexManualLabel, codexManualInput, codexFallbackActRow);
  codexFallbackDetails.append(codexFallbackBody);
  codexPendingWrap.append(codexFallbackDetails);
  codexCard.append(codexPendingWrap);

  // Inline 2-click Sign out confirm row
  const codexSignOutConfirmRow = el("div", "confirm-row");
  codexSignOutConfirmRow.hidden = true;
  codexSignOutConfirmRow.append(el("span", null, "Sign out of OpenAI Codex?"));
  const codexConfirmSignOutBtn = el("button", "btn btn-sm btn-danger-solid", "Confirm sign out");
  codexConfirmSignOutBtn.type = "button";
  codexConfirmSignOutBtn.addEventListener("click", () => actions.onDisconnectCodex());
  const codexCancelSignOutBtn = el("button", "btn btn-sm", "Cancel");
  codexCancelSignOutBtn.type = "button";
  codexCancelSignOutBtn.addEventListener("click", () => actions.onCancelCodexSignOut());
  codexSignOutConfirmRow.append(codexConfirmSignOutBtn, codexCancelSignOutBtn);
  codexCard.append(codexSignOutConfirmRow);

  // Codex status feedback line (shared across signed-out, pending, signed-in)
  const codexFeedbackEl = el("div", "status-line");
  codexFeedbackEl.setAttribute("role", "status");
  codexFeedbackEl.hidden = true;
  codexCard.append(codexFeedbackEl);

  // Codex Enabled models (visible when signed in)
  const codexChipItems: ReadonlyArray<ModelChipItem> = CURATED_CODEX_MODEL_CATALOG.map(
    (model) => ({
      id: model.id,
      label: model.label,
      tooltip: { kind: "model", model },
    }),
  );
  const codexChipStrip = createModelChipStrip({
    ariaLabel: "Enabled OpenAI Codex models",
    tooltip,
    initialCountText: `${DEFAULT_ENABLED_CODEX_MODELS.length} enabled`,
    feedbackPlacement: "count",
    onToggleModel: (modelId) => actions.onToggleCodexModel(modelId),
    onRestoreDefaultModels: () => actions.onRestoreDefaultCodexModels(),
  });
  codexChipStrip.root.hidden = true;

  // Codex Context (compaction) window selector (visible when signed in)
  const codexCtxSec = el("section", "divider codex-ctx-sec");
  codexCtxSec.hidden = true;
  const codexCtxHdr = el("div", "sec-h");
  const codexCtxHead = el("span", "codex-ctx-head");
  const codexCtxTitle = el("h4", "sec-t", "Context window");
  codexCtxTitle.id = "codex-ctx-label";
  const codexCtxInfoBtn = el("button", "ctx-info-btn codex-ctx-info-btn");
  codexCtxInfoBtn.type = "button";
  codexCtxInfoBtn.setAttribute("aria-label", "Codex context window details");
  codexCtxInfoBtn.append(createIcon("info"));
  codexCtxInfoBtn.addEventListener("mouseenter", () => {
    tooltip.showInfo(codexCtxInfoBtn, CODEX_CTX_TOOLTIP);
  });
  codexCtxInfoBtn.addEventListener("mouseleave", () => tooltip.scheduleHide());
  codexCtxInfoBtn.addEventListener("focus", () => {
    tooltip.showInfo(codexCtxInfoBtn, CODEX_CTX_TOOLTIP);
  });
  codexCtxInfoBtn.addEventListener("blur", (e) => {
    tooltip.hideNow((e as { relatedTarget?: EventTarget | null }).relatedTarget ?? null);
  });
  codexCtxHead.append(codexCtxTitle, codexCtxInfoBtn);

  const codexCtxStatusEl = el(
    "span",
    "sec-right sec-count num",
    `Compacts at ${formatCodexCompactionLabel(DEFAULT_CODEX_COMPACTION_WINDOW)}`,
  );
  codexCtxStatusEl.setAttribute("role", "status");
  codexCtxHdr.append(codexCtxHead, codexCtxStatusEl);
  codexCtxSec.append(codexCtxHdr);

  const codexCtxGrid = el("div", "codex-ctx-grid");
  codexCtxGrid.setAttribute("role", "radiogroup");
  codexCtxGrid.setAttribute("aria-labelledby", "codex-ctx-label");

  const codexCtxButtons: Array<{ tokens: number; btn: HTMLButtonElement }> = [];
  for (const opt of CODEX_COMPACTION_OPTIONS) {
    const btn = el("button", "codex-ctx-opt");
    btn.type = "button";
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", String(opt.tokens === DEFAULT_CODEX_COMPACTION_WINDOW));
    btn.dataset.codexCtx = String(opt.tokens);
    btn.append(el("span", "codex-ctx-val num", opt.label));
    if (opt.recommended) {
      btn.append(el("span", "tag tag-brand tag-xs", opt.sublabel));
    } else {
      btn.append(el("span", "codex-ctx-sub", opt.sublabel));
    }
    btn.addEventListener("click", () => {
      tooltip.hideNow();
      actions.onSelectCodexCompactionWindow(opt.tokens);
    });
    codexCtxButtons.push({ tokens: opt.tokens, btn });
    codexCtxGrid.append(btn);
  }
  codexCtxGrid.addEventListener("keydown", (event: KeyboardEvent) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    let delta = 0;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") delta = 1;
    else if (event.key === "ArrowLeft" || event.key === "ArrowUp") delta = -1;
    else return;
    const idx = codexCtxButtons.findIndex((entry) => entry.btn === document.activeElement);
    if (idx === -1) return;
    event.preventDefault();
    const next = codexCtxButtons[(idx + delta + codexCtxButtons.length) % codexCtxButtons.length];
    if (next && !next.btn.disabled) {
      next.btn.focus();
      tooltip.hideNow();
      actions.onSelectCodexCompactionWindow(next.tokens);
    }
  });
  codexCtxSec.append(codexCtxGrid);

  const codexCtxErrorEl = el("div", "status-line err");
  codexCtxErrorEl.setAttribute("role", "status");
  codexCtxErrorEl.hidden = true;
  codexCtxSec.append(codexCtxErrorEl);

  const codexLimitsView = createCodexLimitsView();
  codexCard.append(codexChipStrip.root, codexCtxSec, codexLimitsView.root);

  const update = (state: AppState, writeBusy: boolean): void => {
    const snap = state.snapshot;
    const canCall = state.connected && !state.standalone;
    const codex = snap?.config.providers.codex;
    const codexAuthenticated = codex?.authenticated === true;
    const codexPending =
      snap?.codex_login_pending === true ||
      (!codexAuthenticated && state.codexAuthorizeUrl !== null);
    const codexEnabledSet = new Set(codex?.enabled_models ?? DEFAULT_ENABLED_CODEX_MODELS);

    if (codexPending) {
      codexStatusTag.className = "tag tag-warn codex-status-tag";
      codexStatusDot.className = "sdot warn";
      codexStatusDot.hidden = false;
      codexStatusText.textContent = "Signing in\u2026";
      codexStatusTag.removeAttribute("title");
    } else if (codexAuthenticated) {
      const badgeText = formatCodexStatusBadge(codex?.plan_type, codex?.account_hint);
      codexStatusTag.className = "tag tag-ok codex-status-tag";
      codexStatusDot.className = "sdot ok";
      codexStatusDot.hidden = false;
      codexStatusText.textContent = badgeText;
      codexStatusTag.title = badgeText;
    } else {
      codexStatusTag.className = "tag codex-status-tag";
      codexStatusDot.hidden = true;
      codexStatusText.textContent = "Not signed in";
      codexStatusTag.removeAttribute("title");
    }

    codexActions.hidden = codexPending;
    codexSignInBtn.hidden = codexAuthenticated || codexPending;
    codexSignInBtn.textContent = state.codexBusy
      ? "Starting sign-in\u2026"
      : "Sign in with ChatGPT \u2197";
    codexSignInBtn.disabled = !canCall || writeBusy;

    codexTestBtn.hidden = !codexAuthenticated || codexPending;
    codexTestBtn.textContent = state.codexTesting ? "Testing\u2026" : "Test";
    codexTestBtn.disabled = !canCall || !codexAuthenticated || writeBusy || state.codexTesting;

    codexSignOutBtn.hidden = !codexAuthenticated || codexPending;
    codexSignOutBtn.disabled = !canCall || writeBusy;

    codexPendingWrap.hidden = !codexPending;
    const hasPendingUrl = state.codexAuthorizeUrl !== null;
    codexOpenPageBtn.hidden = !hasPendingUrl;
    codexOpenPageBtn.disabled = !hasPendingUrl;
    codexCopyLinkBtn.hidden = !hasPendingUrl;
    codexCopyLinkBtn.disabled = !hasPendingUrl;
    codexCancelLoginBtn.disabled = !canCall || writeBusy;

    if (codexFallbackDetails.open !== state.codexManualFallbackOpen) {
      codexFallbackDetails.open = state.codexManualFallbackOpen;
    }
    codexManualInput.disabled = !canCall || state.codexBusy;
    if (
      document.activeElement !== codexManualInput &&
      codexManualInput.value !== state.codexManualInputDraft
    ) {
      codexManualInput.value = state.codexManualInputDraft;
    }
    codexCompleteBtn.textContent = state.codexBusy ? "Completing\u2026" : "Complete sign-in";
    codexCompleteBtn.disabled =
      !canCall || writeBusy || state.codexManualInputDraft.trim().length === 0;

    codexSignOutConfirmRow.hidden = !(
      state.codexSignOutConfirmOpen &&
      codexAuthenticated &&
      !codexPending
    );
    codexConfirmSignOutBtn.textContent = state.codexBusy ? "Signing out\u2026" : "Confirm sign out";
    codexConfirmSignOutBtn.disabled = !canCall || writeBusy;
    codexCancelSignOutBtn.disabled = writeBusy;

    if (state.codexFeedback) {
      if (state.codexFeedback.tone === "err" || codexPending) {
        codexInlineFeedbackEl.hidden = true;
        codexFeedbackEl.className = `status-line ${state.codexFeedback.tone}`;
        codexFeedbackEl.textContent = state.codexFeedback.text;
        codexFeedbackEl.hidden = false;
      } else {
        codexInlineFeedbackEl.className = `prov-inline-status ${state.codexFeedback.tone}`;
        codexInlineFeedbackEl.textContent = state.codexFeedback.text;
        codexInlineFeedbackEl.hidden = false;
        codexFeedbackEl.hidden = true;
      }
    } else {
      codexInlineFeedbackEl.hidden = true;
      codexFeedbackEl.hidden = true;
    }

    codexChipStrip.update({
      visible: codexAuthenticated && !codexPending,
      items: codexChipItems,
      enabledIds: codexEnabledSet,
      canCall,
      writeBusy,
      feedback: state.codexModelFeedback,
    });
    const showCtx = codexAuthenticated && !codexPending;
    codexCtxSec.hidden = !showCtx;
    if (!showCtx) {
      tooltip.hideIfInside(codexCtxSec);
    } else {
      const effectiveWindow = codex?.compaction_window ?? DEFAULT_CODEX_COMPACTION_WINDOW;
      const ctxFeedback = state.codexCompactionFeedback;
      const showCtxOk = ctxFeedback?.tone === "ok";
      codexCtxStatusEl.classList.toggle("ok", showCtxOk);
      codexCtxStatusEl.textContent = showCtxOk
        ? ctxFeedback.text
        : `Compacts at ${formatCodexCompactionLabel(effectiveWindow)}`;
      for (const entry of codexCtxButtons) {
        entry.btn.setAttribute("aria-checked", String(effectiveWindow === entry.tokens));
        entry.btn.disabled = !canCall || writeBusy;
      }
      if (ctxFeedback?.tone === "err") {
        codexCtxErrorEl.textContent = ctxFeedback.text;
        codexCtxErrorEl.hidden = false;
      } else {
        codexCtxErrorEl.hidden = true;
      }
    }

    codexLimitsView.update(
      codexAuthenticated && !codexPending &&
        state.sidecarStatus !== "session_expired" && state.sidecarStatus !== "disconnected",
      snap?.codex_usage_limits,
    );
  };

  return {
    root: codexCard,
    update,
    clearManualInputDom: () => {
      codexManualInput.value = "";
    },
    destroy: () => {
      tooltip.hideIfInside(codexCard);
      codexChipStrip.destroy();
      codexLimitsView.destroy();
    },
  };
}
