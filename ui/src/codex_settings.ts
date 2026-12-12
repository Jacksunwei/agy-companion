import {
  CURATED_CODEX_MODEL_CATALOG,
  DEFAULT_ENABLED_CODEX_MODELS,
} from "./catalogs.ts";
import { createCodexLimitsView } from "./codex_limits.ts";
import { createIcon, el, type TooltipController } from "./dom.ts";
import type { AppState, CuratedModelInfo } from "./types.ts";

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
}

export interface CodexSettingsController {
  root: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
  clearManualInputDom: () => void;
  destroy: () => void;
}

export function formatCodexStatusBadge(
  planType: string | null | undefined,
  accountHint: string | null | undefined,
): string {
  const rawPlan = (planType ?? "").trim();
  const plan = rawPlan
    ? rawPlan.charAt(0).toUpperCase() + rawPlan.slice(1).toLowerCase()
    : "";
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
  const codexModSec = el("div", "divider");
  codexModSec.hidden = true;
  const cmh = el("div", "sec-h");
  cmh.append(el("h4", "sec-t", "Enabled models"));
  const codexModelCountEl = el(
    "span",
    "sec-right sec-count num",
    `${DEFAULT_ENABLED_CODEX_MODELS.length} enabled`,
  );
  codexModelCountEl.setAttribute("role", "status");
  cmh.append(codexModelCountEl);
  codexModSec.append(cmh);

  const codexChipStrip = el("div", "chip-strip");
  codexChipStrip.setAttribute("role", "group");
  codexChipStrip.setAttribute("aria-label", "Enabled OpenAI Codex models");

  const codexChipMap = new Map<string, { btn: HTMLButtonElement; info: CuratedModelInfo }>();
  for (const model of CURATED_CODEX_MODEL_CATALOG) {
    const chip = el("button", "m-chip");
    chip.type = "button";
    chip.setAttribute("role", "checkbox");
    chip.setAttribute("aria-checked", String(model.defaultOn));

    const chk = el("span", "chk");
    chk.append(createIcon("check"));
    chip.append(chk, el("span", null, model.label));

    chip.addEventListener("mouseenter", () => tooltip.show(chip, model));
    chip.addEventListener("mouseleave", () => tooltip.scheduleHide());
    chip.addEventListener("focus", () => tooltip.show(chip, model));
    chip.addEventListener("blur", () => tooltip.hideNow());
    chip.addEventListener("click", () => {
      tooltip.hideNow();
      actions.onToggleCodexModel(model.id);
    });

    codexChipMap.set(model.id, { btn: chip, info: model });
    codexChipStrip.append(chip);
  }
  codexModSec.append(codexChipStrip);

  const codexZeroModelsBox = el("div", "zero-models-note");
  codexZeroModelsBox.hidden = true;
  codexZeroModelsBox.append(
    el("span", null, "No models enabled \u2014 none will appear in Antigravity's selector."),
  );
  const codexRestoreDefaultsBtn = el("button", "lnk", "Restore defaults");
  codexRestoreDefaultsBtn.type = "button";
  codexRestoreDefaultsBtn.addEventListener("click", () => actions.onRestoreDefaultCodexModels());
  codexZeroModelsBox.append(codexRestoreDefaultsBtn);
  codexModSec.append(codexZeroModelsBox);

  const codexModelFeedbackEl = el("div", "status-line");
  codexModelFeedbackEl.setAttribute("role", "status");
  codexModelFeedbackEl.hidden = true;
  codexModSec.append(codexModelFeedbackEl);

  const codexLimitsView = createCodexLimitsView();
  codexCard.append(codexModSec, codexLimitsView.root);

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

    codexModSec.hidden = !codexAuthenticated || codexPending;
    codexLimitsView.update(
      codexAuthenticated && !codexPending &&
        state.sidecarStatus !== "session_expired" && state.sidecarStatus !== "disconnected",
      snap?.codex_usage_limits,
    );
    const codexEnabledCount = codexEnabledSet.size;
    codexModelCountEl.classList.toggle(
      "ok",
      codexEnabledCount > 0 && state.codexModelFeedback?.tone === "ok",
    );
    codexModelCountEl.textContent =
      codexEnabledCount > 0 && state.codexModelFeedback?.tone === "ok"
        ? state.codexModelFeedback.text
        : `${codexEnabledCount} enabled`;
    for (const [id, entry] of codexChipMap.entries()) {
      entry.btn.setAttribute("aria-checked", String(codexEnabledSet.has(id)));
      entry.btn.disabled = !canCall || writeBusy;
    }
    codexZeroModelsBox.hidden = codexEnabledCount > 0;
    codexRestoreDefaultsBtn.disabled = !canCall || writeBusy;

    if (
      codexEnabledCount > 0 &&
      state.codexModelFeedback &&
      state.codexModelFeedback.tone !== "ok"
    ) {
      codexModelFeedbackEl.className = `status-line ${state.codexModelFeedback.tone}`;
      codexModelFeedbackEl.textContent = state.codexModelFeedback.text;
      codexModelFeedbackEl.hidden = false;
    } else {
      codexModelFeedbackEl.hidden = true;
    }
  };

  return {
    root: codexCard,
    update,
    clearManualInputDom: () => {
      codexManualInput.value = "";
    },
    destroy: () => {
      codexLimitsView.destroy();
    },
  };
}
