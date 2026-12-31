import {
  BUILTIN_CUSTOM_ENDPOINT_PRESETS_FALLBACK,
  DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
  DEFAULT_CUSTOM_SESSION_ID_HEADER,
  DEFAULT_GENERIC_CAPABILITIES,
  decodeCapabilities,
  deriveCustomEndpointId,
  parseDiscoverCustomModelsResult,
  parseTestCustomEndpointResult,
  validateCustomApiKeyClient,
  validateCustomEndpointNameClient,
  validateCustomEndpointUrlClient,
  validateCustomModelIdClient,
  validateCustomSessionIdHeaderClient,
} from "./custom_endpoints_decoders.ts";
import { parseSettingsSnapshot } from "./decoders.ts";
import { setLiveCustomEndpointsMeta } from "./pricing.ts";
import {
  FEEDBACK_AUTO_DISMISS_MS,
  createAutoDismissTimer,
  createCatalogRefreshReminder,
  isWriteInFlight,
} from "./state.ts";
import type {
  AllowedSidecarTool,
  SidecarApiOutcome,
  SidecarToolArgsMap,
} from "./transport.ts";
import type {
  AppState,
  ChatCompletionCapabilities,
  CustomEndpointDraftState,
  CustomEndpointPresetDto,
  CustomEndpointRuntimeState,
  CustomManualModelConfig,
  CustomModelMetadata,
  DiscoveredCustomModel,
  InlineFeedback,
  RedactedCustomEndpointConfig,
  SaveCustomEndpointArgs,
  SettingsSnapshot,
} from "./types.ts";

export interface CustomEndpointsActionsDeps {
  getState: () => AppState | null;
  callTool: <K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ) => Promise<SidecarApiOutcome<T>>;
  canCall?: () => boolean;
  onOpenExternalUrl: (url: string, displayUrl: string) => void;
  onCatalogMutated?: (lsCacheWarmed: boolean) => void;
  bumpSnapshotEpoch?: () => void;
  onStateMutated: () => void;
  clearDraftKeyInputDom: () => void;
  isDestroyed?: () => boolean;
}

export interface CustomEndpointsActions {
  openAddForm: (presetId?: string | null) => void;
  openEditForm: (endpoint: RedactedCustomEndpointConfig) => void;
  cancelForm: () => void;
  selectPreset: (presetId: string | null) => void;
  updateDraft: (patch: Partial<CustomEndpointDraftState>) => void;
  openKeyPortal: (url: string, displayUrl: string) => void;
  testDraftConnection: () => Promise<void>;
  saveDraftAndDiscover: () => Promise<void>;
  toggleEndpointEnabled: (endpoint: RedactedCustomEndpointConfig) => Promise<void>;
  testEndpoint: (endpoint: RedactedCustomEndpointConfig) => Promise<void>;
  refreshEndpointModels: (endpoint: RedactedCustomEndpointConfig) => Promise<void>;
  toggleEndpointModel: (endpoint: RedactedCustomEndpointConfig, modelId: string) => Promise<void>;
  addManualModel: (
    endpoint: RedactedCustomEndpointConfig,
    rawId: string,
    rawDisplayName: string,
  ) => Promise<boolean>;
  closeManualForm: (endpointId: string) => void;
  removeManualModel: (endpoint: RedactedCustomEndpointConfig, modelId: string) => Promise<void>;
  toggleRemoveConfirm: (endpointId: string, open: boolean) => void;
  deleteEndpoint: (endpointId: string) => Promise<void>;
  hydrateEnabledEndpoints: (endpoints: ReadonlyArray<RedactedCustomEndpointConfig>) => void;
  resetHydration: (endpointId?: string) => void;
  updateRuntimeState: (endpointId: string, patch: Partial<CustomEndpointRuntimeState>) => void;
  clearTimers: () => void;
}

export function getCustomEndpointPresets(state: AppState): ReadonlyArray<CustomEndpointPresetDto> {
  const fromSnap = state.snapshot?.custom_endpoint_presets;
  if (fromSnap && fromSnap.length > 0) return fromSnap;
  return BUILTIN_CUSTOM_ENDPOINT_PRESETS_FALLBACK;
}

export function createDefaultRuntimeState(): CustomEndpointRuntimeState {
  return {
    discoveredModels: null,
    discoverySupported: null,
    discoveryMessage: null,
    discovering: false,
    testing: false,
    feedback: null,
    searchQuery: "",
    addModelOpen: false,
    manualIdDraft: "",
    manualDisplayDraft: "",
    manualError: null,
    removeConfirmOpen: false,
  };
}

function ensureRuntime(state: AppState, endpointId: string): CustomEndpointRuntimeState {
  if (!state.customEndpointResults) {
    state.customEndpointResults = {};
  }
  let rt = state.customEndpointResults[endpointId];
  if (!rt) {
    rt = createDefaultRuntimeState();
    state.customEndpointResults[endpointId] = rt;
  }
  return rt;
}

export function createCustomEndpointsActions(
  deps: CustomEndpointsActionsDeps,
): CustomEndpointsActions {
  const listFeedbackTimer = createAutoDismissTimer();
  const endpointTimers = new Map<string, ReturnType<typeof createAutoDismissTimer>>();
  let discoverReqSeq = 0;
  const latestDiscoverByEndpoint = new Map<string, number>();
  const hydratedEndpoints = new Set<string>();

  const isAlive = (): boolean => !(deps.isDestroyed?.() ?? false);

  const canInteract = (state: AppState): boolean =>
    state.connected &&
    !state.standalone &&
    state.sidecarStatus !== "session_expired" &&
    (deps.canCall ? deps.canCall() : true);

  function setListFeedback(state: AppState, feedback: InlineFeedback | null, dismissMs?: number): void {
    listFeedbackTimer.cancel();
    state.customEndpointListFeedback = feedback;
    if (feedback && dismissMs && dismissMs > 0) {
      listFeedbackTimer.schedule(dismissMs, () => {
        const cur = deps.getState();
        if (!isAlive() || !cur) return;
        if (cur.customEndpointListFeedback === feedback) {
          cur.customEndpointListFeedback = null;
          deps.onStateMutated();
        }
      });
    }
  }

  function setEndpointFeedback(
    state: AppState,
    endpointId: string,
    feedback: InlineFeedback | null,
    dismissMs?: number,
  ): void {
    let timer = endpointTimers.get(endpointId);
    if (!timer) {
      timer = createAutoDismissTimer();
      endpointTimers.set(endpointId, timer);
    }
    timer.cancel();
    const rt = ensureRuntime(state, endpointId);
    rt.feedback = feedback;
    if (feedback && dismissMs && dismissMs > 0) {
      timer.schedule(dismissMs, () => {
        const cur = deps.getState();
        if (!isAlive() || !cur) return;
        const curRt = cur.customEndpointResults?.[endpointId];
        if (curRt && curRt.feedback === feedback) {
          curRt.feedback = null;
          deps.onStateMutated();
        }
      });
    }
  }

  function wipeDraftSecret(state: AppState): void {
    if (state.customEndpointForm) {
      state.customEndpointForm.apiKey = "";
    }
    deps.clearDraftKeyInputDom();
  }

  function applyUpdatedSnapshot(
    state: AppState,
    prevSnap: SettingsSnapshot | null,
    nextSnap: SettingsSnapshot,
    catalogChanged: boolean,
  ): void {
    state.snapshot = nextSnap;
    const endpoints = nextSnap.config.providers.custom_endpoints ?? [];
    setLiveCustomEndpointsMeta(endpoints);
    if (
      catalogChanged &&
      createCatalogRefreshReminder(prevSnap, nextSnap, Date.now()) !== null
    ) {
      deps.onCatalogMutated?.(nextSnap.ls_catalog_refreshed);
    }
  }

  function buildCapabilitiesFromDraft(
    form: CustomEndpointDraftState,
    presets: ReadonlyArray<CustomEndpointPresetDto>,
    existing?: RedactedCustomEndpointConfig,
  ): ChatCompletionCapabilities {
    const presetCaps = form.preset
      ? presets.find((p) => p.id === form.preset)?.default_capabilities
      : undefined;
    const base = existing?.capabilities
      ? decodeCapabilities(existing.capabilities, presetCaps ?? DEFAULT_GENERIC_CAPABILITIES)
      : (presetCaps ?? DEFAULT_GENERIC_CAPABILITIES);
    return {
      ...base,
      reasoning_text_echo_field: form.reasoningEchoEnabled ? "reasoning_content" : null,
      reasoning_request_format: form.reasoningEffortEnabled ? "open_ai_effort" : "none",
    };
  }

  function buildModelMetadataFromDiscovered(
    discovered: DiscoveredCustomModel,
  ): CustomModelMetadata | null {
    const meta: CustomModelMetadata = {};
    const displayName = discovered.display_name?.trim();
    if (displayName && displayName !== discovered.id) {
      meta.display_name = displayName;
    }
    if (discovered.context_window != null && discovered.context_window > 0) {
      meta.context_window = Math.trunc(discovered.context_window);
    }
    if (discovered.max_output_tokens != null && discovered.max_output_tokens > 0) {
      meta.max_output_tokens = Math.trunc(discovered.max_output_tokens);
    }
    if (discovered.supports_images != null) {
      meta.supports_images = discovered.supports_images;
    }
    if (discovered.effort_levels && discovered.effort_levels.length > 0) {
      meta.effort_levels = [...discovered.effort_levels];
      if (
        discovered.default_effort &&
        meta.effort_levels.includes(discovered.default_effort)
      ) {
        meta.default_effort = discovered.default_effort;
      }
    }
    return Object.keys(meta).length > 0 ? meta : null;
  }

  function metadataEquals(
    a: CustomModelMetadata | undefined,
    b: CustomModelMetadata | null,
  ): boolean {
    if (!a && !b) return true;
    if (!a || !b) return false;
    const levelsA = a.effort_levels ?? [];
    const levelsB = b.effort_levels ?? [];
    return (
      (a.display_name ?? undefined) === (b.display_name ?? undefined) &&
      (a.context_window ?? undefined) === (b.context_window ?? undefined) &&
      (a.max_output_tokens ?? undefined) === (b.max_output_tokens ?? undefined) &&
      (a.supports_images ?? undefined) === (b.supports_images ?? undefined) &&
      (a.default_effort ?? undefined) === (b.default_effort ?? undefined) &&
      levelsA.length === levelsB.length &&
      levelsA.every((v, i) => v === levelsB[i])
    );
  }

  function buildSaveArgsFromEndpoint(
    endpoint: RedactedCustomEndpointConfig,
    overrides: Partial<SaveCustomEndpointArgs>,
  ): SaveCustomEndpointArgs {
    return {
      id: endpoint.id,
      name: endpoint.name,
      base_url: endpoint.base_url,
      enabled: endpoint.enabled,
      ...(endpoint.preset ? { preset: endpoint.preset } : {}),
      enabled_models: [...endpoint.enabled_models],
      manual_models: endpoint.manual_models.map((m) => ({ ...m })),
      ...(endpoint.model_metadata && Object.keys(endpoint.model_metadata).length > 0
        ? { model_metadata: { ...endpoint.model_metadata } }
        : {}),
      timeout_secs: endpoint.timeout_secs,
      session_id_header: endpoint.session_id_header ?? DEFAULT_CUSTOM_SESSION_ID_HEADER,
      ...(endpoint.capabilities ? { capabilities: { ...endpoint.capabilities } } : {}),
      ...overrides,
    };
  }

  async function saveExistingEndpoint(
    endpoint: RedactedCustomEndpointConfig,
    overrides: Partial<SaveCustomEndpointArgs>,
    opts: {
      feedbackText?: string | null;
      catalogChanged?: boolean;
      silent?: boolean;
    } = {},
  ): Promise<boolean> {
    const state = deps.getState();
    if (!state || !canInteract(state) || isWriteInFlight(state)) return false;
    const prevSnap = state.snapshot;
    deps.bumpSnapshotEpoch?.();
    state.customEndpointBusy = true;
    if (!opts.silent) {
      setEndpointFeedback(state, endpoint.id, null);
    }
    deps.onStateMutated();

    const args = buildSaveArgsFromEndpoint(endpoint, overrides);
    const outcome = await deps.callTool("save_custom_endpoint", args, parseSettingsSnapshot);
    state.customEndpointBusy = false;
    if (!isAlive()) return false;

    if (outcome.ok) {
      deps.bumpSnapshotEpoch?.();
      applyUpdatedSnapshot(state, prevSnap, outcome.data, opts.silent ? false : (opts.catalogChanged ?? true));
      if (!opts.silent && opts.feedbackText) {
        setEndpointFeedback(
          state,
          endpoint.id,
          { tone: "ok", text: opts.feedbackText },
          FEEDBACK_AUTO_DISMISS_MS,
        );
      }
      deps.onStateMutated();
      return true;
    }

    if (!opts.silent) {
      setEndpointFeedback(state, endpoint.id, { tone: "err", text: outcome.error });
    }
    deps.onStateMutated();
    return false;
  }

  async function syncDiscoveredMetadata(
    endpointId: string,
    discovered: ReadonlyArray<DiscoveredCustomModel>,
    opts: { silent: boolean; feedbackText?: string | null },
  ): Promise<void> {
    if (!isAlive() || discovered.length === 0) return;
    const curState = deps.getState();
    if (!curState || !canInteract(curState) || isWriteInFlight(curState)) return;
    const latestEp = (curState.snapshot?.config.providers.custom_endpoints ?? []).find(
      (e) => e.id === endpointId,
    );
    if (!latestEp || latestEp.enabled_models.length === 0) return;

    const nextMetadata: Record<string, CustomModelMetadata> = {
      ...(latestEp.model_metadata ?? {}),
    };
    let changed = false;
    for (const modelId of latestEp.enabled_models) {
      const match = discovered.find((m) => m.id === modelId);
      if (!match) continue;
      const fresh = buildModelMetadataFromDiscovered(match);
      if (!fresh) continue;
      if (!metadataEquals(nextMetadata[modelId], fresh)) {
        nextMetadata[modelId] = fresh;
        changed = true;
      }
    }
    if (!changed) return;

    await saveExistingEndpoint(
      latestEp,
      { model_metadata: nextMetadata },
      opts.silent
        ? { silent: true, catalogChanged: false }
        : { feedbackText: opts.feedbackText ?? null, catalogChanged: true },
    );
  }

  async function runDiscover(
    endpointId: string,
    baseUrl: string,
    timeoutSecs: number,
    opts: { showSuccessToast?: boolean; silent?: boolean } = {},
  ): Promise<void> {
    const state = deps.getState();
    if (!state || !canInteract(state)) return;

    discoverReqSeq += 1;
    const reqId = discoverReqSeq;
    latestDiscoverByEndpoint.set(endpointId, reqId);
    hydratedEndpoints.add(endpointId);

    const rt = ensureRuntime(state, endpointId);
    rt.discovering = true;
    rt.discoveryMessage = null;
    if (!opts.silent) {
      setEndpointFeedback(state, endpointId, null);
    }
    deps.onStateMutated();

    const outcome = await deps.callTool(
      "discover_custom_models",
      { id: endpointId, base_url: baseUrl, timeout_secs: timeoutSecs },
      parseDiscoverCustomModelsResult,
    );
    if (!isAlive() || latestDiscoverByEndpoint.get(endpointId) !== reqId) return;

    const curState = deps.getState();
    if (!curState) return;
    const endpoint = (curState.snapshot?.config.providers.custom_endpoints ?? []).find(
      (ep) => ep.id === endpointId,
    );
    if (!endpoint) {
      return;
    }
    const curRt = ensureRuntime(curState, endpointId);
    curRt.discovering = false;

    if (outcome.ok) {
      curRt.discoverySupported = outcome.data.supported;
      curRt.discoveredModels = outcome.data.models;
      curRt.discoveryMessage = outcome.data.message ?? null;
      if (outcome.data.supported && outcome.data.models.length > 0) {
        const n = outcome.data.models.length;
        const feedbackText = opts.showSuccessToast
          ? `Synced ${n} ${n === 1 ? "model" : "models"}`
          : null;
        if (feedbackText) {
          setEndpointFeedback(
            curState,
            endpointId,
            { tone: "ok", text: feedbackText },
            FEEDBACK_AUTO_DISMISS_MS,
          );
        }
        deps.onStateMutated();
        await syncDiscoveredMetadata(endpointId, outcome.data.models, {
          silent: Boolean(opts.silent),
          feedbackText,
        });
        return;
      } else {
        setEndpointFeedback(curState, endpointId, null);
        const hasModels =
          endpoint.enabled_models.length > 0 || endpoint.manual_models.length > 0;
        if (!opts.silent || !hasModels) {
          curRt.addModelOpen = true;
        }
      }
    } else if (opts.silent) {
      // Transient offline/failure during background auto-hydration: leave existing
      // models and discoverySupported untouched without alarming inline errors.
      return deps.onStateMutated();
    } else {
      curRt.discoverySupported = false;
      curRt.discoveryMessage = outcome.error;
      // Show error once in fallbackBanner (with Retry) and clear any stale toast.
      setEndpointFeedback(curState, endpointId, null);
      if (endpoint.enabled_models.length === 0 && endpoint.manual_models.length === 0) {
        curRt.addModelOpen = true;
      }
    }
    deps.onStateMutated();
  }

  return {
    openAddForm: (presetId = null) => {
      const state = deps.getState();
      if (!state) return;
      const presets = getCustomEndpointPresets(state);
      const preset = presetId ? presets.find((p) => p.id === presetId) ?? null : null;
      state.customEndpointForm = {
        mode: "add",
        editingId: null,
        preset: preset ? preset.id : null,
        name: preset ? preset.name : "",
        baseUrl: preset ? preset.default_base_url : "",
        apiKey: "",
        clearApiKey: false,
        timeoutSecs: DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
        sessionIdHeader: DEFAULT_CUSTOM_SESSION_ID_HEADER,
        reasoningEchoEnabled: preset
          ? preset.default_capabilities.reasoning_text_echo_field != null
          : false,
        reasoningEffortEnabled: preset
          ? preset.default_capabilities.reasoning_request_format !== "none"
          : true,
        advancedOpen: false,
        testing: false,
        feedback: null,
      };
      deps.clearDraftKeyInputDom();
      deps.onStateMutated();
    },

    openEditForm: (endpoint) => {
      const state = deps.getState();
      if (!state) return;
      const rt = ensureRuntime(state, endpoint.id);
      rt.removeConfirmOpen = false;
      const presets = getCustomEndpointPresets(state);
      const presetCaps = endpoint.preset
        ? presets.find((p) => p.id === endpoint.preset)?.default_capabilities
        : undefined;
      const effectiveCaps = endpoint.capabilities
        ? decodeCapabilities(endpoint.capabilities, presetCaps ?? DEFAULT_GENERIC_CAPABILITIES)
        : (presetCaps ?? DEFAULT_GENERIC_CAPABILITIES);
      state.customEndpointForm = {
        mode: "edit",
        editingId: endpoint.id,
        preset: endpoint.preset ?? null,
        name: endpoint.name,
        baseUrl: endpoint.base_url,
        apiKey: "",
        clearApiKey: false,
        timeoutSecs: endpoint.timeout_secs,
        sessionIdHeader: endpoint.session_id_header ?? DEFAULT_CUSTOM_SESSION_ID_HEADER,
        reasoningEchoEnabled: effectiveCaps.reasoning_text_echo_field != null,
        reasoningEffortEnabled: effectiveCaps.reasoning_request_format !== "none",
        advancedOpen: false,
        testing: false,
        feedback: null,
      };
      deps.clearDraftKeyInputDom();
      deps.onStateMutated();
    },

    cancelForm: () => {
      const state = deps.getState();
      if (!state) return;
      wipeDraftSecret(state);
      state.customEndpointForm = null;
      deps.onStateMutated();
    },

    selectPreset: (presetId) => {
      const state = deps.getState();
      if (!state || !state.customEndpointForm) return;
      const form = state.customEndpointForm;
      const presets = getCustomEndpointPresets(state);
      const preset = presetId ? presets.find((p) => p.id === presetId) ?? null : null;
      if (preset) {
        form.preset = preset.id;
        if (form.mode === "add") {
          form.name = preset.name;
          form.baseUrl = preset.default_base_url;
        }
        form.reasoningEchoEnabled = preset.default_capabilities.reasoning_text_echo_field != null;
        form.reasoningEffortEnabled = preset.default_capabilities.reasoning_request_format !== "none";
      } else {
        const prevPreset = form.preset
          ? presets.find((p) => p.id === form.preset) ?? null
          : null;
        form.preset = null;
        if (form.mode === "add" && prevPreset) {
          if (form.name === prevPreset.name) form.name = "";
          if (form.baseUrl === prevPreset.default_base_url) form.baseUrl = "";
        }
        form.reasoningEchoEnabled = false;
        form.reasoningEffortEnabled = true;
      }
      form.feedback = null;
      deps.onStateMutated();
    },

    updateDraft: (patch) => {
      const state = deps.getState();
      if (!state || !state.customEndpointForm) return;
      Object.assign(state.customEndpointForm, patch);
    },

    openKeyPortal: (url, displayUrl) => {
      deps.onOpenExternalUrl(url, displayUrl);
    },

    testDraftConnection: async () => {
      const state = deps.getState();
      if (!state || !state.customEndpointForm || !canInteract(state)) return;
      const form = state.customEndpointForm;
      if (form.testing || isWriteInFlight(state)) return;

      const urlCheck = validateCustomEndpointUrlClient(form.baseUrl);
      if (!urlCheck.valid) {
        form.feedback = { tone: "err", text: urlCheck.message };
        deps.onStateMutated();
        return;
      }
      const keyErr = validateCustomApiKeyClient(form.apiKey);
      if (keyErr) {
        form.feedback = { tone: "err", text: keyErr };
        deps.onStateMutated();
        return;
      }

      const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
      const endpointId =
        form.mode === "edit" && form.editingId
          ? form.editingId
          : (deriveCustomEndpointId(form.name || "custom") ?? "custom");
      const existing =
        form.mode === "edit" && form.editingId
          ? endpoints.find((e) => e.id === form.editingId)
          : undefined;
      const probeModel =
        existing?.enabled_models[0] ?? existing?.manual_models[0]?.id ?? undefined;

      form.testing = true;
      form.feedback = { tone: "info", text: "Testing connection\u2026" };
      deps.onStateMutated();

      const trimmedKey = form.apiKey.trim();
      const apiKeyPatch = form.clearApiKey
        ? ("clear" as const)
        : trimmedKey
          ? { set: trimmedKey }
          : undefined;

      const outcome = await deps.callTool(
        "test_custom_endpoint",
        {
          ...(form.mode === "edit" && form.editingId ? { id: endpointId } : {}),
          base_url: form.baseUrl.trim(),
          ...(apiKeyPatch !== undefined ? { api_key: apiKeyPatch } : {}),
          ...(probeModel ? { probe_model: probeModel } : {}),
          timeout_secs: form.timeoutSecs,
        },
        parseTestCustomEndpointResult,
      );
      if (!isAlive()) return;
      const curForm = deps.getState()?.customEndpointForm;
      if (!curForm || curForm !== form) return;
      curForm.testing = false;

      if (outcome.ok) {
        const latency =
          outcome.data.latency_ms != null ? ` (${outcome.data.latency_ms}ms)` : "";
        curForm.feedback = {
          tone: outcome.data.ok ? "ok" : "err",
          text: `${outcome.data.message}${outcome.data.ok ? latency : ""}`,
        };
      } else {
        curForm.feedback = { tone: "err", text: outcome.error };
      }
      deps.onStateMutated();
    },

    saveDraftAndDiscover: async () => {
      const state = deps.getState();
      if (!state || !state.customEndpointForm || !canInteract(state) || isWriteInFlight(state)) {
        return;
      }
      const form = state.customEndpointForm;
      if (form.testing) return;

      const urlCheck = validateCustomEndpointUrlClient(form.baseUrl);
      if (!urlCheck.valid || !urlCheck.normalizedPreview) {
        form.feedback = { tone: "err", text: urlCheck.message };
        deps.onStateMutated();
        return;
      }
      const keyErr = validateCustomApiKeyClient(form.apiKey);
      if (keyErr) {
        form.feedback = { tone: "err", text: keyErr };
        deps.onStateMutated();
        return;
      }

      const endpoints = state.snapshot?.config.providers.custom_endpoints ?? [];
      const presets = getCustomEndpointPresets(state);
      const activePreset = form.preset ? presets.find((p) => p.id === form.preset) ?? null : null;
      const existing =
        form.mode === "edit" && form.editingId
          ? endpoints.find((e) => e.id === form.editingId)
          : undefined;

      let id: string;
      let finalName: string;
      if (form.mode === "edit" && form.editingId) {
        id = form.editingId;
        finalName = existing?.name ?? form.name.trim();
      } else {
        let candidateName = form.name.trim();
        if (!candidateName && activePreset) {
          candidateName = activePreset.name;
        }
        if (!candidateName) {
          try {
            candidateName = new URL(urlCheck.normalizedPreview).hostname;
          } catch {
            candidateName = "";
          }
        }
        const nameCheck = validateCustomEndpointNameClient(candidateName, endpoints);
        if (!nameCheck.ok) {
          form.feedback = { tone: "err", text: nameCheck.error };
          deps.onStateMutated();
          return;
        }
        id = nameCheck.id;
        finalName = nameCheck.name;
      }

      const sessionHeaderCheck = validateCustomSessionIdHeaderClient(form.sessionIdHeader);
      if (!sessionHeaderCheck.ok) {
        form.feedback = { tone: "err", text: sessionHeaderCheck.error };
        deps.onStateMutated();
        return;
      }

      const capabilities = buildCapabilitiesFromDraft(form, presets, existing);
      const trimmedKey = form.apiKey.trim();
      const apiKeyPatch = form.clearApiKey
        ? ("clear" as const)
        : trimmedKey
          ? { set: trimmedKey }
          : undefined;

      const prevSnap = state.snapshot;
      deps.bumpSnapshotEpoch?.();
      state.customEndpointBusy = true;
      form.feedback = null;
      deps.onStateMutated();

      const args: SaveCustomEndpointArgs = {
        id,
        name: finalName,
        base_url: form.baseUrl.trim(),
        enabled: existing?.enabled ?? true,
        ...(form.preset ? { preset: form.preset } : {}),
        enabled_models: existing ? [...existing.enabled_models] : [],
        manual_models: existing ? existing.manual_models.map((m) => ({ ...m })) : [],
        ...(existing?.model_metadata && Object.keys(existing.model_metadata).length > 0
          ? { model_metadata: { ...existing.model_metadata } }
          : {}),
        timeout_secs: form.timeoutSecs || DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
        session_id_header: sessionHeaderCheck.header,
        capabilities,
        ...(apiKeyPatch !== undefined ? { api_key: apiKeyPatch } : {}),
      };

      const outcome = await deps.callTool("save_custom_endpoint", args, parseSettingsSnapshot);
      state.customEndpointBusy = false;
      if (!isAlive()) return;

      if (outcome.ok) {
        // C3: wipe raw API key draft immediately upon save
        wipeDraftSecret(state);
        state.customEndpointForm = null;
        deps.bumpSnapshotEpoch?.();
        applyUpdatedSnapshot(state, prevSnap, outcome.data, true);
        const saved = (outcome.data.config.providers.custom_endpoints ?? []).find(
          (e) => e.id === id,
        );
        deps.onStateMutated();
        await runDiscover(id, saved?.base_url ?? urlCheck.normalizedPreview, args.timeout_secs, {
          showSuccessToast: true,
        });
      } else {
        if (state.customEndpointForm) {
          state.customEndpointForm.feedback = { tone: "err", text: outcome.error };
        }
        deps.onStateMutated();
      }
    },

    toggleEndpointEnabled: async (endpoint) => {
      const nextEnabled = !endpoint.enabled;
      const ok = await saveExistingEndpoint(
        endpoint,
        { enabled: nextEnabled },
        {
          feedbackText: nextEnabled ? "Endpoint enabled" : "Endpoint disabled",
          catalogChanged: true,
        },
      );
      if (ok && nextEnabled) {
        hydratedEndpoints.delete(endpoint.id);
        void runDiscover(endpoint.id, endpoint.base_url, endpoint.timeout_secs, {
          silent: true,
          showSuccessToast: false,
        });
      }
    },

    testEndpoint: async (endpoint) => {
      const state = deps.getState();
      if (!state || !canInteract(state) || isWriteInFlight(state)) return;
      const rt = ensureRuntime(state, endpoint.id);
      if (rt.testing) return;

      rt.testing = true;
      const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing\u2026" };
      setEndpointFeedback(state, endpoint.id, pendingFeedback);
      deps.onStateMutated();

      const probeModel =
        endpoint.enabled_models[0] ?? endpoint.manual_models[0]?.id ?? undefined;
      const outcome = await deps.callTool(
        "test_custom_endpoint",
        {
          id: endpoint.id,
          base_url: endpoint.base_url,
          ...(probeModel ? { probe_model: probeModel } : {}),
          timeout_secs: endpoint.timeout_secs,
        },
        parseTestCustomEndpointResult,
      );
      if (!isAlive()) return;
      const curState = deps.getState();
      if (!curState) return;
      const curRt = ensureRuntime(curState, endpoint.id);
      curRt.testing = false;

      if (curRt.feedback === pendingFeedback) {
        if (outcome.ok) {
          const latency =
            outcome.data.latency_ms != null ? ` \u00b7 ${outcome.data.latency_ms}ms` : "";
          setEndpointFeedback(
            curState,
            endpoint.id,
            {
              tone: outcome.data.ok ? "ok" : "err",
              text: `${outcome.data.message}${outcome.data.ok ? latency : ""}`,
            },
            outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
          );
        } else {
          setEndpointFeedback(curState, endpoint.id, { tone: "err", text: outcome.error });
        }
      }
      deps.onStateMutated();
    },

    refreshEndpointModels: async (endpoint) => {
      const state = deps.getState();
      if (!state || !canInteract(state) || isWriteInFlight(state)) return;
      await runDiscover(endpoint.id, endpoint.base_url, endpoint.timeout_secs, {
        showSuccessToast: true,
      });
    },

    toggleEndpointModel: async (endpoint, modelId) => {
      const state = deps.getState();
      const rt = state ? ensureRuntime(state, endpoint.id) : null;
      const enabledSet = new Set(endpoint.enabled_models);
      const nextMetadata: Record<string, CustomModelMetadata> = {
        ...(endpoint.model_metadata ?? {}),
      };
      if (enabledSet.has(modelId)) {
        enabledSet.delete(modelId);
        delete nextMetadata[modelId];
      } else {
        enabledSet.add(modelId);
        const discovered = rt?.discoveredModels?.find((m) => m.id === modelId);
        const fresh = discovered ? buildModelMetadataFromDiscovered(discovered) : null;
        if (fresh) {
          nextMetadata[modelId] = fresh;
        }
      }
      const next = [...enabledSet];
      await saveExistingEndpoint(
        endpoint,
        {
          enabled_models: next,
          model_metadata: nextMetadata,
        },
        {
          feedbackText:
            next.length > 0
              ? `Saved \u00b7 ${next.length} ${next.length === 1 ? "model" : "models"} enabled`
              : null,
          catalogChanged: true,
        },
      );
    },

    addManualModel: async (endpoint, rawId, rawDisplayName) => {
      const state = deps.getState();
      if (!state || !canInteract(state) || isWriteInFlight(state)) return false;
      const rt = ensureRuntime(state, endpoint.id);
      const idErr = validateCustomModelIdClient(rawId);
      if (idErr) {
        rt.manualError = idErr;
        deps.onStateMutated();
        return false;
      }
      rt.manualError = null;
      const cleanId = rawId.trim();
      const cleanDisplay = rawDisplayName.trim();
      const nextManual: CustomManualModelConfig[] = endpoint.manual_models.filter(
        (m) => m.id !== cleanId,
      );
      nextManual.push(cleanDisplay ? { id: cleanId, display_name: cleanDisplay } : { id: cleanId });
      const nextEnabled = endpoint.enabled_models.includes(cleanId)
        ? [...endpoint.enabled_models]
        : [...endpoint.enabled_models, cleanId];

      const ok = await saveExistingEndpoint(
        endpoint,
        { manual_models: nextManual, enabled_models: nextEnabled },
        { feedbackText: `Added ${cleanDisplay || cleanId}`, catalogChanged: true },
      );
      if (ok) {
        const curRt = ensureRuntime(state, endpoint.id);
        curRt.manualIdDraft = "";
        curRt.manualDisplayDraft = "";
        curRt.manualError = null;
        deps.onStateMutated();
      }
      return ok;
    },

    closeManualForm: (endpointId) => {
      const state = deps.getState();
      if (!state) return;
      const rt = ensureRuntime(state, endpointId);
      rt.addModelOpen = false;
      rt.manualIdDraft = "";
      rt.manualDisplayDraft = "";
      rt.manualError = null;
      deps.onStateMutated();
    },

    removeManualModel: async (endpoint, modelId) => {
      const nextManual = endpoint.manual_models.filter((m) => m.id !== modelId);
      const nextEnabled = endpoint.enabled_models.filter((id) => id !== modelId);
      await saveExistingEndpoint(
        endpoint,
        { manual_models: nextManual, enabled_models: nextEnabled },
        { feedbackText: `Removed ${modelId}`, catalogChanged: true },
      );
    },

    toggleRemoveConfirm: (endpointId, open) => {
      const state = deps.getState();
      if (!state) return;
      const rt = ensureRuntime(state, endpointId);
      rt.removeConfirmOpen = open;
      deps.onStateMutated();
    },

    deleteEndpoint: async (endpointId) => {
      const state = deps.getState();
      if (!state || !canInteract(state) || isWriteInFlight(state)) return;

      const prevSnap = state.snapshot;
      deps.bumpSnapshotEpoch?.();
      state.customEndpointBusy = true;
      setListFeedback(state, null);
      deps.onStateMutated();

      const outcome = await deps.callTool(
        "delete_custom_endpoint",
        { id: endpointId },
        parseSettingsSnapshot,
      );
      state.customEndpointBusy = false;
      if (!isAlive()) return;

      if (outcome.ok) {
        // C3: clear draft & runtime results on endpoint removal
        if (state.customEndpointForm?.editingId === endpointId) {
          wipeDraftSecret(state);
          state.customEndpointForm = null;
        }
        endpointTimers.get(endpointId)?.cancel();
        endpointTimers.delete(endpointId);
        latestDiscoverByEndpoint.delete(endpointId);
        hydratedEndpoints.delete(endpointId);
        if (state.customEndpointResults) {
          delete state.customEndpointResults[endpointId];
        }
        deps.bumpSnapshotEpoch?.();
        applyUpdatedSnapshot(state, prevSnap, outcome.data, true);
        setListFeedback(state, { tone: "ok", text: "Endpoint removed" }, FEEDBACK_AUTO_DISMISS_MS);
        deps.onStateMutated();
      } else {
        setEndpointFeedback(state, endpointId, { tone: "err", text: outcome.error });
        deps.onStateMutated();
      }
    },

    hydrateEnabledEndpoints: (endpoints) => {
      const state = deps.getState();
      if (!state || !canInteract(state) || !isAlive()) return;
      const activeIds = new Set(endpoints.map((ep) => ep.id));
      for (const id of hydratedEndpoints) {
        if (!activeIds.has(id)) {
          hydratedEndpoints.delete(id);
        }
      }
      for (const ep of endpoints) {
        if (!ep.enabled) continue;
        if (hydratedEndpoints.has(ep.id)) continue;
        const rt = state.customEndpointResults?.[ep.id];
        if (rt && (rt.discovering || rt.discoveredModels !== null)) {
          hydratedEndpoints.add(ep.id);
          continue;
        }
        hydratedEndpoints.add(ep.id);
        void runDiscover(ep.id, ep.base_url, ep.timeout_secs, {
          silent: true,
          showSuccessToast: false,
        });
      }
    },

    resetHydration: (endpointId) => {
      if (endpointId) {
        hydratedEndpoints.delete(endpointId);
      } else {
        hydratedEndpoints.clear();
      }
    },

    updateRuntimeState: (endpointId, patch) => {
      const state = deps.getState();
      if (!state) return;
      const rt = ensureRuntime(state, endpointId);
      Object.assign(rt, patch);
    },

    clearTimers: () => {
      listFeedbackTimer.cancel();
      for (const timer of endpointTimers.values()) {
        timer.cancel();
      }
      endpointTimers.clear();
    },
  };
}
