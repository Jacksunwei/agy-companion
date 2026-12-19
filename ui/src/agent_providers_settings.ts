import type { AgentProvidersSettingsActions } from "./agent_providers_actions.ts";
import { defaultAgentProvidersConfig } from "./agent_providers_decoders.ts";
import { el } from "./dom.ts";
import { createApiKeySection } from "./provider_card.ts";
import type {
  AgentHarnessRuntimeStatus,
  AgentMode,
  AgentProviderId,
  AppState,
  InlineFeedback,
  RedactedAgentHarnessConfig,
} from "./types.ts";

export interface AgentProvidersSectionController {
  kicker: HTMLElement;
  description: HTMLElement;
  stack: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
  clearGrokBuildKeyInputDom: () => void;
  focusGrokBuildKeyInput: () => void;
  destroy: () => void;
}

const GROK_KEY_PORTAL_URL = "https://grok.com/dashboard/api-keys";
const GROK_KEY_PORTAL_DISPLAY = "grok.com/dashboard/api-keys";

function capitalizeWord(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1).toLowerCase();
}

function createAgentControlsRow(
  id: AgentProviderId,
  title: string,
  actions: AgentProvidersSettingsActions,
): {
  root: HTMLElement;
  update: (
    cfg: RedactedAgentHarnessConfig,
    canCall: boolean,
    writeBusy: boolean,
  ) => void;
} {
  const row = el("div", "divider agent-ctrl-row");
  row.hidden = true;

  const modeWrap = el("div", "agent-mode-wrap");
  const modeLabel = el("span", "agent-ctrl-lbl", "Default mode");
  const seg = el("div", "pill-seg");
  seg.setAttribute("role", "group");
  seg.setAttribute("aria-label", `${title} default mode`);

  const planBtn = el("button", null, "Plan");
  planBtn.type = "button";
  planBtn.dataset.mode = "plan";
  planBtn.setAttribute("aria-pressed", "true");
  planBtn.addEventListener("click", () => {
    if (!planBtn.disabled && currentMode !== "plan") {
      actions.onChangeDefaultMode(id, "plan");
    }
  });

  const agentBtn = el("button", null, "Agent");
  agentBtn.type = "button";
  agentBtn.dataset.mode = "agent";
  agentBtn.setAttribute("aria-pressed", "false");
  agentBtn.addEventListener("click", () => {
    if (!agentBtn.disabled && currentMode !== "agent") {
      actions.onChangeDefaultMode(id, "agent");
    }
  });

  seg.append(planBtn, agentBtn);
  modeWrap.append(modeLabel, seg);

  const modelWrap = el("div", "agent-model-wrap");
  const modelInputId = `agent-${id}-default-model`;
  const modelLabel = el("label", "agent-ctrl-lbl", "Model");
  modelLabel.setAttribute("for", modelInputId);
  const modelInput = el("input", "inp mono agent-model-inp");
  modelInput.id = modelInputId;
  modelInput.type = "text";
  modelInput.autocomplete = "off";
  modelInput.spellcheck = false;
  modelInput.placeholder = "Harness default";
  modelInput.setAttribute("aria-label", `${title} default model`);

  const modelSaveBtn = el("button", "btn btn-sm", "Save");
  modelSaveBtn.type = "button";
  modelSaveBtn.disabled = true;

  let currentMode: AgentMode = "plan";
  let savedModel = "";
  let modelDraft = "";
  let modelTouched = false;
  let lastCanCall = false;
  let lastWriteBusy = false;

  const syncSaveBtn = (): void => {
    const dirty = modelDraft.trim() !== savedModel;
    modelSaveBtn.disabled = !lastCanCall || lastWriteBusy || !dirty;
  };

  const commitModel = (): void => {
    if (modelSaveBtn.disabled) return;
    actions.onSaveDefaultModel(id, modelDraft.trim() || null);
  };

  modelInput.addEventListener("input", () => {
    modelDraft = modelInput.value;
    modelTouched = true;
    syncSaveBtn();
  });
  modelInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      commitModel();
    }
  });
  modelSaveBtn.addEventListener("click", () => {
    commitModel();
  });

  modelWrap.append(modelLabel, modelInput, modelSaveBtn);
  row.append(modeWrap, modelWrap);

  const update = (
    cfg: RedactedAgentHarnessConfig,
    canCall: boolean,
    writeBusy: boolean,
  ): void => {
    row.hidden = !cfg.enabled;
    currentMode = cfg.default_mode;
    lastCanCall = canCall;
    lastWriteBusy = writeBusy;

    planBtn.setAttribute("aria-pressed", String(cfg.default_mode === "plan"));
    agentBtn.setAttribute("aria-pressed", String(cfg.default_mode === "agent"));
    planBtn.disabled = !canCall || writeBusy;
    agentBtn.disabled = !canCall || writeBusy;

    const prevSaved = savedModel;
    savedModel = (cfg.default_model ?? "").trim();
    if (
      document.activeElement !== modelInput &&
      (modelDraft === prevSaved || !modelTouched)
    ) {
      modelDraft = savedModel;
      modelInput.value = savedModel;
      modelTouched = false;
    }
    modelInput.disabled = !canCall || writeBusy;
    syncSaveBtn();
  };

  return { root: row, update };
}

function formatCliStatusPill(
  id: "codex" | "claude",
  status: AgentHarnessRuntimeStatus | null,
): { tagClass: string; dotClass: string; dotHidden: boolean; text: string } {
  if (!status) {
    return { tagClass: "tag", dotClass: "sdot", dotHidden: true, text: "Checking\u2026" };
  }
  if (!status.cli_found) {
    return { tagClass: "tag tag-warn", dotClass: "sdot warn", dotHidden: false, text: "CLI not found" };
  }
  if (!status.authenticated) {
    return { tagClass: "tag tag-warn", dotClass: "sdot warn", dotHidden: false, text: "Not signed in" };
  }
  if (id === "codex") {
    const label =
      status.auth_source === "chatgpt_oauth"
        ? "Ready \u00b7 ChatGPT"
        : status.auth_source === "api_key"
          ? "Ready \u00b7 API key"
          : "Ready";
    return { tagClass: "tag tag-ok", dotClass: "sdot ok", dotHidden: false, text: label };
  }
  const plan = status.plan_hint ? capitalizeWord(status.plan_hint) : "";
  const label = plan
    ? `Ready \u00b7 ${plan}`
    : status.auth_source === "claude_subscription"
      ? "Ready \u00b7 Claude"
      : "Ready";
  return { tagClass: "tag tag-ok", dotClass: "sdot ok", dotHidden: false, text: label };
}

function formatCliSubtitle(
  id: "codex" | "claude",
  status: AgentHarnessRuntimeStatus | null,
  loggingIn = false,
): string {
  if (!status) {
    return id === "codex"
      ? "Checking local Codex CLI & login status\u2026"
      : "Checking local Claude Code CLI & auth status\u2026";
  }
  if (!status.cli_found) {
    return id === "codex"
      ? "Install Codex CLI (@openai/codex) and run codex login."
      : "Install Claude Code CLI and run claude auth login.";
  }
  if (!status.authenticated) {
    if (loggingIn) {
      return "Complete sign-in in your browser\u2026";
    }
    const ver = status.cli_version ? `CLI ${status.cli_version} \u00b7 ` : "";
    const slash = id === "codex" ? "/codex" : "/claude";
    return `${ver}Sign in to use ${slash}.`;
  }
  const parts: string[] = [];
  if (status.cli_version) parts.push(`CLI ${status.cli_version}`);
  if (id === "codex" && status.plan_hint) {
    parts.push(capitalizeWord(status.plan_hint));
  } else if (id === "claude" && status.auth_source) {
    parts.push(
      status.auth_source === "claude_subscription" ? "Subscription" : status.auth_source,
    );
  }
  if (status.account_hint) parts.push(status.account_hint);
  if (parts.length > 0) {
    return parts.join(" \u00b7 ");
  }
  return id === "codex" ? "Codex CLI ready" : "Claude Code ready";
}

function createCliAgentCard(
  id: "codex" | "claude",
  title: string,
  slashCmd: string,
  actions: AgentProvidersSettingsActions,
): {
  root: HTMLElement;
  update: (
    cfg: RedactedAgentHarnessConfig,
    status: AgentHarnessRuntimeStatus | null,
    feedback: InlineFeedback | null,
    testing: boolean,
    loggingIn: boolean,
    canCall: boolean,
    writeBusy: boolean,
  ) => void;
} {
  const card = el("section", "card prov-card");
  card.setAttribute("data-agent-provider", id);

  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  const titleEl = el("h3", "prov-title", title);
  titleEl.id = `agent-${id}-title`;
  const slashTag = el("span", "tag tag-xs mono", slashCmd);

  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot");
  statusDot.hidden = true;
  const statusText = el("span", null, "Checking\u2026");
  statusTag.append(statusDot, statusText);

  const inlineStatus = el("span", "prov-inline-status");
  inlineStatus.setAttribute("role", "status");
  inlineStatus.hidden = true;

  provId.append(titleEl, slashTag, statusTag, inlineStatus);

  const provActions = el("div", "prov-actions");
  const signInBtn = el("button", "btn btn-sm btn-primary", "Sign in");
  signInBtn.type = "button";
  signInBtn.hidden = true;
  signInBtn.disabled = true;
  signInBtn.addEventListener("click", () => actions.onLoginProvider(id));

  const testBtn = el("button", "btn btn-sm", "Test");
  testBtn.type = "button";
  testBtn.disabled = true;
  testBtn.addEventListener("click", () => actions.onTestProvider(id));

  const enableSwitch = el("button", "ui-switch is-ok");
  enableSwitch.id = `agent-${id}-enable-switch`;
  enableSwitch.type = "button";
  enableSwitch.setAttribute("role", "switch");
  enableSwitch.setAttribute("aria-labelledby", titleEl.id);
  enableSwitch.setAttribute("aria-checked", "false");
  enableSwitch.append(el("span", "ui-switch-thumb"));

  let currentEnabled = false;
  enableSwitch.addEventListener("click", () => {
    if (!enableSwitch.disabled) {
      actions.onToggleEnabled(id, !currentEnabled);
    }
  });

  provActions.append(signInBtn, testBtn, enableSwitch);
  hdr.append(provId, provActions);
  card.append(hdr);

  const subtitleEl = el("div", "opt-sub agent-sub", "");
  card.append(subtitleEl);

  const controls = createAgentControlsRow(id, title, actions);
  card.append(controls.root);

  const errEl = el("div", "status-line err");
  errEl.setAttribute("role", "status");
  errEl.hidden = true;
  card.append(errEl);

  const update = (
    cfg: RedactedAgentHarnessConfig,
    status: AgentHarnessRuntimeStatus | null,
    feedback: InlineFeedback | null,
    testing: boolean,
    loggingIn: boolean,
    canCall: boolean,
    writeBusy: boolean,
  ): void => {
    currentEnabled = cfg.enabled;

    const pill = formatCliStatusPill(id, status);
    statusTag.className = pill.tagClass;
    statusDot.className = pill.dotClass;
    statusDot.hidden = pill.dotHidden;
    statusText.textContent = pill.text;

    subtitleEl.textContent = formatCliSubtitle(id, status, loggingIn);

    enableSwitch.setAttribute("aria-checked", String(cfg.enabled));
    enableSwitch.disabled = !canCall || writeBusy;

    const showSignIn = Boolean(status && status.cli_found && !status.authenticated);
    signInBtn.hidden = !showSignIn && !loggingIn;
    signInBtn.textContent = loggingIn ? "Signing in\u2026" : "Sign in";
    signInBtn.disabled = !canCall || writeBusy || testing || loggingIn;

    testBtn.textContent = testing ? "Testing\u2026" : "Test";
    testBtn.disabled = !canCall || writeBusy || testing || loggingIn;

    if (feedback && feedback.text.length > 0) {
      if (feedback.tone === "err") {
        inlineStatus.hidden = true;
        errEl.textContent = feedback.text;
        errEl.hidden = false;
      } else {
        inlineStatus.className = `prov-inline-status ${feedback.tone}`;
        inlineStatus.textContent = feedback.text;
        inlineStatus.hidden = false;
        errEl.hidden = true;
      }
    } else {
      inlineStatus.hidden = true;
      errEl.hidden = true;
    }

    controls.update(cfg, canCall, writeBusy);
  };

  return { root: card, update };
}

function canOneClickInstallGrokRuntime(status: AgentHarnessRuntimeStatus | null): boolean {
  if (!status || !status.cli_found || status.runtime_ready) {
    return false;
  }
  if (status.error && status.error.includes("Node.js >= 22.13 is required")) {
    return false;
  }
  return true;
}

export function createAgentProvidersSection(
  actions: AgentProvidersSettingsActions,
): AgentProvidersSectionController {
  const kicker = el("h2", "sec-kicker", "Agent providers");
  const description = el(
    "p",
    "opt-sub agent-sec-sub",
    "Delegate tasks via /codex, /claude, and /grok-build slash commands from Antigravity",
  );
  const stack = el("div", "agent-provider-stack");

  const codexCard = createCliAgentCard("codex", "Codex CLI", "/codex", actions);
  const claudeCard = createCliAgentCard("claude", "Claude Code", "/claude", actions);

  // Card 3: Grok Build (createApiKeySection + runtime status + Install runtime + enable switch)
  const grokSlashTag = el("span", "tag tag-xs mono", "/grok-build");
  const grokRuntimeTag = el("span", "tag");
  const grokRuntimeDot = el("span", "sdot");
  grokRuntimeDot.hidden = true;
  const grokRuntimeTagText = el("span", null, "Checking\u2026");
  grokRuntimeTag.append(grokRuntimeDot, grokRuntimeTagText);

  const grokKeySection = createApiKeySection({
    provider: "grok-build",
    title: "Grok Build",
    inputId: "grok-build-api-key",
    inputLabel: "Grok Build API key",
    unconfiguredPlaceholder: "Paste Grok Build API key (grok_\u2026)",
    replacePlaceholder: "Paste new Grok Build API key",
    confirmClearPrompt: "Remove stored Grok Build API key?",
    configuredFallbackText: "Key saved",
    keyPortalUrl: GROK_KEY_PORTAL_URL,
    keyPortalDisplay: GROK_KEY_PORTAL_DISPLAY,
    getKeyVisibility: "when-editing",
    feedbackTarget: "status-line",
    headerExtras: [grokSlashTag, grokRuntimeTag],
    onOpenExternalUrl: actions.onOpenExternalUrl,
    onDraftChange: actions.onGrokDraftChange,
    onOpenKeyEdit: actions.onOpenGrokKeyEdit,
    onCancelKeyEdit: actions.onCancelGrokKeyEdit,
    onSaveKey: actions.onSaveGrokKey,
    onTestConnection: () => actions.onTestProvider("grok-build"),
    onToggleClearConfirm: actions.onToggleGrokClearConfirm,
    onCancelClear: actions.onCancelGrokClear,
    onClearKey: actions.onClearGrokKey,
  });
  const grokCard = grokKeySection.root;
  grokCard.setAttribute("data-agent-provider", "grok-build");

  const grokEnableSwitch = el("button", "ui-switch is-ok");
  grokEnableSwitch.id = "agent-grok-build-enable-switch";
  grokEnableSwitch.type = "button";
  grokEnableSwitch.setAttribute("role", "switch");
  grokEnableSwitch.setAttribute("aria-label", "Enable Grok Build agent");
  grokEnableSwitch.setAttribute("aria-checked", "false");
  grokEnableSwitch.append(el("span", "ui-switch-thumb"));

  let grokEnabledCurrent = false;
  grokEnableSwitch.addEventListener("click", () => {
    if (!grokEnableSwitch.disabled) {
      actions.onToggleEnabled("grok-build", !grokEnabledCurrent);
    }
  });
  grokCard.querySelector(".prov-actions")?.append(grokEnableSwitch);

  const grokRuntimeRow = el("div", "agent-runtime-row");
  const grokRuntimeSub = el("span", "opt-sub agent-runtime-sub", "Checking Node.js & @cursor/sdk\u2026");
  const grokInstallBtn = el("button", "btn btn-sm", "Install runtime");
  grokInstallBtn.type = "button";
  grokInstallBtn.hidden = true;
  grokInstallBtn.addEventListener("click", () => {
    if (!grokInstallBtn.disabled) {
      actions.onInstallGrokRuntime();
    }
  });
  grokRuntimeRow.append(grokRuntimeSub, grokInstallBtn);

  const grokControls = createAgentControlsRow("grok-build", "Grok Build", actions);
  grokCard.append(grokRuntimeRow, grokControls.root);

  stack.append(codexCard.root, claudeCard.root, grokCard);

  const update = (state: AppState, writeBusy: boolean): void => {
    const snap = state.snapshot;
    const canCall = state.connected && !state.standalone;
    const cfg = snap?.config.agent_providers ?? defaultAgentProvidersConfig();
    const statuses = snap?.agent_providers_status ?? null;
    const overrides = state.agentStatusOverrides ?? {};

    const codexStatus = overrides.codex ?? statuses?.codex ?? null;
    const claudeStatus = overrides.claude ?? statuses?.claude ?? null;
    const grokStatus = overrides["grok-build"] ?? statuses?.grok_build ?? null;

    codexCard.update(
      cfg.codex,
      codexStatus,
      state.agentProviderFeedback?.codex ?? null,
      state.agentProviderTesting === "codex",
      state.agentProviderLoggingIn === "codex",
      canCall,
      writeBusy,
    );
    claudeCard.update(
      cfg.claude,
      claudeStatus,
      state.agentProviderFeedback?.claude ?? null,
      state.agentProviderTesting === "claude",
      state.agentProviderLoggingIn === "claude",
      canCall,
      writeBusy,
    );

    grokEnabledCurrent = cfg.grok_build.enabled;
    grokEnableSwitch.setAttribute("aria-checked", String(cfg.grok_build.enabled));
    grokEnableSwitch.disabled = !canCall || writeBusy;

    grokKeySection.update({
      configured: cfg.grok_build.api_key_configured,
      apiKeyHint: cfg.grok_build.api_key_hint,
      keyEditOpen: state.grokBuildKeyEditOpen === true,
      clearConfirmOpen: state.grokBuildClearConfirmOpen === true,
      canCall,
      writeBusy,
      saving: state.agentProviderBusy === true && state.grokBuildRuntimeInstalling !== true,
      testing: state.agentProviderTesting === "grok-build",
      clearing: state.agentProviderBusy === true && state.grokBuildClearConfirmOpen === true,
      draft: state.grokBuildApiKeyDraft ?? "",
      feedback: state.agentProviderFeedback?.["grok-build"] ?? null,
    });

    if (!grokStatus) {
      grokRuntimeTag.className = "tag";
      grokRuntimeDot.hidden = true;
      grokRuntimeTagText.textContent = "Checking\u2026";
      grokRuntimeSub.textContent = "Checking Node.js & @cursor/sdk\u2026";
    } else if (grokStatus.runtime_ready) {
      grokRuntimeTag.className = "tag tag-ok";
      grokRuntimeDot.className = "sdot ok";
      grokRuntimeDot.hidden = false;
      grokRuntimeTagText.textContent = "Runtime ready";
      const ver = grokStatus.cli_version ? `${grokStatus.cli_version} \u00b7 ` : "";
      const acct = grokStatus.account_hint ? ` \u00b7 ${grokStatus.account_hint}` : "";
      grokRuntimeSub.textContent = `${ver}@cursor/sdk ready${acct}`;
    } else if (!grokStatus.cli_found) {
      grokRuntimeTag.className = "tag tag-warn";
      grokRuntimeDot.className = "sdot warn";
      grokRuntimeDot.hidden = false;
      grokRuntimeTagText.textContent = "Node missing";
      grokRuntimeSub.textContent =
        grokStatus.error ?? "Install Node.js >= 22.13 to run Grok Build.";
    } else {
      grokRuntimeTag.className = "tag tag-warn";
      grokRuntimeDot.className = "sdot warn";
      grokRuntimeDot.hidden = false;
      grokRuntimeTagText.textContent = grokStatus.error?.includes("Node.js >= 22.13 is required")
        ? "Node too old"
        : "SDK missing";
      const ver = grokStatus.cli_version ? `${grokStatus.cli_version} \u00b7 ` : "";
      grokRuntimeSub.textContent = `${ver}${grokStatus.error ?? "@cursor/sdk runtime is not installed"}`;
    }

    const showInstall = canOneClickInstallGrokRuntime(grokStatus);
    const installing = state.grokBuildRuntimeInstalling === true;
    grokInstallBtn.hidden = !showInstall && !installing;
    grokInstallBtn.textContent = installing ? "Installing\u2026" : "Install runtime";
    grokInstallBtn.disabled = !canCall || writeBusy || installing;

    grokControls.update(cfg.grok_build, canCall, writeBusy);
  };

  return {
    kicker,
    description,
    stack,
    update,
    clearGrokBuildKeyInputDom: () => grokKeySection.clearKeyInputDom(),
    focusGrokBuildKeyInput: () => grokKeySection.focusKeyInput(),
    destroy: () => {},
  };
}
