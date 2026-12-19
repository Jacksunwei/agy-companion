import {
  parseLoginAgentProviderPayload,
  parseSetupGrokBuildRuntimePayload,
  parseTestAgentProviderPayload,
  validateGrokBuildApiKey,
} from "./agent_providers_decoders.ts";
import { parseSettingsSnapshot } from "./decoders.ts";
import {
  FEEDBACK_AUTO_DISMISS_MS,
  createAutoDismissTimer,
  isWriteInFlight,
} from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import type {
  AgentHarnessRuntimeStatus,
  AgentHarnessSettingsPatch,
  AgentMode,
  AgentProviderId,
  AppState,
  GrokBuildSettingsPatch,
  InlineFeedback,
  SaveSettingsArgs,
  SettingsSnapshot,
} from "./types.ts";

export interface AgentProvidersSettingsActions {
  onToggleEnabled: (id: AgentProviderId, enabled: boolean) => void;
  onChangeDefaultMode: (id: AgentProviderId, mode: AgentMode) => void;
  onSaveDefaultModel: (id: AgentProviderId, model: string | null) => void;
  onTestProvider: (id: AgentProviderId) => void;
  onLoginProvider: (id: "codex" | "claude") => void;
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onGrokDraftChange: (draft: string) => void;
  onOpenGrokKeyEdit: () => void;
  onCancelGrokKeyEdit: () => void;
  onSaveGrokKey: () => void;
  onToggleGrokClearConfirm: () => void;
  onCancelGrokClear: () => void;
  onClearGrokKey: () => void;
  onInstallGrokRuntime: () => void;
}

export interface AgentProvidersActionsDeps {
  state: AppState;
  isDestroyed: () => boolean;
  callTool: <K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ) => Promise<SidecarApiOutcome<T>>;
  applySnapshot: (snap: SettingsSnapshot) => void;
  recordSidecarSuccess: () => void;
  recordSidecarFailure: (outcome: { status?: number; networkError?: boolean }) => void;
  updateSettingsViews: () => void;
  renderAll: () => void;
  openExternalUrl: (url: string, displayUrl: string) => Promise<void>;
  clearGrokKeyInputDom: () => void;
  focusGrokKeyInput: () => void;
}

export interface AgentProvidersActionsController extends AgentProvidersSettingsActions {
  onSnapshotApplied: (prevSnap: SettingsSnapshot | null, nextSnap: SettingsSnapshot) => void;
  clearTimers: () => void;
}

function patchKeyForProvider(id: AgentProviderId): "codex" | "claude" | "grok_build" {
  if (id === "grok-build") return "grok_build";
  return id;
}

export function createAgentProvidersActions(
  deps: AgentProvidersActionsDeps,
): AgentProvidersActionsController {
  const { state } = deps;
  const feedbackTimers: Record<AgentProviderId, ReturnType<typeof createAutoDismissTimer>> = {
    codex: createAutoDismissTimer(),
    claude: createAutoDismissTimer(),
    "grok-build": createAutoDismissTimer(),
  };

  function getFeedback(id: AgentProviderId): InlineFeedback | null {
    return state.agentProviderFeedback?.[id] ?? null;
  }

  function setFeedback(
    id: AgentProviderId,
    feedback: InlineFeedback | null,
    autoDismissMs?: number,
  ): void {
    feedbackTimers[id].cancel();
    if (!state.agentProviderFeedback) {
      state.agentProviderFeedback = {};
    }
    state.agentProviderFeedback[id] = feedback;
    if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
      feedbackTimers[id].schedule(autoDismissMs, () => {
        if (state.agentProviderFeedback?.[id] === feedback) {
          state.agentProviderFeedback[id] = null;
          deps.updateSettingsViews();
        }
      });
    }
  }

  function updateCachedStatus(id: AgentProviderId, status: AgentHarnessRuntimeStatus): void {
    if (!state.agentStatusOverrides) {
      state.agentStatusOverrides = {};
    }
    state.agentStatusOverrides[id] = status;
    if (state.snapshot?.agent_providers_status) {
      const key = patchKeyForProvider(id);
      state.snapshot = {
        ...state.snapshot,
        agent_providers_status: {
          ...state.snapshot.agent_providers_status,
          [key]: status,
          checked_at_ms: Date.now(),
        },
      };
    }
  }

  async function saveAgentPatch(
    id: AgentProviderId,
    patch: AgentHarnessSettingsPatch | GrokBuildSettingsPatch,
    opts: {
      feedbackText?: string | null;
      feedbackTone?: "ok" | "warn";
      clearGrokDraft?: boolean;
      closeGrokEdit?: boolean;
      closeGrokClearConfirm?: boolean;
    } = {},
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.agentProviderBusy = true;
    setFeedback(id, null);
    deps.updateSettingsViews();

    const key = patchKeyForProvider(id);
    const args: SaveSettingsArgs = {
      agent_providers: { [key]: patch },
    };
    const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
    state.agentProviderBusy = false;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      deps.recordSidecarSuccess();
      state.snapshotEpoch += 1;
      if (opts.clearGrokDraft) {
        state.grokBuildApiKeyDraft = "";
        deps.clearGrokKeyInputDom();
      }
      if (opts.closeGrokEdit) {
        state.grokBuildKeyEditOpen = false;
      }
      if (opts.closeGrokClearConfirm) {
        state.grokBuildClearConfirmOpen = false;
      }
      if (opts.feedbackText) {
        setFeedback(
          id,
          { tone: opts.feedbackTone ?? "ok", text: opts.feedbackText },
          FEEDBACK_AUTO_DISMISS_MS,
        );
      }
      deps.applySnapshot(outcome.data);
    } else {
      deps.recordSidecarFailure(outcome);
      setFeedback(id, { tone: "err", text: outcome.error });
      deps.renderAll();
    }
  }

  async function testProvider(id: AgentProviderId): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      state.agentProviderTesting != null ||
      isWriteInFlight(state)
    ) {
      return;
    }
    const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing\u2026" };
    state.agentProviderTesting = id;
    setFeedback(id, pendingFeedback);
    deps.updateSettingsViews();

    const outcome = await deps.callTool(
      "test_agent_provider",
      { provider: id },
      parseTestAgentProviderPayload,
    );
    state.agentProviderTesting = null;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      deps.recordSidecarSuccess();
      updateCachedStatus(id, outcome.data.status);
      if (getFeedback(id) === pendingFeedback) {
        setFeedback(
          id,
          {
            tone: outcome.data.ok ? "ok" : "err",
            text: outcome.data.message,
          },
          outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
        );
      }
    } else {
      deps.recordSidecarFailure(outcome);
      if (getFeedback(id) === pendingFeedback) {
        setFeedback(id, { tone: "err", text: outcome.error });
      }
    }
    deps.updateSettingsViews();
  }

  async function loginProvider(id: "codex" | "claude"): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      state.agentProviderLoggingIn != null ||
      state.agentProviderTesting != null ||
      isWriteInFlight(state)
    ) {
      return;
    }
    const pendingFeedback: InlineFeedback = {
      tone: "info",
      text: "Complete sign-in in your browser\u2026",
    };
    state.agentProviderLoggingIn = id;
    setFeedback(id, pendingFeedback);
    deps.updateSettingsViews();

    const outcome = await deps.callTool(
      "login_agent_provider",
      { provider: id },
      parseLoginAgentProviderPayload,
    );
    state.agentProviderLoggingIn = null;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      deps.recordSidecarSuccess();
      updateCachedStatus(id, outcome.data.status);
      if (getFeedback(id) === pendingFeedback) {
        setFeedback(
          id,
          {
            tone: outcome.data.ok ? "ok" : "err",
            text: outcome.data.message,
          },
          outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
        );
      }
    } else {
      deps.recordSidecarFailure(outcome);
      if (getFeedback(id) === pendingFeedback) {
        setFeedback(id, { tone: "err", text: outcome.error });
      }
    }
    deps.updateSettingsViews();
  }

  async function installGrokRuntime(): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    const pendingFeedback: InlineFeedback = {
      tone: "info",
      text: "Installing @cursor/sdk\u2026",
    };
    state.snapshotEpoch += 1;
    state.agentProviderBusy = true;
    state.grokBuildRuntimeInstalling = true;
    setFeedback("grok-build", pendingFeedback);
    deps.updateSettingsViews();

    const outcome = await deps.callTool(
      "setup_grok_build_runtime",
      {},
      parseSetupGrokBuildRuntimePayload,
    );
    state.agentProviderBusy = false;
    state.grokBuildRuntimeInstalling = false;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      deps.recordSidecarSuccess();
      state.snapshotEpoch += 1;
      updateCachedStatus("grok-build", outcome.data.status);
      setFeedback(
        "grok-build",
        {
          tone: outcome.data.ok ? "ok" : "err",
          text: outcome.data.message,
        },
        outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
      );
      deps.updateSettingsViews();
    } else {
      deps.recordSidecarFailure(outcome);
      setFeedback("grok-build", { tone: "err", text: outcome.error });
      deps.renderAll();
    }
  }

  return {
    onToggleEnabled: (id, enabled) => {
      void saveAgentPatch(
        id,
        { enabled },
        {
          feedbackText: enabled ? "Enabled" : "Turned off",
          feedbackTone: enabled ? "ok" : "warn",
        },
      );
    },
    onChangeDefaultMode: (id, mode) => {
      void saveAgentPatch(
        id,
        { default_mode: mode },
        { feedbackText: `Default mode: ${mode === "agent" ? "Agent" : "Plan"}` },
      );
    },
    onSaveDefaultModel: (id, model) => {
      const cleaned = model?.trim() || null;
      void saveAgentPatch(
        id,
        { default_model: cleaned },
        { feedbackText: cleaned ? `Model set to ${cleaned}` : "Model reset to default" },
      );
    },
    onTestProvider: (id) => {
      void testProvider(id);
    },
    onLoginProvider: (id) => {
      void loginProvider(id);
    },
    onOpenExternalUrl: (url, displayUrl) => {
      void deps.openExternalUrl(url, displayUrl);
    },
    onGrokDraftChange: (draft) => {
      state.grokBuildApiKeyDraft = draft;
      if (getFeedback("grok-build")?.tone === "err") {
        setFeedback("grok-build", null);
      }
      deps.updateSettingsViews();
    },
    onOpenGrokKeyEdit: () => {
      state.grokBuildKeyEditOpen = true;
      state.grokBuildClearConfirmOpen = false;
      state.grokBuildApiKeyDraft = "";
      deps.clearGrokKeyInputDom();
      setFeedback("grok-build", null);
      deps.updateSettingsViews();
      deps.focusGrokKeyInput();
    },
    onCancelGrokKeyEdit: () => {
      state.grokBuildKeyEditOpen = false;
      state.grokBuildApiKeyDraft = "";
      deps.clearGrokKeyInputDom();
      setFeedback("grok-build", null);
      deps.updateSettingsViews();
    },
    onSaveGrokKey: () => {
      if (!state.connected || state.standalone || isWriteInFlight(state)) return;
      const draft = state.grokBuildApiKeyDraft ?? "";
      const validationErr = validateGrokBuildApiKey(draft);
      if (validationErr) {
        setFeedback("grok-build", { tone: "err", text: validationErr });
        deps.updateSettingsViews();
        return;
      }
      void saveAgentPatch(
        "grok-build",
        { api_key: { set: draft.trim() } },
        {
          feedbackText: "Key saved",
          clearGrokDraft: true,
          closeGrokEdit: true,
          closeGrokClearConfirm: true,
        },
      );
    },
    onToggleGrokClearConfirm: () => {
      const opening = !(state.grokBuildClearConfirmOpen === true);
      state.grokBuildClearConfirmOpen = opening;
      if (opening) {
        // Charter C3: wipe any stale draft from memory & DOM before confirming Clear.
        state.grokBuildApiKeyDraft = "";
        deps.clearGrokKeyInputDom();
      }
      setFeedback("grok-build", null);
      deps.updateSettingsViews();
    },
    onCancelGrokClear: () => {
      state.grokBuildClearConfirmOpen = false;
      deps.updateSettingsViews();
    },
    onClearGrokKey: () => {
      void saveAgentPatch(
        "grok-build",
        { api_key: "clear" },
        {
          feedbackText: "Key cleared",
          feedbackTone: "warn",
          clearGrokDraft: true,
          closeGrokEdit: true,
          closeGrokClearConfirm: true,
        },
      );
    },
    onInstallGrokRuntime: () => {
      void installGrokRuntime();
    },
    onSnapshotApplied: (prevSnap, nextSnap) => {
      const wasGrokConfigured =
        prevSnap?.config.agent_providers?.grok_build.api_key_configured === true;
      const isGrokConfigured =
        nextSnap.config.agent_providers?.grok_build.api_key_configured === true;
      if (!isGrokConfigured) {
        state.grokBuildKeyEditOpen = false;
        state.grokBuildClearConfirmOpen = false;
        if (wasGrokConfigured) {
          state.grokBuildApiKeyDraft = "";
          deps.clearGrokKeyInputDom();
        }
      }
      if (nextSnap.agent_providers_status) {
        state.agentStatusOverrides = {};
      }
    },
    clearTimers: () => {
      feedbackTimers.codex.cancel();
      feedbackTimers.claude.cancel();
      feedbackTimers["grok-build"].cancel();
    },
  };
}
