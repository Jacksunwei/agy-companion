import assert from "node:assert/strict";
import fs from "node:fs";
import { createTooltipController } from "../../src/dom.ts";
import { parseSettingsSnapshot } from "../../src/decoders.ts";
import { createSettingsView } from "../../src/settings.ts";
import type { AppState, SettingsSnapshot, UsageSummary } from "../../src/types.ts";
import { parseUsageSummary } from "../../src/usage_decoders.ts";
import type { FakeDomEnv, FakeElement } from "../fake_dom.ts";

export function loadFixture<T>(name: string): T {
  const url = new URL(`../fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as T;
}

export function loadActiveSnapshot(): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(loadFixture("settings_snapshot_active.json"));
  assert.ok(parsed !== null);
  return parsed;
}

export function loadOfflineSnapshot(): SettingsSnapshot {
  const parsed = parseSettingsSnapshot(loadFixture("settings_snapshot_day0_offline.json"));
  assert.ok(parsed !== null);
  return parsed;
}

export function loadUsage7d(): UsageSummary {
  const parsed = parseUsageSummary(loadFixture("usage_summary_7d.json"));
  assert.ok(parsed !== null);
  return parsed;
}

/** Fixture-only mirror: legacy fixtures describe a session through `stats`, so this copies
 * those numbers into a `session_usage` block to keep the old DOM assertions meaningful.
 * It must never be used to build a payload for a new test — write a log-shaped
 * `session_usage` instead, or a fold total can creep back into a rendered number. */
export function legacySessionUsageFromFold(stats: SettingsSnapshot["stats"]): SettingsSnapshot["session_usage"] {
  if (!stats) return null;
  const usage = stats.usage;
  const input = Math.max(0, usage.prompt_tokens);
  const cached = Math.min(input, Math.max(0, usage.cached_tokens));
  const byModel = stats.by_model ?? [];
  const isSubagent =
    byModel.length > 0 &&
    byModel.every(
      (row) => row.subagent != null && (row.subagent.requests ?? 0) >= (row.requests ?? 0),
    );
  return {
    scope: {
      conversation_id: "test-conversation",
      root_conversation_id: "test-root-conversation",
      is_subagent: isSubagent,
      conversation_count: 1,
      since_utc: null,
    },
    totals: {
      requests: usage.requests,
      input,
      cached,
      output: usage.output_tokens,
      reasoning: usage.reasoning_tokens,
      cache_hit_ratio: usage.cache_hit_ratio,
    },
    by_model: byModel,
    generated_at_utc: "2026-05-15T10:00:00Z",
    last_persisted_at_utc: "2026-05-15T10:00:00Z",
  };
}

export function makeState(overrides: Partial<AppState> = {}): AppState {
  const base = {
    connected: true,
    standalone: false,
    hydratedFromInitialResult: true,
    initialTabApplied: true,
    tabPinnedByUser: false,
    activeTab: "monitor",
    snapshot: loadActiveSnapshot(),
    snapshotEpoch: 1,
    loadError: null,

    refreshing: false,
    saving: false,
    testing: false,
    clearing: false,
    updatingIntegration: false,
    reopenBusy: false,
    unhealthyStreak: 0,

    apiKeyDraft: "",
    geminiKeyEditOpen: false,
    clearConfirmOpen: false,
    disableProxyConfirmOpen: false,
    advOpen: false,
    keyFeedback: null,
    modelFeedback: null,
    advFeedback: null,
    catalogRefreshReminder: null,

    codexBusy: false,
    codexTesting: false,
    codexAuthorizeUrl: null,
    codexManualFallbackOpen: false,
    codexManualInputDraft: "",
    codexSignOutConfirmOpen: false,
    codexFeedback: null,
    codexModelFeedback: null,

    ollamaApiKeyDraft: "",
    ollamaKeyEditOpen: false,
    ollamaClearConfirmOpen: false,
    ollamaSaving: false,
    ollamaTesting: false,
    ollamaClearing: false,
    ollamaKeyFeedback: null,
    ollamaModelFeedback: null,

    agentProviderBusy: false,
    agentProviderTesting: null,
    grokBuildRuntimeInstalling: false,
    grokBuildApiKeyDraft: "",
    grokBuildKeyEditOpen: false,
    grokBuildClearConfirmOpen: false,
    agentProviderFeedback: {},
    agentStatusOverrides: {},

    usageRange: "7d",
    usageUnit: "usd",
    usageGroup: "model",
    usageSummary: null,
    usageLoading: false,
    usageError: null,
    usageEpoch: 0,

    toastMessage: null,
    ...overrides,
  } as AppState;
  const state = base;
  if (state.snapshot && state.snapshot.session_usage == null) {
    state.snapshot = { ...state.snapshot, session_usage: legacySessionUsageFromFold(state.snapshot.stats) };
  }
  return state;
}

export function createSettingsHarness(env: FakeDomEnv) {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const tooltip = createTooltipController(container as unknown as HTMLElement);
    const calls: string[] = [];
    const view = createSettingsView({
      advanced: {
        onSelectAccountPlan: (p) => calls.push(`plan:${p}`),
        onToggleAutoCheckUpdates: (enabled) => calls.push(`autoCheckUpdates:${enabled}`),
        onToggleAdvOpen: (o) => calls.push(`advOpen:${o}`),
        onRecheckIntegration: () => calls.push("recheck"),
        onOpenDisableProxyConfirm: () => calls.push("openDisableConfirm"),
        onCancelDisableProxy: () => calls.push("cancelDisable"),
        onDisableProxy: () => calls.push("disableProxy"),
        onEnableProxy: () => calls.push("enableProxy"),
      },
      providers: {
        gemini: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`draft:${d}`),
          onOpenKeyEdit: () => calls.push("openGeminiKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelGeminiKeyEdit"),
          onSaveKey: () => calls.push("saveKey"),
          onTestConnection: () => calls.push("testConn"),
          onToggleClearConfirm: () => calls.push("toggleClear"),
          onCancelClear: () => calls.push("cancelClear"),
          onClearKey: () => calls.push("clearKey"),
          onToggleModel: (id) => calls.push(`toggleModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreDefaults"),
        },
        codex: {
          onStartCodexLogin: () => calls.push("codexStart"),
          onOpenPendingCodexUrl: () => calls.push("codexOpenPending"),
          onCopyPendingCodexUrl: () => calls.push("codexCopyPending"),
          onCancelCodexLogin: () => calls.push("codexCancel"),
          onToggleCodexFallbackOpen: (o) => calls.push(`codexFallbackOpen:${o}`),
          onCodexManualInputChange: (d) => calls.push(`codexDraft:${d}`),
          onCompleteCodexLogin: () => calls.push("codexComplete"),
          onTestCodexConnection: () => calls.push("codexTest"),
          onToggleCodexSignOutConfirm: () => calls.push("codexToggleSignOut"),
          onCancelCodexSignOut: () => calls.push("codexCancelSignOut"),
          onDisconnectCodex: () => calls.push("codexDisconnect"),
          onToggleCodexModel: (id) => calls.push(`codexToggleModel:${id}`),
          onRestoreDefaultCodexModels: () => calls.push("codexRestoreDefaults"),
        },
        ollama: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`ollamaDraft:${d}`),
          onOpenKeyEdit: () => calls.push("openOllamaKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelOllamaKeyEdit"),
          onSaveKey: () => calls.push("saveOllamaKey"),
          onTestConnection: () => calls.push("testOllamaConn"),
          onToggleClearConfirm: () => calls.push("toggleOllamaClear"),
          onCancelClear: () => calls.push("cancelOllamaClear"),
          onClearKey: () => calls.push("clearOllamaKey"),
          onToggleModel: (id) => calls.push(`toggleOllamaModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreOllamaDefaults"),
        },
        ollamaLocal: {
          onToggleEnabled: (enabled) => calls.push(`ollamaLocalToggle:${enabled}`),
          onSaveConfig: (baseUrl, numCtx) => calls.push(`ollamaLocalSave:${baseUrl}:${numCtx ?? "default"}`),
          onTestConnection: () => calls.push("ollamaLocalTest"),
          onRefreshModels: () => calls.push("ollamaLocalRefresh"),
          onToggleModel: (id) => calls.push(`ollamaLocalToggleModel:${id}`),
          onRestoreDefaultModels: () => calls.push("ollamaLocalRestoreDefaults"),
        },
        openrouter: {
          onOpenExternalUrl: (url) => calls.push(`open:${url}`),
          onDraftChange: (d) => calls.push(`openrouterDraft:${d}`),
          onOpenKeyEdit: () => calls.push("openOpenRouterKeyEdit"),
          onCancelKeyEdit: () => calls.push("cancelOpenRouterKeyEdit"),
          onSaveKey: () => calls.push("saveOpenRouterKey"),
          onTestConnection: () => calls.push("testOpenRouterConn"),
          onToggleClearConfirm: () => calls.push("toggleOpenRouterClear"),
          onCancelClear: () => calls.push("cancelOpenRouterClear"),
          onClearKey: () => calls.push("clearOpenRouterKey"),
          onToggleZdr: (enabled) => calls.push(`openrouterZdr:${enabled}`),
          onToggleModel: (id) => calls.push(`toggleOpenRouterModel:${id}`),
          onRestoreDefaultModels: () => calls.push("restoreOpenRouterDefaults"),
          onRefreshCatalog: () => calls.push("refreshOpenRouterCatalog"),
        },
      },
      agentProviders: {
        onToggleEnabled: (id, enabled) => calls.push(`agentToggle:${id}:${enabled}`),
        onChangeDefaultMode: (id, mode) => calls.push(`agentMode:${id}:${mode}`),
        onSaveDefaultModel: (id, model) => calls.push(`agentModel:${id}:${model ?? ""}`),
        onTestProvider: (id) => calls.push(`agentTest:${id}`),
        onLoginProvider: (id) => calls.push(`agentLogin:${id}`),
        onOpenExternalUrl: (url) => calls.push(`open:${url}`),
        onGrokDraftChange: (d) => calls.push(`grokDraft:${d}`),
        onOpenGrokKeyEdit: () => calls.push("openGrokKeyEdit"),
        onCancelGrokKeyEdit: () => calls.push("cancelGrokKeyEdit"),
        onSaveGrokKey: () => calls.push("saveGrokKey"),
        onToggleGrokClearConfirm: () => calls.push("toggleGrokClear"),
        onCancelGrokClear: () => calls.push("cancelGrokClear"),
        onClearGrokKey: () => calls.push("clearGrokKey"),
        onInstallGrokRuntime: () => calls.push("installGrokRuntime"),
      },
      openCodeGo: {
        callTool: async () => ({ ok: false, error: "stub" }),
        onOpenExternalUrl: (url) => calls.push(`open:${url}`),
        tooltip,
      },
      tooltip,
    });
    container.append(view.root as unknown as FakeElement);
    return { view, root: view.root as unknown as FakeElement, calls, tooltip };
  };

