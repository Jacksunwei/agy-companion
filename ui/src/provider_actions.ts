import {
  CURATED_CODEX_MODEL_CATALOG,
  CURATED_MODEL_CATALOG,
  CURATED_OLLAMA_MODEL_CATALOG,
  CURATED_OPENROUTER_MODEL_CATALOG,
  DEFAULT_CODEX_COMPACTION_WINDOW,
  DEFAULT_ENABLED_CODEX_MODELS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
  formatCodexCompactionLabel,
} from "./catalogs.ts";
import type { CodexSettingsActions } from "./codex_settings.ts";
import {
  parseGetOpenRouterKeyResult,
  parseGetOpenRouterModelsResult,
  parseSettingsSnapshot,
  parseStartCodexLoginPayload,
  parseTestConnectionPayload,
  validateApiKey,
} from "./decoders.ts";
import { copyTextWithFallback } from "./dom.ts";
import {
  createOllamaLocalActions,
  type OllamaLocalSettingsActions,
} from "./ollama_local_settings.ts";
import type { OpenRouterSettingsActions } from "./openrouter_settings.ts";
import {
  dedupeNormalizedModelIds,
  normalizeOllamaConfigModelId,
  normalizeOpenRouterConfigModelId,
} from "./placeholder_models.ts";
import { setLiveOpenRouterModelPrices } from "./pricing.ts";
import type { ApiKeyProviderActions } from "./provider_card.ts";
import {
  FEEDBACK_AUTO_DISMISS_MS,
  UNHEALTHY_BACKOFF_MS,
  createAutoDismissTimer,
  createCatalogRefreshReminder,
  isWriteInFlight,
  shouldApplyRefresh,
  toggleEnabledModel,
} from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import type {
  AppState,
  CodexSettingsPatch,
  CuratedModelInfo,
  InlineFeedback,
  SaveSettingsArgs,
  SettingsSnapshot,
} from "./types.ts";

export type { ApiKeyProviderActions } from "./provider_card.ts";

export interface ProviderActionSet {
  gemini: ApiKeyProviderActions;
  ollama: ApiKeyProviderActions;
  ollamaLocal: OllamaLocalSettingsActions;
  openrouter: OpenRouterSettingsActions;
  codex: CodexSettingsActions;
}

export interface ProviderActionsDeps {
  state: AppState;
  isDestroyed: () => boolean;
  isPluginHost: boolean;
  callTool: <K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ) => Promise<SidecarApiOutcome<T>>;
  applySnapshot: (snap: SettingsSnapshot) => void;
  recordSidecarSuccess: () => void;
  recordSidecarFailure: (outcome: { status?: number; networkError?: boolean }) => void;
  markPollCompleted: () => void;
  scheduleNextPoll: () => void;
  updateSettingsViews: () => void;
  renderActiveTab: () => void;
  renderAll: () => void;
  showToast: (message: string) => void;
  clearKeyInputDom: (provider: "gemini" | "ollama" | "openrouter" | "codex") => void;
  focusKeyInput: (provider: "gemini" | "ollama" | "openrouter") => void;
}

export interface ProviderActionsController extends ProviderActionSet {
  loadOpenRouterKeyStatus: (forceRefresh: boolean) => Promise<void>;
  loadOpenRouterCatalog: (forceRefresh: boolean) => Promise<void>;
  loadOllamaLocalModels: (forceRefresh: boolean) => Promise<void>;
  openExternalUrl: (url: string, displayUrl: string) => Promise<void>;
  setCodexFeedback: (feedback: InlineFeedback | null, autoDismissMs?: number) => void;
  clearTimers: () => void;
}

type KeyProviderId = "gemini" | "ollama" | "openrouter";
type ModelFeedbackField =
  | "modelFeedback"
  | "codexModelFeedback"
  | "codexCompactionFeedback"
  | "ollamaModelFeedback"
  | "openrouterModelFeedback";

interface KeyProviderDescriptor {
  id: KeyProviderId;
  getDraft: () => string;
  setDraft: (val: string) => void;
  setEditOpen: (open: boolean) => void;
  getClearConfirmOpen: () => boolean;
  setClearConfirmOpen: (open: boolean) => void;
  setSaving: (saving: boolean) => void;
  getTesting: () => boolean;
  setTesting: (testing: boolean) => void;
  setClearing: (clearing: boolean) => void;
  getFeedback: () => InlineFeedback | null;
  setFeedback: (feedback: InlineFeedback | null, autoDismissMs?: number) => void;
  modelFeedbackField: ModelFeedbackField;
  defaultModels: ReadonlyArray<string>;
  catalog: ReadonlyArray<CuratedModelInfo>;
  restoreLabel: string;
  normalizeModelId?: (id: string) => string;
}

export function createProviderActions(deps: ProviderActionsDeps): ProviderActionsController {
  const { state } = deps;

  const keyFeedbackTimer = createAutoDismissTimer();
  const codexFeedbackTimer = createAutoDismissTimer();
  const ollamaKeyFeedbackTimer = createAutoDismissTimer();
  const openrouterKeyFeedbackTimer = createAutoDismissTimer();
  const openrouterCatalogNoteTimer = createAutoDismissTimer();
  const modelFeedbackTimers: Record<ModelFeedbackField, ReturnType<typeof createAutoDismissTimer>> = {
    modelFeedback: createAutoDismissTimer(),
    codexModelFeedback: createAutoDismissTimer(),
    codexCompactionFeedback: createAutoDismissTimer(),
    ollamaModelFeedback: createAutoDismissTimer(),
    openrouterModelFeedback: createAutoDismissTimer(),
  };

  let openrouterCatalogReqId = 0;
  let openrouterKeyReqId = 0;

  function makeFeedbackSetter(
    timer: ReturnType<typeof createAutoDismissTimer>,
    get: () => InlineFeedback | null,
    set: (next: InlineFeedback | null) => void,
  ): (feedback: InlineFeedback | null, autoDismissMs?: number) => void {
    return (feedback, autoDismissMs) => {
      timer.cancel();
      set(feedback);
      if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
        timer.schedule(autoDismissMs, () => {
          if (get() === feedback) {
            set(null);
            deps.updateSettingsViews();
          }
        });
      }
    };
  }

  const setKeyFeedback = makeFeedbackSetter(keyFeedbackTimer, () => state.keyFeedback, (v) => {
    state.keyFeedback = v;
  });
  const setCodexFeedback = makeFeedbackSetter(codexFeedbackTimer, () => state.codexFeedback, (v) => {
    state.codexFeedback = v;
  });
  const setOllamaKeyFeedback = makeFeedbackSetter(ollamaKeyFeedbackTimer, () => state.ollamaKeyFeedback, (v) => {
    state.ollamaKeyFeedback = v;
  });
  const setOpenRouterKeyFeedback = makeFeedbackSetter(
    openrouterKeyFeedbackTimer,
    () => state.openrouterKeyFeedback ?? null,
    (v) => {
      state.openrouterKeyFeedback = v;
    },
  );

  function setOpenRouterCatalogNote(note: string | null, autoDismissMs?: number): void {
    openrouterCatalogNoteTimer.cancel();
    state.openrouterCatalogNote = note;
    if (note !== null && autoDismissMs && autoDismissMs > 0) {
      openrouterCatalogNoteTimer.schedule(autoDismissMs, () => {
        if (state.openrouterCatalogNote === note) {
          state.openrouterCatalogNote = null;
          deps.updateSettingsViews();
        }
      });
    }
  }

  function setModelFeedback(field: ModelFeedbackField, feedback: InlineFeedback | null): void {
    const timer = modelFeedbackTimers[field];
    timer.cancel();
    state[field] = feedback;
    if (feedback?.tone === "ok") {
      timer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => {
        if (state[field] === feedback) {
          state[field] = null;
          deps.updateSettingsViews();
        }
      });
    }
  }

  function openExternalUrlSync(url: string): boolean {
    if (!state.connected || state.standalone) return false;
    try {
      const popup = window.open(url, "_blank", "noopener,noreferrer");
      return popup !== null || deps.isPluginHost;
    } catch {
      return false;
    }
  }

  async function openExternalUrl(url: string, displayUrl: string): Promise<void> {
    const opened = openExternalUrlSync(url);
    if (!opened) {
      const copied = await copyTextWithFallback(url);
      if (deps.isDestroyed()) return;
      deps.showToast(copied ? `Copied ${displayUrl}` : `Open ${displayUrl} in your browser`);
    }
  }

  async function refreshSnapshotAfterTest(startEpoch: number): Promise<void> {
    if (
      state.sidecarStatus === "session_expired" ||
      !shouldApplyRefresh(startEpoch, state.snapshotEpoch, isWriteInFlight(state))
    ) {
      return;
    }
    state.snapshotEpoch += 1;
    const refreshEpoch = state.snapshotEpoch;
    const snapOutcome = await deps.callTool("get_settings", {}, parseSettingsSnapshot);
    deps.markPollCompleted();
    if (
      deps.isDestroyed() ||
      !shouldApplyRefresh(refreshEpoch, state.snapshotEpoch, isWriteInFlight(state))
    ) {
      return;
    }

    if (snapOutcome.ok) {
      deps.recordSidecarSuccess();
      deps.applySnapshot(snapOutcome.data);
    } else {
      deps.recordSidecarFailure(snapOutcome);
      state.unhealthyStreak = Math.min(state.unhealthyStreak + 1, UNHEALTHY_BACKOFF_MS.length);
      deps.renderAll();
    }
    deps.scheduleNextPoll();
  }

  async function loadOpenRouterCatalog(forceRefresh: boolean): Promise<void> {
    if (!state.connected || state.standalone || deps.isDestroyed()) return;
    if (state.sidecarStatus === "session_expired") return;
    openrouterCatalogReqId += 1;
    const reqId = openrouterCatalogReqId;
    state.openrouterCatalogLoading = true;
    if (forceRefresh) {
      state.openrouterCatalogError = null;
    }
    deps.updateSettingsViews();

    const args: SidecarToolArgsMap["get_openrouter_models"] = forceRefresh
      ? { scope: "all", force_refresh: true }
      : { scope: "all" };
    const outcome = await deps.callTool(
      "get_openrouter_models",
      args,
      parseGetOpenRouterModelsResult,
    );
    if (deps.isDestroyed() || reqId !== openrouterCatalogReqId) return;
    state.openrouterCatalogLoading = false;

    if (outcome.ok) {
      state.openrouterCatalog = outcome.data.models;
      state.openrouterCatalogTotalCount = outcome.data.total_count;
      state.openrouterCatalogCodingReadyCount = outcome.data.coding_ready_count;
      state.openrouterZdrFetched = outcome.data.zdr_fetched;
      state.openrouterZdrError = outcome.data.zdr_error;
      state.openrouterCatalogError = null;
      setLiveOpenRouterModelPrices(outcome.data.models);
      if (forceRefresh) {
        setOpenRouterCatalogNote(
          `Synced ${outcome.data.total_count} models (${outcome.data.coding_ready_count} coding-ready)`,
          FEEDBACK_AUTO_DISMISS_MS,
        );
      }
      deps.renderActiveTab();
    } else {
      state.openrouterCatalogError = outcome.error;
      deps.updateSettingsViews();
    }
  }

  async function loadOpenRouterKeyStatus(forceRefresh: boolean): Promise<void> {
    if (!state.connected || state.standalone || deps.isDestroyed()) return;
    if (state.sidecarStatus === "session_expired") return;
    openrouterKeyReqId += 1;
    const reqId = openrouterKeyReqId;

    const args: SidecarToolArgsMap["get_openrouter_key"] = forceRefresh
      ? { force_refresh: true }
      : {};
    const outcome = await deps.callTool("get_openrouter_key", args, parseGetOpenRouterKeyResult);
    if (deps.isDestroyed() || reqId !== openrouterKeyReqId) return;

    const stillConfigured = state.snapshot?.config.providers.openrouter.api_key_configured === true;
    if (!stillConfigured || !state.snapshot) {
      deps.updateSettingsViews();
      return;
    }

    if (outcome.ok) {
      if (!outcome.data.configured) {
        state.snapshot = { ...state.snapshot, openrouter_key_status: null };
      } else {
        const nextStatus = outcome.data.key_status;
        const nextErr = outcome.data.last_error ?? nextStatus?.last_error ?? null;
        state.snapshot = {
          ...state.snapshot,
          openrouter_key_status: nextStatus
            ? { ...nextStatus, last_error: nextErr }
            : nextErr
              ? {
                  label: null,
                  limit_usd: null,
                  limit_remaining_usd: null,
                  limit_reset: null,
                  include_byok_in_limit: false,
                  usage_usd: 0,
                  usage_daily_usd: 0,
                  usage_weekly_usd: 0,
                  usage_monthly_usd: 0,
                  byok_usage_usd: 0,
                  byok_usage_daily_usd: 0,
                  byok_usage_weekly_usd: 0,
                  byok_usage_monthly_usd: 0,
                  is_free_tier: false,
                  rate_limit_requests: null,
                  rate_limit_interval: null,
                  free_model_daily_requests: null,
                  fetched_at_ms: 0,
                  next_allowed_poll_at_ms: 0,
                  last_error: nextErr,
                }
              : null,
        };
      }
    } else if (state.snapshot.openrouter_key_status) {
      state.snapshot = {
        ...state.snapshot,
        openrouter_key_status: {
          ...state.snapshot.openrouter_key_status,
          last_error: outcome.error,
        },
      };
    }
    deps.updateSettingsViews();
  }

  function makeKeyProviderActions(desc: KeyProviderDescriptor): ApiKeyProviderActions {
    async function saveKey(): Promise<void> {
      if (!state.connected || state.standalone || isWriteInFlight(state)) return;
      const draft = desc.getDraft();
      const validationErr = desc.id === "gemini" ? validateApiKey(draft) : validateApiKey(draft, desc.id);
      if (validationErr) {
        desc.setFeedback({ tone: "err", text: validationErr });
        deps.updateSettingsViews();
        return;
      }

      const trimmed = draft.trim();
      const wasAlreadyOpenRouterConfigured =
        desc.id === "openrouter" &&
        state.snapshot?.config.providers.openrouter.api_key_configured === true;
      state.snapshotEpoch += 1;
      desc.setSaving(true);
      desc.setFeedback(null);
      deps.updateSettingsViews();

      const args: SaveSettingsArgs = {
        providers: { [desc.id]: { api_key: { set: trimmed } } },
      };
      const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
      desc.setSaving(false);
      if (deps.isDestroyed()) return;

      if (outcome.ok) {
        state.snapshotEpoch += 1;
        if (desc.id === "openrouter") {
          openrouterKeyReqId += 1;
        }
        desc.setDraft("");
        desc.setEditOpen(false);
        desc.setClearConfirmOpen(false);
        deps.clearKeyInputDom(desc.id);
        desc.setFeedback({ tone: "ok", text: "Key saved" }, FEEDBACK_AUTO_DISMISS_MS);
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
        deps.applySnapshot(outcome.data);
        if (
          wasAlreadyOpenRouterConfigured &&
          outcome.data.config.providers.openrouter.api_key_configured
        ) {
          void loadOpenRouterKeyStatus(true);
          if (state.openrouterCatalog === null) {
            void loadOpenRouterCatalog(false);
          }
        }
      } else {
        desc.setFeedback({ tone: "err", text: outcome.error });
        deps.renderAll();
      }
    }

    async function clearKey(): Promise<void> {
      if (!state.connected || state.standalone || isWriteInFlight(state)) return;
      state.snapshotEpoch += 1;
      desc.setClearing(true);
      if (desc.id === "ollama" && state.snapshot?.ollama_balance) {
        state.snapshot = { ...state.snapshot, ollama_balance: null };
      } else if (desc.id === "openrouter") {
        openrouterKeyReqId += 1;
        if (state.snapshot?.openrouter_key_status) {
          state.snapshot = { ...state.snapshot, openrouter_key_status: null };
        }
      }
      desc.setFeedback(null);
      deps.updateSettingsViews();

      const args: SaveSettingsArgs = {
        providers: { [desc.id]: { api_key: "clear" } },
      };
      const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
      desc.setClearing(false);
      if (deps.isDestroyed()) return;

      if (outcome.ok) {
        state.snapshotEpoch += 1;
        desc.setDraft("");
        desc.setEditOpen(false);
        desc.setClearConfirmOpen(false);
        deps.clearKeyInputDom(desc.id);
        desc.setFeedback({ tone: "warn", text: "Key cleared" }, FEEDBACK_AUTO_DISMISS_MS);
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
        deps.applySnapshot(outcome.data);
      } else {
        desc.setFeedback({ tone: "err", text: outcome.error });
        deps.renderAll();
      }
    }

    async function testConnection(): Promise<void> {
      if (!state.connected || state.standalone || desc.getTesting() || isWriteInFlight(state)) return;
      const startEpoch = state.snapshotEpoch;
      const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing connection\u2026" };
      desc.setTesting(true);
      desc.setFeedback(pendingFeedback);
      deps.updateSettingsViews();

      const args = desc.id === "gemini" ? {} : { provider: desc.id };
      const outcome = await deps.callTool("test_connection", args, parseTestConnectionPayload);
      desc.setTesting(false);
      if (deps.isDestroyed()) return;

      if (desc.getFeedback() === pendingFeedback) {
        if (outcome.ok) {
          desc.setFeedback(
            {
              tone: outcome.data.ok ? "ok" : "err",
              text: outcome.data.message,
            },
            outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
          );
        } else {
          desc.setFeedback({ tone: "err", text: outcome.error });
        }
      }
      deps.updateSettingsViews();

      if (desc.id === "ollama" && outcome.ok) {
        await refreshSnapshotAfterTest(startEpoch);
      } else if (
        desc.id === "openrouter" &&
        outcome.ok &&
        state.sidecarStatus !== "session_expired" &&
        state.snapshot?.config.providers.openrouter.api_key_configured === true &&
        shouldApplyRefresh(startEpoch, state.snapshotEpoch, isWriteInFlight(state))
      ) {
        void loadOpenRouterKeyStatus(true);
        if (state.openrouterCatalog === null) {
          void loadOpenRouterCatalog(false);
        }
      }
    }

    async function saveModels(nextModels: string[], successText: string | null): Promise<void> {
      if (!state.connected || state.standalone || isWriteInFlight(state)) return;
      state.snapshotEpoch += 1;
      desc.setSaving(true);
      deps.updateSettingsViews();

      const args: SaveSettingsArgs = {
        providers: { [desc.id]: { enabled_models: nextModels } },
      };
      const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
      desc.setSaving(false);
      if (deps.isDestroyed()) return;

      if (outcome.ok) {
        state.snapshotEpoch += 1;
        const provCfg = outcome.data.config.providers[desc.id];
        const count = provCfg.enabled_models.length;
        setModelFeedback(
          desc.modelFeedbackField,
          count > 0
            ? {
                tone: "ok",
                text:
                  successText ??
                  `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled`,
              }
            : null,
        );
        if (provCfg.api_key_configured) {
          state.catalogRefreshReminder = createCatalogRefreshReminder(
            state.snapshot,
            outcome.data,
            Date.now(),
          );
        }
        deps.applySnapshot(outcome.data);
      } else {
        setModelFeedback(desc.modelFeedbackField, { tone: "err", text: outcome.error });
        deps.renderAll();
      }
    }

    return {
      onOpenExternalUrl: (url, displayUrl) => {
        void openExternalUrl(url, displayUrl);
      },
      onDraftChange: (draft) => {
        desc.setDraft(draft);
        deps.updateSettingsViews();
      },
      onOpenKeyEdit: () => {
        desc.setEditOpen(true);
        desc.setClearConfirmOpen(false);
        deps.updateSettingsViews();
        deps.focusKeyInput(desc.id);
      },
      onCancelKeyEdit: () => {
        desc.setEditOpen(false);
        desc.setDraft("");
        deps.clearKeyInputDom(desc.id);
        deps.updateSettingsViews();
      },
      onSaveKey: () => {
        void saveKey();
      },
      onTestConnection: () => {
        void testConnection();
      },
      onToggleClearConfirm: () => {
        const next = !desc.getClearConfirmOpen();
        desc.setClearConfirmOpen(next);
        if (next) {
          desc.setEditOpen(false);
          desc.setDraft("");
          deps.clearKeyInputDom(desc.id);
        }
        deps.updateSettingsViews();
      },
      onCancelClear: () => {
        desc.setClearConfirmOpen(false);
        deps.updateSettingsViews();
      },
      onClearKey: () => {
        void clearKey();
      },
      onToggleModel: (modelId) => {
        const rawCurrent = state.snapshot?.config.providers[desc.id].enabled_models ?? [
          ...desc.defaultModels,
        ];
        const current = desc.normalizeModelId
          ? dedupeNormalizedModelIds(rawCurrent, desc.normalizeModelId)
          : rawCurrent;
        const normalizedId = desc.normalizeModelId ? desc.normalizeModelId(modelId) : modelId;
        void saveModels(toggleEnabledModel(current, normalizedId, desc.catalog), null);
      },
      onRestoreDefaultModels: () => {
        void saveModels(
          [...desc.defaultModels],
          `Restored default ${desc.restoreLabel} (${desc.defaultModels.length} enabled)`,
        );
      },
    };
  }

  const gemini = makeKeyProviderActions({
    id: "gemini",
    getDraft: () => state.apiKeyDraft,
    setDraft: (v) => {
      state.apiKeyDraft = v;
    },
    setEditOpen: (v) => {
      state.geminiKeyEditOpen = v;
    },
    getClearConfirmOpen: () => state.clearConfirmOpen,
    setClearConfirmOpen: (v) => {
      state.clearConfirmOpen = v;
    },
    setSaving: (v) => {
      state.saving = v;
    },
    getTesting: () => state.testing,
    setTesting: (v) => {
      state.testing = v;
    },
    setClearing: (v) => {
      state.clearing = v;
    },
    getFeedback: () => state.keyFeedback,
    setFeedback: setKeyFeedback,
    modelFeedbackField: "modelFeedback",
    defaultModels: DEFAULT_ENABLED_MODELS,
    catalog: CURATED_MODEL_CATALOG,
    restoreLabel: "Gemini 4 models",
  });

  const ollama = makeKeyProviderActions({
    id: "ollama",
    getDraft: () => state.ollamaApiKeyDraft,
    setDraft: (v) => {
      state.ollamaApiKeyDraft = v;
    },
    setEditOpen: (v) => {
      state.ollamaKeyEditOpen = v;
    },
    getClearConfirmOpen: () => state.ollamaClearConfirmOpen,
    setClearConfirmOpen: (v) => {
      state.ollamaClearConfirmOpen = v;
    },
    setSaving: (v) => {
      state.ollamaSaving = v;
    },
    getTesting: () => state.ollamaTesting,
    setTesting: (v) => {
      state.ollamaTesting = v;
    },
    setClearing: (v) => {
      state.ollamaClearing = v;
    },
    getFeedback: () => state.ollamaKeyFeedback,
    setFeedback: setOllamaKeyFeedback,
    modelFeedbackField: "ollamaModelFeedback",
    defaultModels: DEFAULT_ENABLED_OLLAMA_MODELS,
    catalog: CURATED_OLLAMA_MODEL_CATALOG,
    restoreLabel: "Ollama models",
    normalizeModelId: normalizeOllamaConfigModelId,
  });

  const openrouterBase = makeKeyProviderActions({
    id: "openrouter",
    getDraft: () => state.openrouterApiKeyDraft ?? "",
    setDraft: (v) => {
      state.openrouterApiKeyDraft = v;
    },
    setEditOpen: (v) => {
      state.openrouterKeyEditOpen = v;
    },
    getClearConfirmOpen: () => state.openrouterClearConfirmOpen === true,
    setClearConfirmOpen: (v) => {
      state.openrouterClearConfirmOpen = v;
    },
    setSaving: (v) => {
      state.openrouterSaving = v;
    },
    getTesting: () => state.openrouterTesting === true,
    setTesting: (v) => {
      state.openrouterTesting = v;
    },
    setClearing: (v) => {
      state.openrouterClearing = v;
    },
    getFeedback: () => state.openrouterKeyFeedback ?? null,
    setFeedback: setOpenRouterKeyFeedback,
    modelFeedbackField: "openrouterModelFeedback",
    defaultModels: DEFAULT_ENABLED_OPENROUTER_MODELS,
    catalog: CURATED_OPENROUTER_MODEL_CATALOG,
    restoreLabel: "OpenRouter models",
    normalizeModelId: normalizeOpenRouterConfigModelId,
  });

  async function toggleOpenRouterZdr(enabled: boolean): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.openrouterZdrSaving = true;
    deps.updateSettingsViews();

    const args: SaveSettingsArgs = {
      providers: { openrouter: { zdr_only: enabled } },
    };
    const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
    state.openrouterZdrSaving = false;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      deps.applySnapshot(outcome.data);
    } else {
      setModelFeedback("openrouterModelFeedback", { tone: "err", text: outcome.error });
      deps.renderAll();
    }
  }

  const openrouter: OpenRouterSettingsActions = {
    ...openrouterBase,
    onToggleZdr: (enabled) => {
      void toggleOpenRouterZdr(enabled);
    },
    onRefreshCatalog: () => {
      void loadOpenRouterCatalog(true);
    },
  };

  async function saveCodexPatch(
    patch: CodexSettingsPatch,
    feedbackField: "codexModelFeedback" | "codexCompactionFeedback",
    successFeedback: (snap: SettingsSnapshot) => InlineFeedback | null,
  ): Promise<void> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return;
    state.snapshotEpoch += 1;
    state.codexBusy = true;
    deps.updateSettingsViews();

    const args: SaveSettingsArgs = { providers: { codex: patch } };
    const outcome = await deps.callTool("save_settings", args, parseSettingsSnapshot);
    state.codexBusy = false;
    if (deps.isDestroyed()) return;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      setModelFeedback(feedbackField, successFeedback(outcome.data));
      if (outcome.data.config.providers.codex.authenticated) {
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
      }
      deps.applySnapshot(outcome.data);
    } else {
      setModelFeedback(feedbackField, { tone: "err", text: outcome.error });
      deps.renderAll();
    }
  }

  const codex: CodexSettingsActions = {
    onStartCodexLogin: () => {
      void (async () => {
        if (!state.connected || state.standalone || isWriteInFlight(state)) return;
        state.snapshotEpoch += 1;
        state.codexBusy = true;
        setCodexFeedback(null);
        state.codexSignOutConfirmOpen = false;
        deps.updateSettingsViews();

        const outcome = await deps.callTool("start_codex_login", {}, parseStartCodexLoginPayload);
        state.codexBusy = false;
        if (deps.isDestroyed()) return;

        if (outcome.ok) {
          state.snapshotEpoch += 1;
          state.codexAuthorizeUrl = outcome.data.authorize_url;
          state.codexManualFallbackOpen = outcome.data.manual_fallback;
          state.codexManualInputDraft = "";
          deps.clearKeyInputDom("codex");
          if (state.snapshot) {
            state.snapshot = { ...state.snapshot, codex_login_pending: true };
          }

          const opened = openExternalUrlSync(outcome.data.authorize_url);
          if (outcome.data.manual_fallback) {
            setCodexFeedback({
              tone: "warn",
              text: "Local callback port busy \u2014 paste the redirect URL below after signing in.",
            });
          } else if (!opened) {
            const copied = await copyTextWithFallback(outcome.data.authorize_url);
            if (deps.isDestroyed()) return;
            setCodexFeedback({
              tone: "info",
              text: copied
                ? "Pop-up blocked \u2014 sign-in link copied, or click Open sign-in page."
                : "Click Open sign-in page to continue in your browser.",
            });
          }
          deps.renderAll();
          deps.scheduleNextPoll();
        } else {
          setCodexFeedback({ tone: "err", text: outcome.error });
          deps.renderAll();
        }
      })();
    },
    onOpenPendingCodexUrl: () => {
      const url = state.codexAuthorizeUrl;
      if (!url) return;
      if (!openExternalUrlSync(url)) {
        void copyTextWithFallback(url).then((copied) => {
          if (deps.isDestroyed()) return;
          deps.showToast(
            copied
              ? "Browser blocked pop-up \u2014 sign-in link copied"
              : "Copy the sign-in link and open it in your browser",
          );
        });
      }
    },
    onCopyPendingCodexUrl: () => {
      void (async () => {
        const url = state.codexAuthorizeUrl;
        if (!url) return;
        const copied = await copyTextWithFallback(url);
        if (deps.isDestroyed()) return;
        deps.showToast(copied ? "Copied OpenAI sign-in link" : "Unable to copy sign-in link");
      })();
    },
    onCancelCodexLogin: () => {
      void (async () => {
        if (!state.connected || state.standalone || isWriteInFlight(state)) return;
        state.snapshotEpoch += 1;
        state.codexBusy = true;
        setCodexFeedback(null);
        deps.updateSettingsViews();

        const outcome = await deps.callTool("cancel_codex_login", {}, parseSettingsSnapshot);
        state.codexBusy = false;
        if (deps.isDestroyed()) return;

        if (outcome.ok) {
          state.snapshotEpoch += 1;
          state.codexAuthorizeUrl = null;
          state.codexManualFallbackOpen = false;
          state.codexManualInputDraft = "";
          deps.clearKeyInputDom("codex");
          setCodexFeedback({ tone: "info", text: "Sign-in canceled" }, FEEDBACK_AUTO_DISMISS_MS);
          deps.applySnapshot(outcome.data);
          deps.scheduleNextPoll();
        } else {
          setCodexFeedback({ tone: "err", text: outcome.error });
          deps.renderAll();
        }
      })();
    },
    onToggleCodexFallbackOpen: (open) => {
      state.codexManualFallbackOpen = open;
    },
    onCodexManualInputChange: (draft) => {
      state.codexManualInputDraft = draft;
      deps.updateSettingsViews();
    },
    onCompleteCodexLogin: () => {
      void (async () => {
        if (!state.connected || state.standalone || isWriteInFlight(state)) return;
        const trimmed = state.codexManualInputDraft.trim();
        if (!trimmed) {
          setCodexFeedback({ tone: "err", text: "Paste the callback URL or authorization code first." });
          deps.updateSettingsViews();
          return;
        }

        state.snapshotEpoch += 1;
        state.codexBusy = true;
        setCodexFeedback({ tone: "info", text: "Completing OpenAI Codex sign-in\u2026" });
        deps.updateSettingsViews();

        const outcome = await deps.callTool(
          "complete_codex_login",
          { callback_input: trimmed },
          parseSettingsSnapshot,
        );
        state.codexBusy = false;
        if (deps.isDestroyed()) return;

        if (outcome.ok) {
          state.snapshotEpoch += 1;
          state.codexAuthorizeUrl = null;
          state.codexManualFallbackOpen = false;
          state.codexManualInputDraft = "";
          deps.clearKeyInputDom("codex");
          setCodexFeedback({ tone: "ok", text: "Signed in" }, FEEDBACK_AUTO_DISMISS_MS);
          state.catalogRefreshReminder = createCatalogRefreshReminder(
            state.snapshot,
            outcome.data,
            Date.now(),
          );
          deps.applySnapshot(outcome.data);
          deps.scheduleNextPoll();
        } else {
          setCodexFeedback({ tone: "err", text: outcome.error });
          deps.renderAll();
        }
      })();
    },
    onTestCodexConnection: () => {
      void (async () => {
        if (!state.connected || state.standalone || state.codexTesting || isWriteInFlight(state)) {
          return;
        }
        const startEpoch = state.snapshotEpoch;
        const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing connection\u2026" };
        state.codexTesting = true;
        setCodexFeedback(pendingFeedback);
        deps.updateSettingsViews();

        const outcome = await deps.callTool(
          "test_connection",
          { provider: "codex" },
          parseTestConnectionPayload,
        );
        state.codexTesting = false;
        if (deps.isDestroyed()) return;

        if (state.codexFeedback === pendingFeedback) {
          if (outcome.ok) {
            setCodexFeedback(
              {
                tone: outcome.data.ok ? "ok" : "err",
                text: outcome.data.message,
              },
              outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
            );
          } else {
            setCodexFeedback({ tone: "err", text: outcome.error });
          }
        }
        deps.updateSettingsViews();

        if (outcome.ok) {
          await refreshSnapshotAfterTest(startEpoch);
        }
      })();
    },
    onToggleCodexSignOutConfirm: () => {
      state.codexSignOutConfirmOpen = !state.codexSignOutConfirmOpen;
      deps.updateSettingsViews();
    },
    onCancelCodexSignOut: () => {
      state.codexSignOutConfirmOpen = false;
      deps.updateSettingsViews();
    },
    onDisconnectCodex: () => {
      void (async () => {
        if (!state.connected || state.standalone || isWriteInFlight(state)) return;
        state.snapshotEpoch += 1;
        state.codexBusy = true;
        if (state.snapshot?.codex_usage_limits) {
          state.snapshot = { ...state.snapshot, codex_usage_limits: null };
        }
        setCodexFeedback(null);
        setModelFeedback("codexCompactionFeedback", null);
        deps.updateSettingsViews();

        const outcome = await deps.callTool("disconnect_codex", {}, parseSettingsSnapshot);
        state.snapshotEpoch += 1;
        state.codexBusy = false;
        if (deps.isDestroyed()) return;

        if (outcome.ok) {
          state.codexSignOutConfirmOpen = false;
          state.codexAuthorizeUrl = null;
          state.codexManualFallbackOpen = false;
          state.codexManualInputDraft = "";
          deps.clearKeyInputDom("codex");
          setCodexFeedback({ tone: "warn", text: "Signed out" }, FEEDBACK_AUTO_DISMISS_MS);
          state.catalogRefreshReminder = createCatalogRefreshReminder(
            state.snapshot,
            outcome.data,
            Date.now(),
          );
          deps.applySnapshot(outcome.data);
        } else {
          setCodexFeedback({ tone: "err", text: outcome.error });
          deps.renderAll();
        }
        if (!state.refreshing) deps.scheduleNextPoll();
      })();
    },
    onToggleCodexModel: (modelId) => {
      const current = state.snapshot?.config.providers.codex.enabled_models ?? [...DEFAULT_ENABLED_CODEX_MODELS];
      void saveCodexPatch(
        { enabled_models: toggleEnabledModel(current, modelId, CURATED_CODEX_MODEL_CATALOG) },
        "codexModelFeedback",
        (snap) => {
          const count = snap.config.providers.codex.enabled_models.length;
          return count > 0 ? { tone: "ok", text: `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled` } : null;
        },
      );
    },
    onRestoreDefaultCodexModels: () => {
      void saveCodexPatch({ enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS] }, "codexModelFeedback", (snap) =>
        snap.config.providers.codex.enabled_models.length > 0
          ? { tone: "ok", text: `Restored default Codex models (${DEFAULT_ENABLED_CODEX_MODELS.length} enabled)` }
          : null,
      );
    },
    onSelectCodexCompactionWindow: (tokens) => {
      const current = state.snapshot?.config.providers.codex.compaction_window ?? DEFAULT_CODEX_COMPACTION_WINDOW;
      if (tokens === current) return;
      void saveCodexPatch({ compaction_window: tokens }, "codexCompactionFeedback", (snap) => {
        const saved = snap.config.providers.codex.compaction_window ?? DEFAULT_CODEX_COMPACTION_WINDOW;
        return { tone: "ok", text: `Saved \u00b7 ${formatCodexCompactionLabel(saved)}` };
      });
    },
  };

  const ollamaLocalCtrl = createOllamaLocalActions({
    state,
    isDestroyed: deps.isDestroyed,
    callTool: deps.callTool,
    parseSettingsSnapshot,
    parseTestConnectionPayload,
    applySnapshot: deps.applySnapshot,
    updateSettingsViews: deps.updateSettingsViews,
    renderActiveTab: deps.renderActiveTab,
    renderAll: deps.renderAll,
  });

  return {
    gemini,
    ollama,
    ollamaLocal: ollamaLocalCtrl,
    openrouter,
    codex,
    loadOpenRouterKeyStatus,
    loadOpenRouterCatalog,
    loadOllamaLocalModels: ollamaLocalCtrl.loadModels,
    openExternalUrl,
    setCodexFeedback,
    clearTimers: () => {
      keyFeedbackTimer.cancel();
      codexFeedbackTimer.cancel();
      ollamaKeyFeedbackTimer.cancel();
      openrouterKeyFeedbackTimer.cancel();
      openrouterCatalogNoteTimer.cancel();
      ollamaLocalCtrl.clearTimers();
      for (const timer of Object.values(modelFeedbackTimers)) {
        timer.cancel();
      }
    },
  };
}
