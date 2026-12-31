import { createIcon, el, formatResolvedPlanLabel, quitReopenSentence } from "./dom.ts";
import type { AccountPlanChoice, AppState } from "./types.ts";

export interface AdvancedSettingsActions {
  onSelectAccountPlan: (plan: AccountPlanChoice) => void;
  onToggleAutoCheckUpdates: (enabled: boolean) => void;
  onToggleAdvOpen: (open: boolean) => void;
  onRecheckIntegration: () => void;
  onOpenDisableProxyConfirm: () => void;
  onCancelDisableProxy: () => void;
  onDisableProxy: () => void;
  onEnableProxy: () => void;
}

export interface AdvancedSettingsController {
  root: HTMLDetailsElement;
  update: (state: AppState, writeBusy: boolean) => void;
  setForceOpen: (forceOpen: boolean) => void;
}

const PLAN_OPTIONS: ReadonlyArray<{
  id: AccountPlanChoice;
  title: string;
  hint: string;
}> = [
  {
    id: "auto",
    title: "Auto",
    hint: "Detect from your signed-in Antigravity account",
  },
  {
    id: "personal",
    title: "Personal",
    hint: "Google AI Pro or personal Google account",
  },
  {
    id: "organization",
    title: "Organization",
    hint: "Managed organization, Workspace, or PayGo plan",
  },
];

export function createAdvancedSettingsSection(
  actions: AdvancedSettingsActions,
): AdvancedSettingsController {
  const advDetails = el("details", "adv-details");
  advDetails.open = false;
  advDetails.setAttribute("aria-label", "Advanced settings");
  advDetails.addEventListener("toggle", () => {
    actions.onToggleAdvOpen(advDetails.open);
  });

  const advSum = el("summary", "adv-sum");
  const advChev = createIcon("chev");
  advChev.setAttribute("class", "adv-chev");
  const advHintEl = el("span", "adv-hint", "Plan \u00b7 Updates \u00b7 Local proxy");
  advSum.append(advChev, el("span", "adv-title", "Advanced"), advHintEl);
  advDetails.append(advSum);

  const advBody = el("div", "adv-body");

  // 1. Antigravity plan radio cards
  const planFieldset = el("fieldset", "plan-fieldset");
  planFieldset.append(el("legend", "field-lbl", "Antigravity plan"));
  const prList = el("div", "pr");

  const planRows = new Map<
    AccountPlanChoice,
    {
      row: HTMLLabelElement;
      input: HTMLInputElement;
      resolvedBadge: HTMLSpanElement | null;
    }
  >();

  for (const opt of PLAN_OPTIONS) {
    const radioId = `antigravity-plan-${opt.id}`;
    const row = el("label", "pr-row");
    row.setAttribute("for", radioId);
    const rWrap = el("span", "pr-radio");
    const inp = el("input", "pr-inp");
    inp.id = radioId;
    inp.type = "radio";
    inp.name = "antigravity-plan";
    inp.value = opt.id;
    inp.addEventListener("change", () => {
      if (inp.checked) {
        actions.onSelectAccountPlan(opt.id);
      }
    });
    rWrap.append(inp, el("span", "pr-dot"));

    const rBody = el("div", "pr-body");
    const tRow = el("div", "pr-t");
    tRow.append(el("span", null, opt.title));
    let resolvedBadge: HTMLSpanElement | null = null;
    if (opt.id === "auto") {
      resolvedBadge = el("span", "tag tag-brand");
      resolvedBadge.hidden = true;
      tRow.append(resolvedBadge);
    }
    rBody.append(tRow, el("div", "pr-h", opt.hint));

    row.append(rWrap, rBody);
    prList.append(row);
    planRows.set(opt.id, { row, input: inp, resolvedBadge });
  }
  planFieldset.append(prList);
  advBody.append(planFieldset);

  // 2. Auto-check for updates toggle (all OSes including Windows)
  const updatesWrap = el("div", "adv-sep updates-ctrl-wrap");
  const updatesRow = el("div", "updates-ctrl-row");
  const updatesInfo = el("div", "updates-ctrl-info");
  updatesInfo.append(el("h3", "sec-t", "Auto-check for updates"));
  const updatesSub = el("div", "opt-sub", "Checks hourly while running");
  updatesInfo.append(updatesSub);

  const updatesSwitch = el("button", "ui-switch");
  updatesSwitch.type = "button";
  updatesSwitch.setAttribute("role", "switch");
  updatesSwitch.setAttribute("aria-label", "Auto-check for updates");
  updatesSwitch.setAttribute("aria-checked", "true");
  const updatesSwitchThumb = el("span", "ui-switch-thumb");
  updatesSwitchThumb.setAttribute("aria-hidden", "true");
  updatesSwitch.append(updatesSwitchThumb);
  updatesSwitch.addEventListener("click", () => {
    const currentlyOn = updatesSwitch.getAttribute("aria-checked") === "true";
    actions.onToggleAutoCheckUpdates(!currentlyOn);
  });

  updatesRow.append(updatesInfo, updatesSwitch);
  updatesWrap.append(updatesRow);
  advBody.append(updatesWrap);

  // 3. Local proxy (Unix only — hidden on Windows)
  const proxyWrap = el("div", "adv-sep");
  const proxyRow = el("div", "proxy-ctrl-row");
  const proxyInfo = el("div", "proxy-ctrl-info");
  const proxyHdr = el("div", "sec-h proxy-ctrl-hdr");
  proxyHdr.append(el("h3", "sec-t", "Local proxy"));
  const proxyBadge = el("span", "tag tag-ok", "Active");
  proxyHdr.append(proxyBadge);
  const proxySub = el("div", "opt-sub");
  proxyInfo.append(proxyHdr, proxySub);

  const recheckProxyBtn = el("button", "btn btn-sm proxy-ctrl-btn", "Re-check");
  recheckProxyBtn.type = "button";
  recheckProxyBtn.hidden = true;
  recheckProxyBtn.addEventListener("click", () => actions.onRecheckIntegration());

  const disableProxyBtn = el(
    "button",
    "btn btn-sm btn-danger-outline proxy-ctrl-btn",
    "Disable proxy",
  );
  disableProxyBtn.type = "button";
  disableProxyBtn.hidden = true;
  disableProxyBtn.addEventListener("click", () => actions.onOpenDisableProxyConfirm());

  const enableProxyBtn = el("button", "btn btn-primary btn-sm proxy-ctrl-btn", "Re-enable proxy");
  enableProxyBtn.type = "button";
  enableProxyBtn.hidden = true;
  enableProxyBtn.addEventListener("click", () => actions.onEnableProxy());

  proxyRow.append(proxyInfo, recheckProxyBtn, disableProxyBtn, enableProxyBtn);
  proxyWrap.append(proxyRow);

  // Inline 2-click Disable proxy confirm row
  const disableConfirmRow = el("div", "confirm-row");
  disableConfirmRow.hidden = true;
  const disableConfirmText = el(
    "span",
    null,
    "Disable local proxy? Models won't load after you reopen Antigravity.",
  );
  disableConfirmRow.append(disableConfirmText);
  const confirmDisableBtn = el("button", "btn btn-danger-solid btn-sm", "Confirm disable");
  confirmDisableBtn.type = "button";
  confirmDisableBtn.addEventListener("click", () => actions.onDisableProxy());
  const cancelDisableBtn = el("button", "btn btn-sm", "Cancel");
  cancelDisableBtn.type = "button";
  cancelDisableBtn.addEventListener("click", () => actions.onCancelDisableProxy());
  disableConfirmRow.append(confirmDisableBtn, cancelDisableBtn);
  proxyWrap.append(disableConfirmRow);

  advBody.append(proxyWrap);

  const advFeedbackEl = el("div", "status-line");
  advFeedbackEl.setAttribute("role", "status");
  advFeedbackEl.hidden = true;
  advBody.append(advFeedbackEl);

  advDetails.append(advBody);

  let forceOpenMode = false;

  const update = (state: AppState, writeBusy: boolean): void => {
    const snap = state.snapshot;
    const platform = snap?.platform ?? "macos";
    const hostSurface = snap?.host_surface ?? "desktop_sidecar";
    const canCall = state.connected && !state.standalone;

    const targetOpen = forceOpenMode ? true : state.advOpen;
    if (advDetails.open !== targetOpen) {
      advDetails.open = targetOpen;
    }
    advHintEl.textContent =
      platform === "windows"
        ? "Plan \u00b7 Updates"
        : "Plan \u00b7 Updates \u00b7 Local proxy";

    // Antigravity plan radio cards
    const planMode = snap?.account_plan.mode ?? "auto";
    const resolvedLabel = formatResolvedPlanLabel(snap?.account_plan.resolved ?? null);
    for (const [id, entry] of planRows.entries()) {
      const selected = planMode === id;
      entry.input.checked = selected;
      entry.input.disabled = !canCall || writeBusy;
      if (entry.resolvedBadge) {
        if (resolvedLabel) {
          entry.resolvedBadge.textContent = resolvedLabel;
          entry.resolvedBadge.hidden = false;
        } else {
          entry.resolvedBadge.hidden = true;
        }
      }
    }

    // Auto-check for updates toggle (hidden in Detail mode where Level 1 owns this switch)
    updatesWrap.hidden = forceOpenMode;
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
    updatesSub.textContent = envDisabled
      ? "Disabled by environment variable"
      : "Checks hourly while running";
    updatesSwitch.setAttribute("aria-checked", String(autoCheckEnabled));
    updatesSwitch.disabled = !canCall || writeBusy || envDisabled;

    // Local proxy section (Unix only)
    const isWindows = platform === "windows";
    const li = snap?.launcher_integration ?? null;
    proxyWrap.hidden = !snap || isWindows || li?.state === "unsupported";

    if (proxyWrap.hidden) {
      proxySub.textContent = "";
      recheckProxyBtn.hidden = true;
      disableProxyBtn.hidden = true;
      enableProxyBtn.hidden = true;
      disableConfirmRow.hidden = true;
    } else {
      const isManual = li?.state === "manual_required";
      const isEnabled = li?.enabled === true;
      const isHybrid = li?.hybrid_active === true;

      disableConfirmText.textContent =
        hostSurface === "hub_sidecar"
          ? "Disable local proxy? Models won't load after you restart agy --hub."
          : hostSurface === "standalone_browser"
            ? "Disable local proxy? Models won't load in your next agy session."
            : "Disable local proxy? Models won't load after you reopen Antigravity.";

      if (isManual) {
        proxyBadge.className = "tag tag-warn";
        proxyBadge.textContent = "Manual";
        proxySub.textContent =
          "Your shell profile is symlinked \u2014 follow the manual step in the banner above.";
        recheckProxyBtn.hidden = false;
        recheckProxyBtn.disabled = !canCall || state.refreshing || writeBusy;
        disableProxyBtn.hidden = true;
        enableProxyBtn.hidden = true;
        disableConfirmRow.hidden = true;
      } else if (isEnabled) {
        proxyBadge.className = isHybrid ? "tag tag-ok" : "tag tag-warn";
        proxyBadge.textContent = isHybrid
          ? "Active"
          : hostSurface === "hub_sidecar"
            ? "Restart agy --hub"
            : hostSurface === "standalone_browser"
              ? "Start new agy session"
              : "Reopen Antigravity";
        proxySub.textContent =
          hostSurface === "hub_sidecar"
            ? "Not recommended to disable \u2014 agy --hub needs the local proxy to load your enabled models."
            : hostSurface === "standalone_browser"
              ? "Not recommended to disable \u2014 agy and Antigravity need the local proxy to load your enabled models."
              : "Not recommended to disable \u2014 Antigravity needs the local proxy to load your enabled models.";
        recheckProxyBtn.hidden = true;
        disableProxyBtn.hidden = state.disableProxyConfirmOpen;
        disableProxyBtn.disabled = !canCall || writeBusy;
        enableProxyBtn.hidden = true;
        disableConfirmRow.hidden = !state.disableProxyConfirmOpen;
        confirmDisableBtn.textContent = state.updatingIntegration
          ? "Disabling\u2026"
          : "Confirm disable";
        confirmDisableBtn.disabled = !canCall || writeBusy;
        cancelDisableBtn.disabled = writeBusy;
      } else {
        proxyBadge.className = "tag tag-warn";
        proxyBadge.textContent = "Disabled";
        const disabledHybridSub =
          hostSurface === "hub_sidecar"
            ? "Enabled models still work in this session, but won't load after you restart agy --hub."
            : hostSurface === "standalone_browser"
              ? "Enabled models still work in this session, but won't load in your next agy session."
              : "Enabled models still work in this session, but won't load after you reopen Antigravity.";
        proxySub.textContent = isHybrid
          ? disabledHybridSub
          : `Local proxy is disabled. Re-enable it, then ${quitReopenSentence(platform, hostSurface)} to use your models.`;
        recheckProxyBtn.hidden = true;
        disableProxyBtn.hidden = true;
        enableProxyBtn.hidden = false;
        enableProxyBtn.textContent = state.updatingIntegration
          ? "Re-enabling\u2026"
          : "Re-enable proxy";
        enableProxyBtn.disabled = !canCall || writeBusy;
        disableConfirmRow.hidden = true;
      }
    }

    if (state.advFeedback) {
      advFeedbackEl.className = `status-line ${state.advFeedback.tone}`;
      advFeedbackEl.textContent = state.advFeedback.text;
      advFeedbackEl.hidden = false;
    } else {
      advFeedbackEl.hidden = true;
    }
  };

  return {
    root: advDetails,
    update,
    setForceOpen: (forceOpen: boolean) => {
      forceOpenMode = forceOpen;
      advDetails.classList.toggle("is-detail-flat", forceOpen);
      updatesWrap.hidden = forceOpen;
      if (forceOpen) {
        advDetails.open = true;
      }
    },
  };
}
