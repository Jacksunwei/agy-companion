import { DEFAULT_OLLAMA_LOCAL_CONFIG } from "./catalogs.ts";
import { el, type TooltipContent, type TooltipController } from "./dom.ts";
import {
  parseGetOllamaLocalModelsResult,
  validateOllamaLocalBaseUrl,
  validateOllamaLocalNumCtx,
} from "./ollama_local_decoders.ts";
import { setLiveOllamaLocalModels, setLiveOllamaLocalNumCtxOverride } from "./pricing.ts";
import { createModelChipStrip, type ModelChipItem } from "./provider_card.ts";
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
  InlineFeedback,
  LocalOllamaModelInfo,
  OllamaLocalSettingsPatch,
  SaveSettingsArgs,
  SettingsSnapshot,
  TestConnectionPayload,
} from "./types.ts";

const COMPACT_MODEL_THRESHOLD = 10;
const COMPACT_PRIMARY_COUNT = 8;
const DEFAULT_RESTORE_MODEL_LIMIT = 4;

export interface OllamaLocalSettingsActions {
  onToggleEnabled: (enabled: boolean) => void;
  onSaveConfig: (baseUrl: string, numCtx: number | null) => void;
  onTestConnection: () => void;
  onRefreshModels: () => void;
  onToggleModel: (modelId: string) => void;
  onRestoreDefaultModels: () => void;
}

export interface OllamaLocalActionsDeps {
  state: AppState;
  isDestroyed: () => boolean;
  callTool: <K extends AllowedSidecarTool, T>(
    name: K,
    args: SidecarToolArgsMap[K],
    parser: (raw: unknown) => T | null,
  ) => Promise<SidecarApiOutcome<T>>;
  parseSettingsSnapshot: (raw: unknown) => SettingsSnapshot | null;
  parseTestConnectionPayload: (raw: unknown) => TestConnectionPayload | null;
  applySnapshot: (snap: SettingsSnapshot) => void;
  updateSettingsViews: () => void;
  renderActiveTab: () => void;
  renderAll: () => void;
}

export interface OllamaLocalActionsController extends OllamaLocalSettingsActions {
  loadModels: (forceRefresh: boolean) => Promise<void>;
  clearTimers: () => void;
}

export function createOllamaLocalActions(
  deps: OllamaLocalActionsDeps,
): OllamaLocalActionsController {
  const { state } = deps;
  const feedbackTimer = createAutoDismissTimer();
  const modelFeedbackTimer = createAutoDismissTimer();
  let catalogReqId = 0;

  function setFeedback(feedback: InlineFeedback | null, autoDismissMs?: number): void {
    feedbackTimer.cancel();
    state.ollamaLocalFeedback = feedback;
    if (feedback !== null && autoDismissMs && autoDismissMs > 0) {
      feedbackTimer.schedule(autoDismissMs, () => {
        if (state.ollamaLocalFeedback === feedback) {
          state.ollamaLocalFeedback = null;
          deps.updateSettingsViews();
        }
      });
    }
  }

  function setModelFeedback(feedback: InlineFeedback | null): void {
    modelFeedbackTimer.cancel();
    state.ollamaLocalModelFeedback = feedback;
    if (feedback?.tone === "ok") {
      modelFeedbackTimer.schedule(FEEDBACK_AUTO_DISMISS_MS, () => {
        if (state.ollamaLocalModelFeedback === feedback) {
          state.ollamaLocalModelFeedback = null;
          deps.updateSettingsViews();
        }
      });
    }
  }

  async function loadModels(forceRefresh: boolean): Promise<void> {
    if (!state.connected || state.standalone || deps.isDestroyed()) return;
    if (state.sidecarStatus === "session_expired") return;
    catalogReqId += 1;
    const reqId = catalogReqId;
    state.ollamaLocalCatalogLoading = true;
    if (forceRefresh) {
      state.ollamaLocalCatalogError = null;
    }
    deps.updateSettingsViews();

    const args: SidecarToolArgsMap["get_ollama_local_models"] = forceRefresh
      ? { force_refresh: true }
      : {};
    const outcome = await deps.callTool(
      "get_ollama_local_models",
      args,
      parseGetOllamaLocalModelsResult,
    );
    if (deps.isDestroyed() || reqId !== catalogReqId) return;
    state.ollamaLocalCatalogLoading = false;
    state.ollamaLocalCatalogFetched = true;

    if (outcome.ok) {
      state.ollamaLocalReachable = outcome.data.reachable;
      state.ollamaLocalModels = outcome.data.models;
      state.ollamaLocalCatalogError = outcome.data.error;
      const numCtx = state.snapshot?.config.providers.ollama_local?.num_ctx ?? null;
      setLiveOllamaLocalModels(outcome.data.models, numCtx);
      if (forceRefresh) {
        if (outcome.data.reachable) {
          const n = outcome.data.models.length;
          setFeedback(
            {
              tone: "ok",
              text: `Synced ${n} local ${n === 1 ? "model" : "models"}`,
            },
            FEEDBACK_AUTO_DISMISS_MS,
          );
        } else if (outcome.data.error) {
          setFeedback({ tone: "err", text: outcome.data.error });
        }
      }
      deps.renderActiveTab();
    } else {
      state.ollamaLocalReachable = false;
      state.ollamaLocalCatalogError = outcome.error;
      deps.updateSettingsViews();
    }
  }

  async function savePatch(
    patch: OllamaLocalSettingsPatch,
    opts: {
      feedbackText?: string | null;
      modelFeedback?: boolean;
      refreshModelsAfter?: boolean;
    } = {},
  ): Promise<boolean> {
    if (!state.connected || state.standalone || isWriteInFlight(state)) return false;
    const wasEnabled = state.snapshot?.config.providers.ollama_local?.enabled === true;
    state.snapshotEpoch += 1;
    state.ollamaLocalBusy = true;
    if (opts.modelFeedback) {
      setModelFeedback(null);
    } else {
      setFeedback(null);
    }
    deps.updateSettingsViews();

    const args: SaveSettingsArgs = {
      providers: { ollama_local: patch },
    };
    const outcome = await deps.callTool("save_settings", args, deps.parseSettingsSnapshot);
    state.ollamaLocalBusy = false;
    if (deps.isDestroyed()) return false;

    if (outcome.ok) {
      state.snapshotEpoch += 1;
      const nextCfg =
        outcome.data.config.providers.ollama_local ?? DEFAULT_OLLAMA_LOCAL_CONFIG;
      setLiveOllamaLocalNumCtxOverride(nextCfg.num_ctx);

      if (opts.modelFeedback) {
        const count = nextCfg.enabled_models.length;
        setModelFeedback(
          count > 0
            ? {
                tone: "ok",
                text:
                  opts.feedbackText ??
                  `Saved \u00b7 ${count} ${count === 1 ? "model" : "models"} enabled`,
              }
            : null,
        );
      } else if (opts.feedbackText) {
        setFeedback({ tone: "ok", text: opts.feedbackText }, FEEDBACK_AUTO_DISMISS_MS);
      }

      if (nextCfg.enabled || wasEnabled) {
        state.catalogRefreshReminder = createCatalogRefreshReminder(
          state.snapshot,
          outcome.data,
          Date.now(),
        );
      }
      deps.applySnapshot(outcome.data);

      // Note: applySnapshot triggers lazy loadModels(false) on false -> true enable transition.
      // When already enabled and base_url changed, force-refresh discovery immediately.
      if (opts.refreshModelsAfter && nextCfg.enabled && wasEnabled) {
        void loadModels(true);
      }
      return true;
    } else {
      if (opts.modelFeedback) {
        setModelFeedback({ tone: "err", text: outcome.error });
      } else {
        setFeedback({ tone: "err", text: outcome.error });
      }
      deps.renderAll();
      return false;
    }
  }

  async function testConnection(): Promise<void> {
    if (
      !state.connected ||
      state.standalone ||
      state.ollamaLocalTesting ||
      isWriteInFlight(state)
    ) {
      return;
    }
    const pendingFeedback: InlineFeedback = { tone: "info", text: "Testing connection\u2026" };
    state.ollamaLocalTesting = true;
    setFeedback(pendingFeedback);
    deps.updateSettingsViews();

    const outcome = await deps.callTool(
      "test_connection",
      { provider: "ollama_local" },
      deps.parseTestConnectionPayload,
    );
    state.ollamaLocalTesting = false;
    if (deps.isDestroyed()) return;

    if (state.ollamaLocalFeedback === pendingFeedback) {
      if (outcome.ok) {
        setFeedback(
          {
            tone: outcome.data.ok ? "ok" : "err",
            text: outcome.data.message,
          },
          outcome.data.ok ? FEEDBACK_AUTO_DISMISS_MS : undefined,
        );
      } else {
        setFeedback({ tone: "err", text: outcome.error });
      }
    }
    deps.updateSettingsViews();

    if (outcome.ok && outcome.data.ok && state.snapshot?.config.providers.ollama_local?.enabled) {
      void loadModels(false);
    }
  }

  return {
    loadModels,
    onToggleEnabled: (enabled) => {
      void savePatch(
        { enabled },
        { feedbackText: enabled ? "Ollama Local enabled" : "Ollama Local turned off" },
      );
    },
    onSaveConfig: (baseUrl, numCtx) => {
      const current = state.snapshot?.config.providers.ollama_local ?? DEFAULT_OLLAMA_LOCAL_CONFIG;
      const baseUrlChanged = baseUrl !== current.base_url;
      const patch: OllamaLocalSettingsPatch = {
        base_url: baseUrl,
        num_ctx: numCtx,
      };
      void savePatch(patch, {
        feedbackText: "Settings saved",
        refreshModelsAfter: baseUrlChanged,
      });
    },
    onTestConnection: () => {
      void testConnection();
    },
    onRefreshModels: () => {
      void loadModels(true);
    },
    onToggleModel: (modelId) => {
      const current = state.snapshot?.config.providers.ollama_local?.enabled_models ?? [];
      const next = current.includes(modelId)
        ? current.filter((m) => m !== modelId)
        : [...current, modelId];
      void savePatch({ enabled_models: next }, { modelFeedback: true });
    },
    onRestoreDefaultModels: () => {
      const discovered = state.ollamaLocalModels ?? [];
      if (discovered.length === 0) return;
      const toolCapable = discovered.filter((m) => m.supports_tools);
      const source = toolCapable.length > 0 ? toolCapable : discovered;
      const picks = source.slice(0, DEFAULT_RESTORE_MODEL_LIMIT).map((m) => m.id);
      void savePatch(
        { enabled_models: picks },
        {
          modelFeedback: true,
          feedbackText: `Enabled ${picks.length} local ${picks.length === 1 ? "model" : "models"}`,
        },
      );
    },
    clearTimers: () => {
      feedbackTimer.cancel();
      modelFeedbackTimer.cancel();
    },
  };
}

function formatContextLabel(ctx: number | null | undefined): string | null {
  if (!ctx || !Number.isFinite(ctx) || ctx <= 0) return null;
  if (ctx >= 1_000_000) {
    const m = (ctx / 1_000_000).toFixed(2).replace(/\.?0+$/, "");
    return `${m}M context`;
  }
  if (ctx >= 1_000) {
    return `${Math.round(ctx / 1_000)}K context`;
  }
  return `${Math.round(ctx)} context`;
}

function formatModelSize(sizeBytes: number | null): string | null {
  if (sizeBytes === null || !Number.isFinite(sizeBytes) || sizeBytes <= 0) return null;
  const gb = sizeBytes / 1_000_000_000;
  if (gb >= 1) {
    return `${gb.toFixed(gb >= 10 ? 0 : 1)} GB`;
  }
  const mb = Math.max(1, Math.round(sizeBytes / 1_000_000));
  return `${mb} MB`;
}

function buildLocalOllamaTooltip(
  model: LocalOllamaModelInfo,
  numCtxOverride: number | null,
): TooltipContent {
  const descParts: string[] = [];
  if (model.parameter_size) descParts.push(model.parameter_size);
  if (model.quantization_level) descParts.push(model.quantization_level);
  const sizeStr = formatModelSize(model.size_bytes);
  if (sizeStr) descParts.push(sizeStr);
  let desc =
    descParts.length > 0
      ? `Local Ollama model (${descParts.join(" \u00b7 ")}).`
      : "Local Ollama model running on your Ollama server.";
  if (!model.supports_tools) {
    desc += " Tool calling not advertised \u2014 agentic tool calls may fail or be ignored.";
  }

  const metaParts: string[] = [];
  if (numCtxOverride !== null) {
    const ov = formatContextLabel(numCtxOverride);
    if (ov) metaParts.push(`${ov} (override)`);
  } else {
    const ctx = formatContextLabel(model.context_window);
    if (ctx) metaParts.push(ctx);
  }
  if (model.supports_tools) metaParts.push("Tools");
  if (model.supports_vision) metaParts.push("Vision");
  if (model.supports_thinking) metaParts.push("Thinking");
  metaParts.push("Ollama Local");

  return {
    title: model.display_name,
    badge: model.id,
    publisher: model.family,
    desc,
    meta: metaParts.join(" \u00b7 "),
    price: { inputPerM: 0, cachedPerM: 0, outputPerM: 0 },
  };
}

function buildMissingModelTooltip(modelId: string): TooltipContent {
  return {
    title: modelId,
    titleTone: "warn",
    badge: modelId,
    desc: "Saved in config, but not currently reported by this Ollama server. Pull it again or click to remove.",
    meta: "Missing locally \u00b7 Ollama Local",
    price: { inputPerM: 0, cachedPerM: 0, outputPerM: 0 },
  };
}

export interface OllamaLocalSettingsController {
  root: HTMLElement;
  update: (state: AppState, writeBusy: boolean) => void;
  destroy: () => void;
}

export function createOllamaLocalSettingsCard(
  actions: OllamaLocalSettingsActions,
  tooltip: TooltipController,
): OllamaLocalSettingsController {
  const card = el("section", "card prov-card");
  card.setAttribute("data-provider", "ollama-local");

  // Header
  const hdr = el("div", "prov-hdr");
  const provId = el("div", "prov-id");
  const titleEl = el("h3", "prov-title", "Ollama Local");
  titleEl.id = "ollama-local-title";
  provId.append(titleEl);

  const statusTag = el("span", "tag");
  const statusDot = el("span", "sdot");
  statusDot.hidden = true;
  const statusText = el("span", null, "Off");
  statusTag.append(statusDot, statusText);
  provId.append(statusTag);

  const inlineStatusEl = el("span", "prov-inline-status");
  inlineStatusEl.setAttribute("role", "status");
  inlineStatusEl.hidden = true;
  provId.append(inlineStatusEl);

  const provActions = el("div", "prov-actions");
  const testBtn = el("button", "btn btn-sm", "Test");
  testBtn.type = "button";
  testBtn.hidden = true;
  testBtn.disabled = true;

  const enableSwitch = el("button", "ui-switch is-ok");
  enableSwitch.id = "ollama-local-enable-switch";
  enableSwitch.type = "button";
  enableSwitch.setAttribute("role", "switch");
  enableSwitch.setAttribute("aria-labelledby", "ollama-local-title");
  enableSwitch.setAttribute("aria-checked", "false");
  enableSwitch.append(el("span", "ui-switch-thumb"));

  provActions.append(testBtn, enableSwitch);
  hdr.append(provId, provActions);
  card.append(hdr);

  // Subtitle shown while Off
  const offNoteEl = el(
    "div",
    "status-line",
    "Run local Ollama models on this machine ($0.00). No API key required.",
  );
  card.append(offNoteEl);

  // Endpoint & optional num_ctx form (visible when enabled)
  const form = el("form", "olocal-form");
  form.setAttribute("aria-labelledby", "ollama-local-title");
  form.setAttribute("novalidate", "");
  form.hidden = true;

  const urlRow = el("div", "key-row");
  const urlLabel = el("label", "visually-hidden", "Ollama Local server URL");
  urlLabel.setAttribute("for", "ollama-local-base-url");
  const urlInput = el("input", "inp mono");
  urlInput.id = "ollama-local-base-url";
  urlInput.name = "base_url";
  urlInput.type = "url";
  urlInput.autocomplete = "off";
  urlInput.setAttribute("autocorrect", "off");
  urlInput.setAttribute("autocapitalize", "none");
  urlInput.spellcheck = false;
  urlInput.setAttribute("enterkeyhint", "done");
  urlInput.placeholder = DEFAULT_OLLAMA_LOCAL_CONFIG.base_url;
  urlInput.setAttribute("aria-invalid", "false");

  const urlActRow = el("div", "act-row key-act-row");
  const saveBtn = el("button", "btn btn-primary btn-sm", "Save");
  saveBtn.type = "submit";
  saveBtn.disabled = true;
  urlActRow.append(saveBtn);
  urlRow.append(urlLabel, urlInput, urlActRow);

  const ctxRow = el("div", "olocal-ctx-row");
  const ctxLabel = el("label", "olocal-ctx-label", "Context override");
  ctxLabel.setAttribute("for", "ollama-local-num-ctx");
  const ctxInput = el("input", "inp mono olocal-ctx-inp");
  ctxInput.id = "ollama-local-num-ctx";
  ctxInput.name = "num_ctx";
  ctxInput.type = "text";
  ctxInput.setAttribute("inputmode", "numeric");
  ctxInput.autocomplete = "off";
  ctxInput.setAttribute("autocorrect", "off");
  ctxInput.setAttribute("autocapitalize", "none");
  ctxInput.spellcheck = false;
  ctxInput.setAttribute("enterkeyhint", "done");
  ctxInput.placeholder = "Model default";
  ctxInput.setAttribute("aria-describedby", "ollama-local-ctx-hint");
  ctxInput.setAttribute("aria-invalid", "false");
  const ctxHint = el(
    "span",
    "olocal-ctx-hint",
    "tokens (recommended: 65536\u2013131072; blank = Ollama default)",
  );
  ctxHint.id = "ollama-local-ctx-hint";
  ctxRow.append(ctxLabel, ctxInput, ctxHint);

  form.append(urlRow, ctxRow);
  card.append(form);

  const feedbackEl = el("div", "status-line");
  feedbackEl.id = "ollama-local-feedback";
  feedbackEl.setAttribute("role", "status");
  feedbackEl.hidden = true;
  card.append(feedbackEl);

  // Discovered models chip strip
  const catalogSyncBtn = el("button", "or-refresh-btn", "\u21bb");
  catalogSyncBtn.type = "button";
  catalogSyncBtn.title = "Refresh local Ollama models";
  catalogSyncBtn.setAttribute("aria-label", "Refresh local Ollama models");

  const toggleModelsRow = el("div", "act-row");
  const toggleModelsBtn = el("button", "lnk");
  toggleModelsBtn.type = "button";
  toggleModelsRow.append(toggleModelsBtn);
  toggleModelsRow.hidden = true;

  const emptyCatalogNote = el("div", "status-line");
  emptyCatalogNote.hidden = true;

  const chipStripCtrl = createModelChipStrip({
    ariaLabel: "Enabled Ollama Local models",
    tooltip,
    countClass: "sec-count num",
    initialCountText: "0 enabled",
    feedbackPlacement: "count",
    headerRightExtras: [catalogSyncBtn],
    belowChipsSlot: [toggleModelsRow, emptyCatalogNote],
    onToggleModel: (id) => actions.onToggleModel(id),
    onRestoreDefaultModels: () => actions.onRestoreDefaultModels(),
  });
  chipStripCtrl.root.hidden = true;
  card.append(chipStripCtrl.root);

  let currentEnabled = false;
  let savedBaseUrl = DEFAULT_OLLAMA_LOCAL_CONFIG.base_url;
  let savedNumCtx: number | null = null;
  let urlDraft = savedBaseUrl;
  let numCtxDraft = "";
  let urlTouched = false;
  let ctxTouched = false;
  let clientValidationError: string | null = null;
  let modelsExpanded = false;
  let lastCanCall = false;
  let lastWriteBusy = false;
  let lastTesting = false;
  let lastStateFeedback: InlineFeedback | null = null;

  const syncAriaDescribedBy = (
    input: HTMLInputElement,
    baseIds: ReadonlyArray<string>,
    errorShown: boolean,
  ): void => {
    const ids = [...baseIds];
    if (errorShown) ids.push("ollama-local-feedback");
    if (ids.length > 0) {
      input.setAttribute("aria-describedby", ids.join(" "));
    } else {
      input.removeAttribute("aria-describedby");
    }
  };

  const isDirty = (): boolean => {
    const savedCtxStr = savedNumCtx !== null ? String(savedNumCtx) : "";
    return urlDraft.trim() !== savedBaseUrl || numCtxDraft.trim() !== savedCtxStr;
  };

  const syncSaveAndTestButtons = (): void => {
    const dirty = isDirty();
    saveBtn.disabled = !lastCanCall || lastWriteBusy || !dirty;
    testBtn.disabled = !lastCanCall || lastWriteBusy || lastTesting || dirty;
  };

  const renderFeedback = (serverFeedback: InlineFeedback | null): void => {
    if (clientValidationError) {
      inlineStatusEl.hidden = true;
      feedbackEl.className = "status-line err";
      feedbackEl.textContent = clientValidationError;
      feedbackEl.hidden = false;
      return;
    }
    if (serverFeedback && serverFeedback.text.length > 0) {
      if (serverFeedback.tone === "err") {
        inlineStatusEl.hidden = true;
        feedbackEl.className = "status-line err";
        feedbackEl.textContent = serverFeedback.text;
        feedbackEl.hidden = false;
      } else {
        inlineStatusEl.className = `prov-inline-status ${serverFeedback.tone}`;
        inlineStatusEl.textContent = serverFeedback.text;
        inlineStatusEl.hidden = false;
        feedbackEl.hidden = true;
      }
      return;
    }
    inlineStatusEl.hidden = true;
    feedbackEl.hidden = true;
  };

  const runFieldValidation = (mode: "url" | "ctx" | "all"): HTMLElement | null => {
    let urlErr: string | null = null;
    let ctxErr: string | null = null;

    if (mode === "url" || mode === "all") {
      urlErr = validateOllamaLocalBaseUrl(urlDraft);
      urlInput.setAttribute("aria-invalid", urlErr ? "true" : "false");
      syncAriaDescribedBy(urlInput, [], Boolean(urlErr));
    }
    if (mode === "ctx" || mode === "all") {
      const ctxRes = validateOllamaLocalNumCtx(numCtxDraft);
      ctxErr = ctxRes.ok ? null : ctxRes.error;
      ctxInput.setAttribute("aria-invalid", ctxErr ? "true" : "false");
      syncAriaDescribedBy(ctxInput, ["ollama-local-ctx-hint"], Boolean(ctxErr));
    }

    clientValidationError = urlErr ?? ctxErr;
    renderFeedback(lastStateFeedback);
    if (urlErr) return urlInput;
    if (ctxErr) return ctxInput;
    return null;
  };

  const submitConfig = (): void => {
    if (!lastCanCall || lastWriteBusy || !isDirty()) return;
    const firstInvalid = runFieldValidation("all");
    if (firstInvalid) {
      firstInvalid.focus();
      return;
    }
    const ctxRes = validateOllamaLocalNumCtx(numCtxDraft);
    if (!ctxRes.ok) {
      ctxInput.focus();
      return;
    }
    actions.onSaveConfig(urlDraft.trim(), ctxRes.value);
  };

  enableSwitch.addEventListener("click", () => {
    if (enableSwitch.disabled) return;
    clientValidationError = null;
    actions.onToggleEnabled(!currentEnabled);
  });

  testBtn.addEventListener("click", () => {
    if (testBtn.disabled) return;
    actions.onTestConnection();
  });

  catalogSyncBtn.addEventListener("click", () => {
    if (catalogSyncBtn.disabled) return;
    actions.onRefreshModels();
  });

  toggleModelsBtn.addEventListener("click", () => {
    modelsExpanded = !modelsExpanded;
    if (lastUpdateArgs) {
      update(lastUpdateArgs.state, lastUpdateArgs.writeBusy);
    }
  });

  urlInput.addEventListener("input", () => {
    urlDraft = urlInput.value;
    urlTouched = true;
    // Clear existing errors on input once resolved (never yell mid-typing)
    if (urlInput.getAttribute("aria-invalid") === "true" && !validateOllamaLocalBaseUrl(urlDraft)) {
      urlInput.setAttribute("aria-invalid", "false");
      syncAriaDescribedBy(urlInput, [], false);
      const ctxRes = validateOllamaLocalNumCtx(numCtxDraft);
      clientValidationError = ctxTouched && !ctxRes.ok ? ctxRes.error : null;
      renderFeedback(lastStateFeedback);
    }
    syncSaveAndTestButtons();
  });

  urlInput.addEventListener("blur", () => {
    if (urlTouched) {
      runFieldValidation("url");
    }
  });

  ctxInput.addEventListener("input", () => {
    numCtxDraft = ctxInput.value;
    ctxTouched = true;
    if (ctxInput.getAttribute("aria-invalid") === "true" && validateOllamaLocalNumCtx(numCtxDraft).ok) {
      ctxInput.setAttribute("aria-invalid", "false");
      syncAriaDescribedBy(ctxInput, ["ollama-local-ctx-hint"], false);
      const urlErr = urlTouched ? validateOllamaLocalBaseUrl(urlDraft) : null;
      clientValidationError = urlErr;
      renderFeedback(lastStateFeedback);
    }
    syncSaveAndTestButtons();
  });

  ctxInput.addEventListener("blur", () => {
    if (ctxTouched) {
      runFieldValidation("ctx");
    }
  });

  const handleInputKeydown = (event: KeyboardEvent): void => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      submitConfig();
    }
  };
  urlInput.addEventListener("keydown", handleInputKeydown);
  ctxInput.addEventListener("keydown", handleInputKeydown);

  saveBtn.addEventListener("click", (event) => {
    event.preventDefault();
    submitConfig();
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    submitConfig();
  });

  let lastUpdateArgs: { state: AppState; writeBusy: boolean } | null = null;

  const update = (state: AppState, writeBusy: boolean): void => {
    lastUpdateArgs = { state, writeBusy };
    const cfg = state.snapshot?.config.providers.ollama_local ?? DEFAULT_OLLAMA_LOCAL_CONFIG;
    const canCall = state.connected && !state.standalone;
    const enabled = cfg.enabled === true;
    const busy = state.ollamaLocalBusy === true;
    const testing = state.ollamaLocalTesting === true;
    const catalogLoading = state.ollamaLocalCatalogLoading === true;
    const catalogFetched = state.ollamaLocalCatalogFetched === true;
    const reachable = state.ollamaLocalReachable ?? null;
    const discovered = state.ollamaLocalModels ?? [];
    const catalogError = state.ollamaLocalCatalogError ?? null;
    const feedback = state.ollamaLocalFeedback ?? null;
    const modelFeedback = state.ollamaLocalModelFeedback ?? null;

    const prevSavedBaseUrl = savedBaseUrl;
    const prevSavedNumCtx = savedNumCtx;
    currentEnabled = enabled;
    savedBaseUrl = cfg.base_url;
    savedNumCtx = cfg.num_ctx;
    lastCanCall = canCall;
    lastWriteBusy = writeBusy;
    lastTesting = testing;
    lastStateFeedback = feedback;

    // Sync inputs with server values unless user is actively typing in them or holds an unsaved edit
    const savedCtxStr = savedNumCtx !== null ? String(savedNumCtx) : "";
    const prevCtxStr = prevSavedNumCtx !== null ? String(prevSavedNumCtx) : "";
    if (
      document.activeElement !== urlInput &&
      (urlDraft === prevSavedBaseUrl || !urlTouched)
    ) {
      urlDraft = savedBaseUrl;
      urlInput.value = savedBaseUrl;
      urlTouched = false;
    }
    if (
      document.activeElement !== ctxInput &&
      (numCtxDraft === prevCtxStr || !ctxTouched)
    ) {
      numCtxDraft = savedCtxStr;
      ctxInput.value = savedCtxStr;
      ctxTouched = false;
    }

    // Status tag
    if (!enabled) {
      statusTag.className = "tag";
      statusDot.hidden = true;
      statusText.textContent = "Off";
    } else if (catalogLoading && !catalogFetched) {
      statusTag.className = "tag";
      statusDot.hidden = true;
      statusText.textContent = "Checking\u2026";
    } else if (reachable === true) {
      statusTag.className = "tag tag-ok";
      statusDot.className = "sdot ok";
      statusDot.hidden = false;
      const n = discovered.length;
      statusText.textContent = `Connected \u00b7 ${n} ${n === 1 ? "model" : "models"}`;
    } else if (reachable === false) {
      statusTag.className = "tag tag-warn";
      statusDot.className = "sdot warn";
      statusDot.hidden = false;
      statusText.textContent = "Offline";
    } else {
      statusTag.className = "tag tag-ok";
      statusDot.className = "sdot ok";
      statusDot.hidden = false;
      statusText.textContent = "Enabled";
    }

    enableSwitch.setAttribute("aria-checked", String(enabled));
    enableSwitch.disabled = !canCall || writeBusy;

    testBtn.hidden = !enabled;
    testBtn.textContent = testing ? "Testing\u2026" : "Test";

    offNoteEl.hidden = enabled;
    form.hidden = !enabled;

    urlInput.disabled = !canCall || writeBusy;
    ctxInput.disabled = !canCall || writeBusy;
    saveBtn.textContent = busy ? "Saving\u2026" : "Save";
    syncSaveAndTestButtons();
    renderFeedback(feedback);

    if (!enabled) {
      chipStripCtrl.update({
        visible: false,
        items: [],
        enabledIds: new Set(),
        canCall,
        writeBusy,
      });
      return;
    }

    catalogSyncBtn.disabled = !canCall || catalogLoading;

    const enabledList = cfg.enabled_models;
    const enabledSet = new Set(enabledList);
    const discoveredIds = new Set(discovered.map((m) => m.id));
    const missingEnabledIds = enabledList.filter((id) => !discoveredIds.has(id));

    const allChipItems: ModelChipItem[] = [
      ...discovered.map((model): ModelChipItem => ({
        id: model.id,
        label: model.display_name,
        extraClass: model.supports_tools ? undefined : "is-noncoding",
        badge: model.supports_tools
          ? null
          : { className: "m-chip-warn", text: "No tools" },
        tooltip: { kind: "info", content: buildLocalOllamaTooltip(model, cfg.num_ctx) },
      })),
      ...missingEnabledIds.map((id): ModelChipItem => ({
        id,
        label: id,
        extraClass: "is-custom",
        badge: { className: "m-chip-warn", text: "Missing" },
        tooltip: { kind: "info", content: buildMissingModelTooltip(id) },
      })),
    ];

    const compactItems = allChipItems.filter(
      (item, idx) => idx < COMPACT_PRIMARY_COUNT || enabledSet.has(item.id),
    );
    const canCollapse =
      allChipItems.length > COMPACT_MODEL_THRESHOLD && compactItems.length < allChipItems.length;
    const visibleItems = canCollapse && !modelsExpanded ? compactItems : allChipItems;

    toggleModelsRow.hidden = !canCollapse;
    if (canCollapse) {
      toggleModelsBtn.textContent = modelsExpanded
        ? "Show fewer"
        : `Show all ${allChipItems.length} models`;
      toggleModelsBtn.setAttribute("aria-expanded", String(modelsExpanded));
      toggleModelsBtn.disabled = !canCall || writeBusy;
    }

    if (allChipItems.length === 0) {
      if (catalogLoading) {
        emptyCatalogNote.className = "status-line";
        emptyCatalogNote.textContent = "Discovering local Ollama models\u2026";
        emptyCatalogNote.hidden = false;
      } else if (reachable === false) {
        emptyCatalogNote.className = "status-line warn";
        emptyCatalogNote.textContent =
          catalogError ??
          `Cannot reach Ollama at ${cfg.base_url}. Start Ollama and click Refresh.`;
        emptyCatalogNote.hidden = false;
      } else if (catalogFetched) {
        emptyCatalogNote.className = "status-line";
        emptyCatalogNote.textContent =
          "No local chat models found. Run ollama pull <model> and click Refresh.";
        emptyCatalogNote.hidden = false;
      } else {
        emptyCatalogNote.hidden = true;
      }
    } else {
      emptyCatalogNote.hidden = true;
    }

    chipStripCtrl.update({
      visible: true,
      items: visibleItems,
      enabledIds: enabledSet,
      canCall,
      writeBusy,
      feedback: modelFeedback,
      zeroNoticeHidden: discovered.length === 0 || enabledSet.size > 0,
    });
  };

  return {
    root: card,
    update,
    destroy: () => {
      chipStripCtrl.destroy();
      tooltip.hideIfInside(card);
    },
  };
}
