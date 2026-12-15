import assert from "node:assert/strict";
import fs from "node:fs";
import { afterEach, beforeEach, describe, it } from "node:test";
import { setImmediate } from "node:timers/promises";
import { mountApp } from "../src/app.ts";
import { destroyQuotaPopover } from "../src/codex_limits.ts";
import { createTooltipController } from "../src/dom.ts";
import { computeMonitorSignature } from "../src/monitor.ts";
import { createOpenRouterLimitsView } from "../src/openrouter_limits.ts";
import {
  deriveOpenRouterPublisher,
  filterOpenRouterCatalog,
  findCatalogModel,
  formatOpenRouterCodingReason,
  hasColonModifier,
  isValidOpenRouterSlug,
  toOpenRouterCatalogUpstreamId,
  toOpenRouterConfigModelId,
} from "../src/openrouter_catalog.ts";
import {
  ZDR_SUBTITLE_OFF,
  ZDR_SUBTITLE_ON,
  createOpenRouterSettingsCard,
  type OpenRouterSettingsActions,
} from "../src/openrouter_settings.ts";
import { setLiveOpenRouterModelPrices } from "../src/pricing.ts";
import { computeUsageSignature } from "../src/usage.ts";
import { DEFAULT_ENABLED_OPENROUTER_MODELS } from "../src/catalogs.ts";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import {
  type AppState,
  type OpenRouterKeyStatusSnapshot,
  type OpenRouterModelInfo,
  type SettingsSnapshot,
} from "../src/types.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

function loadActiveSnapshot(): SettingsSnapshot {
  const url = new URL("./fixtures/settings_snapshot_active.json", import.meta.url);
  const parsed = parseSettingsSnapshot(JSON.parse(fs.readFileSync(url, "utf8")));
  assert.ok(parsed !== null);
  return parsed;
}

const SAMPLE_CATALOG: OpenRouterModelInfo[] = [
  {
    id: "anthropic/claude-opus-5.5",
    name: "Claude Opus 5.5",
    context_length: 1_000_000,
    max_output_tokens: 128_000,
    pricing: {
      prompt: 0.000004,
      completion: 0.00002,
      input_cache_read: 0.0000004,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: true,
    zdr_strict: true,
  },
  {
    id: "google/gemini-4-neon",
    name: "Gemini 4 Neon",
    context_length: 1_048_576,
    max_output_tokens: 65_536,
    pricing: {
      prompt: 0.000003,
      completion: 0.000015,
      input_cache_read: 0.0000003,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: true,
    zdr_strict: false,
  },
  {
    id: "qwen/qwen4-max",
    name: "Qwen4 Max",
    context_length: 1_000_000,
    max_output_tokens: 128_000,
    pricing: {
      prompt: 0.00000142,
      completion: 0.00000427,
      input_cache_read: 0.000000142,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: false,
    zdr_strict: false,
  },
  {
    id: "z-ai/glm-5.3",
    name: "GLM-5.3",
    context_length: 1_048_576,
    max_output_tokens: 65_536,
    pricing: {
      prompt: 0.00000007,
      completion: 0.0000014,
      input_cache_read: null,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: false,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: true,
    zdr_strict: true,
  },
  {
    id: "deepseek/deepseek-v4.1-flash-1214",
    name: "DeepSeek V4.1 Flash",
    context_length: 1_048_576,
    max_output_tokens: 65_536,
    pricing: {
      prompt: 0.0000001,
      completion: 0.0000004,
      input_cache_read: 0.000000002,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: true,
    zdr_strict: false,
  },
  {
    id: "deepseek/deepseek-v4.1-flash-1017:tee",
    name: "DeepSeek V4.1 Flash (TEE)",
    context_length: 1_048_576,
    max_output_tokens: 65_536,
    pricing: {
      prompt: 0.0000003,
      completion: 0.0000012,
      input_cache_read: 0.00000003,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: true,
    zdr_strict: true,
  },
  {
    id: "google/gemma-4-31b-it:free",
    name: "Gemma 4 31B (Free)",
    context_length: 262_144,
    max_output_tokens: 32_768,
    pricing: {
      prompt: 0,
      completion: 0,
      input_cache_read: null,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: true,
    supports_vision: true,
    supports_tools: true,
    supports_structured_outputs: true,
    coding_ready: true,
    coding_filter_reasons: [],
    zdr_supported: false,
    zdr_strict: false,
  },
  {
    id: "perplexity/sonar-pro",
    name: "Sonar Pro",
    context_length: 200_000,
    max_output_tokens: 8_192,
    pricing: {
      prompt: 0.000003,
      completion: 0.000015,
      input_cache_read: null,
      input_cache_write: null,
      request: null,
      image: null,
    },
    supports_reasoning: false,
    supports_vision: false,
    supports_tools: false,
    supports_structured_outputs: false,
    coding_ready: false,
    coding_filter_reasons: ["no_tools", "non_coding_specialty"],
    zdr_supported: true,
    zdr_strict: true,
  },
];

function makeKeyStatus(
  overrides: Partial<OpenRouterKeyStatusSnapshot> = {},
): OpenRouterKeyStatusSnapshot {
  return {
    label: "dev-key",
    limit_usd: 50,
    limit_remaining_usd: 35,
    limit_reset: "monthly",
    include_byok_in_limit: false,
    usage_usd: 15,
    usage_daily_usd: 1.25,
    usage_weekly_usd: 6.5,
    usage_monthly_usd: 15,
    byok_usage_usd: 0,
    byok_usage_daily_usd: 0,
    byok_usage_weekly_usd: 0,
    byok_usage_monthly_usd: 0,
    is_free_tier: false,
    rate_limit_requests: null,
    rate_limit_interval: null,
    free_model_daily_requests: null,
    fetched_at_ms: 1_765_000_000_000,
    next_allowed_poll_at_ms: 1_765_000_060_000,
    last_error: null,
    ...overrides,
  };
}

function makeState(overrides: Partial<AppState> = {}): AppState {
  return {
    connected: true,
    standalone: false,
    hydratedFromInitialResult: true,
    initialTabApplied: true,
    tabPinnedByUser: false,
    activeTab: "settings",
    snapshot: loadActiveSnapshot(),
    snapshotEpoch: 1,
    loadError: null,
    sidecarStatus: "connected",
    sidecarFailStreak: 0,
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
    openrouterApiKeyDraft: "",
    openrouterKeyEditOpen: false,
    openrouterClearConfirmOpen: false,
    openrouterSaving: false,
    openrouterTesting: false,
    openrouterClearing: false,
    openrouterKeyFeedback: null,
    openrouterModelFeedback: null,
    openrouterKeyStatus: null,
    openrouterKeyStaleError: null,
    openrouterCatalog: SAMPLE_CATALOG,
    openrouterCatalogTotalCount: SAMPLE_CATALOG.length,
    openrouterCatalogCodingReadyCount: SAMPLE_CATALOG.filter((m) => m.coding_ready).length,
    openrouterCatalogLoading: false,
    openrouterCatalogError: null,
    openrouterCatalogNote: null,
    openrouterZdrFetched: true,
    openrouterZdrError: null,
    openrouterZdrSaving: false,
    usageRange: "7d",
    usageUnit: "usd",
    usageGroup: "model",
    usageSummary: null,
    usageLoading: false,
    usageError: null,
    usageEpoch: 0,
    toastMessage: null,
    ...overrides,
  };
}

function configuredOpenRouterSnapshot(
  orOverrides: Partial<SettingsSnapshot["config"]["providers"]["openrouter"]> = {},
  keyStatus: OpenRouterKeyStatusSnapshot | null = null,
): SettingsSnapshot {
  const base = loadActiveSnapshot();
  return {
    ...base,
    config: {
      ...base.config,
      providers: {
        ...base.config.providers,
        openrouter: {
          ...base.config.providers.openrouter,
          api_key_configured: true,
          api_key_hint: "sk-o...abcd",
          enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
          zdr_only: false,
          ...orOverrides,
        },
      },
    },
    openrouter_key_status: keyStatus,
  };
}

let env: FakeDomEnv;

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  destroyQuotaPopover();
  setLiveOpenRouterModelPrices([]);
  env.teardown();
});

describe("OpenRouter pure helpers (slug validation, modifiers, filtering)", () => {
  it("validates OpenRouter <org>/<model> slugs matching backend rules and colon modifiers", () => {
    assert.equal(isValidOpenRouterSlug("deepseek-v4.1-flash"), true);
    assert.equal(isValidOpenRouterSlug("anthropic/claude-opus-5.5"), true);
    assert.equal(isValidOpenRouterSlug("google/gemma-4-31b-it:free"), true);
    assert.equal(isValidOpenRouterSlug("deepseek/deepseek-v4.1-flash-1017:tee"), true);
    assert.equal(isValidOpenRouterSlug("invalid-no-slash"), false);
    assert.equal(isValidOpenRouterSlug("a/b/c"), false);
    assert.equal(isValidOpenRouterSlug("org/model..bad"), false);
    assert.equal(isValidOpenRouterSlug("org/model:"), false);
    assert.equal(isValidOpenRouterSlug("org/model::free"), false);
    assert.equal(isValidOpenRouterSlug("~anthropic/claude-latest"), false);

    assert.equal(toOpenRouterConfigModelId("deepseek/deepseek-v4.1-flash"), "deepseek-v4.1-flash");
    assert.equal(toOpenRouterConfigModelId("deepseek/deepseek-v4.1-flash-1017"), "deepseek-v4.1-flash");
    assert.equal(toOpenRouterConfigModelId("deepseek/deepseek-v4.1-flash-1214"), "deepseek-v4.1-flash");
    assert.equal(toOpenRouterConfigModelId("deepseek/deepseek-v4.1-flash-1017:tee"), "deepseek/deepseek-v4.1-flash-1017:tee");
    assert.equal(toOpenRouterCatalogUpstreamId("deepseek-v4.1-flash"), "deepseek/deepseek-v4.1-flash-1214");
    assert.equal(findCatalogModel(SAMPLE_CATALOG, "deepseek-v4.1-flash")?.id, "deepseek/deepseek-v4.1-flash-1214");

    assert.equal(hasColonModifier("google/gemma-4-31b-it:free", "free"), true);
    assert.equal(hasColonModifier("org/model:BATCH:FREE", "batch"), true);
    assert.equal(hasColonModifier("org/model:tee", "free"), false);

    assert.equal(formatOpenRouterCodingReason("no_tools"), "No tools");
    assert.equal(formatOpenRouterCodingReason("web_search_surcharge"), "Web search $");
  });

  it("filters catalog across coding/all scope, Vision, ZDR, :free, and cold-start zdrFetched=false", () => {
    const codingAll = filterOpenRouterCatalog(SAMPLE_CATALOG, "", "coding", {
      vision: false,
      zdr: false,
      free: false,
      zdrFetched: true,
    });
    assert.equal(codingAll.visible.length, 7);
    assert.equal(codingAll.hiddenCount, 1);

    // Vision filter hides text-only glm-5.3
    const visionOnly = filterOpenRouterCatalog(SAMPLE_CATALOG, "", "coding", {
      vision: true,
      zdr: false,
      free: false,
      zdrFetched: true,
    });
    assert.equal(visionOnly.visible.some((m) => m.id === "z-ai/glm-5.3"), false);

    // ZDR filter with zdrFetched=true excludes qwen4-max and :free
    const zdrFiltered = filterOpenRouterCatalog(SAMPLE_CATALOG, "", "coding", {
      vision: false,
      zdr: true,
      free: false,
      zdrFetched: true,
    });
    assert.equal(zdrFiltered.visible.some((m) => m.id === "qwen/qwen4-max"), false);
    assert.equal(zdrFiltered.visible.some((m) => m.id === "google/gemma-4-31b-it:free"), false);
    assert.equal(zdrFiltered.visible.some((m) => m.id === "google/gemini-4-neon"), true);

    // Cold-start zdrFetched=false MUST NEVER filter catalog to 0 rows even if zdr=true
    const coldOutage = filterOpenRouterCatalog(SAMPLE_CATALOG, "", "coding", {
      vision: false,
      zdr: true,
      free: false,
      zdrFetched: false,
    });
    assert.equal(coldOutage.visible.length, 7);
  });
});

describe("createOpenRouterLimitsView 6-state responsive spend strip", () => {
  it("handles unconfigured, limited, zero-limit guard, null-remaining fallback, unlimited, BYOK, and stale error", () => {
    const view = createOpenRouterLimitsView();
    const root = view.root as unknown as FakeElement;
    env.document.body.append(root);

    // 1. Unconfigured -> hidden with zero tiles
    view.update(false, makeKeyStatus());
    assert.equal(root.hidden, true);
    assert.equal(root.querySelectorAll(".codex-limit").length, 0);

    // 2. Limited key with BYOK spend
    view.update(
      true,
      makeKeyStatus({
        limit_usd: 50,
        limit_remaining_usd: 35,
        limit_reset: "monthly",
        usage_daily_usd: 1.25,
        usage_monthly_usd: 15,
        byok_usage_daily_usd: 0.4,
        byok_usage_monthly_usd: 3.1,
        include_byok_in_limit: true,
      }),
    );
    assert.equal(root.hidden, false);
    assert.ok(root.textContent.includes("Monthly reset"));
    assert.ok(root.querySelector(".quota-grid.cols-3"));
    const tiles = root.querySelectorAll(".codex-limit");
    assert.equal(tiles.length, 3);
    assert.ok(tiles[0].textContent.includes("$1.25"));
    assert.ok(tiles[0].textContent.includes("+$0.40 BYOK"));
    assert.ok(tiles[1].textContent.includes("$15.00"));
    assert.ok(tiles[1].textContent.includes("+$3.10 BYOK"));
    assert.ok(tiles[2].textContent.includes("$35.00"));
    assert.ok(tiles[2].textContent.includes("left of $50"));
    assert.ok(tiles[2].textContent.includes("70% left"));
    assert.equal(tiles[2].getAttribute("role"), "progressbar");
    assert.equal(tiles[2].getAttribute("aria-valuenow"), "70");
    assert.equal(tiles[2].classList.contains("is-warn"), false);
    assert.equal(tiles[2].classList.contains("is-danger"), false);

    // Hover popover on Key Limit explains reset cadence & include_byok_in_limit
    tiles[2].dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover");
    assert.ok(pop && pop.classList.contains("visible"));
    assert.ok(pop.textContent.includes("include_byok_in_limit = true"));
    assert.ok(pop.textContent.includes("monthly reset"));
    tiles[2].dispatchEvent(new FakeEvent("mouseleave"));

    // 3. Zero-limit guard (limit_usd <= 0 -> 0%, .is-danger, never NaN)
    view.update(
      true,
      makeKeyStatus({
        limit_usd: 0,
        limit_remaining_usd: 0,
        usage_usd: 0,
      }),
    );
    const zeroLimitTile = root.querySelectorAll(".codex-limit")[2];
    assert.equal(zeroLimitTile.classList.contains("is-danger"), true);
    assert.equal(zeroLimitTile.getAttribute("aria-valuenow"), "0");
    assert.equal(zeroLimitTile.textContent.includes("NaN"), false);
    assert.ok(zeroLimitTile.textContent.includes("0% left"));

    // 4. Null-remaining fallback (limit_remaining_usd: null -> limit_usd - usage_usd, <= 20% -> .is-warn)
    view.update(
      true,
      makeKeyStatus({
        limit_usd: 100,
        limit_remaining_usd: null,
        usage_usd: 85,
      }),
    );
    const fallbackTile = root.querySelectorAll(".codex-limit")[2];
    assert.equal(fallbackTile.classList.contains("is-warn"), true);
    assert.equal(fallbackTile.getAttribute("aria-valuenow"), "15");
    assert.ok(fallbackTile.textContent.includes("$15.00"));
    assert.equal(fallbackTile.textContent.includes("NaN"), false);

    // 5. Unlimited key (limit_usd: null -> Today / 7 Days / 30 Days, ZERO fill bar)
    view.update(
      true,
      makeKeyStatus({
        limit_usd: null,
        limit_remaining_usd: null,
        limit_reset: null,
        usage_daily_usd: 0.75,
        usage_weekly_usd: 4.5,
        usage_monthly_usd: 18.2,
      }),
    );
    assert.ok(root.textContent.includes("No key cap"));
    const unlimTiles = root.querySelectorAll(".codex-limit");
    assert.equal(unlimTiles.length, 3);
    assert.ok(unlimTiles[0].textContent.includes("Today"));
    assert.ok(unlimTiles[1].textContent.includes("7 Days"));
    assert.ok(unlimTiles[2].textContent.includes("30 Days"));
    assert.equal(root.querySelector(".quota-fill"), null);
    assert.equal(root.querySelector('[role="progressbar"]'), null);

    // 6. Stale error with cached snapshot -> preserves tiles in .is-disabled + note
    const nowMs = 1_765_000_000_000 + 18 * 60_000;
    view.update(
      true,
      makeKeyStatus({ limit_usd: 50, limit_remaining_usd: 40 }),
      "OpenRouter rate limited (HTTP 429)",
      nowMs,
    );
    const staleTiles = root.querySelectorAll(".codex-limit");
    assert.equal(staleTiles.length, 3);
    for (const t of staleTiles) {
      assert.equal(t.classList.contains("is-disabled"), true);
    }
    const note = root.querySelector(".codex-limit-note");
    assert.ok(note && note.textContent.includes("HTTP 429"));
    assert.ok(note.textContent.includes("Cached 18m ago"));

    // 7. Error with null snapshot -> note only, no empty tiles
    view.update(true, null, "Network timeout");
    assert.equal(root.hidden, false);
    assert.equal(root.querySelectorAll(".codex-limit").length, 0);
    assert.equal(root.querySelector(".codex-limit-note")?.textContent, "Network timeout");
  });

  it("preserves #quota-popover and focused tile across identical polls and defers changed updates until hide/blur", () => {
    const view = createOpenRouterLimitsView();
    const root = view.root as unknown as FakeElement;
    env.document.body.append(root);

    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 75 }));
    const limitTile1 = root.querySelectorAll(".codex-limit")[2]!;
    assert.equal(limitTile1.getAttribute("aria-valuenow"), "75");

    limitTile1.dispatchEvent(new FakeEvent("mouseenter"));
    limitTile1.focus();
    const pop = env.document.getElementById("quota-popover")!;
    assert.equal(pop.classList.contains("visible"), true);
    assert.equal(env.document.activeElement, limitTile1);

    // 1) Identical poll preserves DOM node, popover, and focus
    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 75 }));
    assert.equal(root.querySelectorAll(".codex-limit")[2], limitTile1);
    assert.equal(pop.classList.contains("visible"), true);
    assert.equal(env.document.activeElement, limitTile1);

    // 2) Blur and re-open hover-only popover, then changed poll defers until mouseleave
    limitTile1.blur();
    limitTile1.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(pop.classList.contains("visible"), true);
    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 40 }));
    assert.equal(root.querySelectorAll(".codex-limit")[2], limitTile1);
    assert.equal(limitTile1.getAttribute("aria-valuenow"), "75");

    limitTile1.dispatchEvent(new FakeEvent("mouseleave"));
    const limitTile2 = root.querySelectorAll(".codex-limit")[2]!;
    assert.equal(limitTile2.getAttribute("aria-valuenow"), "40");

    // 3) Focus limitTile2 (which also opens #quota-popover), move focus to sibling tile inside body, then blur out of body
    limitTile2.focus();
    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 15 }));
    assert.equal(root.querySelectorAll(".codex-limit")[2], limitTile2);
    assert.equal(limitTile2.getAttribute("aria-valuenow"), "40");
    assert.equal(env.document.activeElement, limitTile2);

    const todayTile = root.querySelectorAll(".codex-limit")[0]!;
    limitTile2.blur(todayTile);
    todayTile.focus();
    assert.equal(root.querySelectorAll(".codex-limit")[2], limitTile2);
    assert.equal(root.querySelectorAll(".codex-limit")[0], todayTile);
    assert.equal(limitTile2.getAttribute("aria-valuenow"), "40");
    assert.equal(env.document.activeElement, todayTile);

    todayTile.blur(null);
    const limitTile3 = root.querySelectorAll(".codex-limit")[2]!;
    assert.equal(limitTile3.getAttribute("aria-valuenow"), "15");

    // 4) destroy() detaches focusout / popover listeners and prevents post-destroy DOM mutations
    limitTile3.dispatchEvent(new FakeEvent("mouseenter"));
    limitTile3.focus();
    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 5 }));
    assert.equal(limitTile3.getAttribute("aria-valuenow"), "15");
    view.destroy();
    limitTile3.blur(null);
    limitTile3.dispatchEvent(new FakeEvent("mouseleave"));
    view.update(true, makeKeyStatus({ limit_usd: 100, limit_remaining_usd: 1 }));
    assert.equal(root.querySelectorAll(".codex-limit")[2], limitTile3);
    assert.equal(limitTile3.getAttribute("aria-valuenow"), "15");
  });
});

describe("createOpenRouterSettingsCard ZDR switch, non-destructive warnings & Option A+ tray", () => {
  const makeCardHarness = () => {
    const calls: string[] = [];
    const actions: OpenRouterSettingsActions = {
      onOpenExternalUrl: (url) => calls.push(`open:${url}`),
      onDraftChange: (d) => calls.push(`draft:${d}`),
      onOpenKeyEdit: () => calls.push("openEdit"),
      onCancelKeyEdit: () => calls.push("cancelEdit"),
      onSaveKey: () => calls.push("saveKey"),
      onTestConnection: () => calls.push("test"),
      onToggleClearConfirm: () => calls.push("toggleClear"),
      onCancelClear: () => calls.push("cancelClear"),
      onClearKey: () => calls.push("clearKey"),
      onToggleZdr: (en) => calls.push(`zdr:${en}`),
      onToggleModel: (id) => calls.push(`toggleModel:${id}`),
      onRestoreDefaultModels: () => calls.push("restoreDefaults"),
      onRefreshCatalog: () => calls.push("refreshCatalog"),
    };
    const scroll = env.document.createElement("main");
    scroll.className = "pane-scroll";
    scroll.rect = { left: 0, top: 44, right: 460, bottom: 600, width: 460, height: 556 };
    const tooltip = createTooltipController(env.document.body as unknown as HTMLElement);
    const cardCtrl = createOpenRouterSettingsCard(actions, tooltip);
    scroll.append(cardCtrl.root as unknown as FakeElement);
    env.document.body.append(scroll);
    return {
      ctrl: cardCtrl,
      root: cardCtrl.root as unknown as FakeElement,
      scroll,
      calls,
      tooltip,
    };
  };

  it("enforces exact Tier 3 ZDR copy, (i) popover details, free-tier badge, and cold-start outage invariants", () => {
    const { ctrl, root, calls } = makeCardHarness();

    // Unconfigured card hides ZDR/models and displays helper note
    ctrl.update(makeState(), false);
    assert.ok(root.textContent.includes("Not set"));
    assert.equal((root.querySelector("#or-zdr-switch")?.closest("section") as FakeElement).hidden, true);

    // Configured with free tier badge & ZDR OFF
    const freeKeyStatus = makeKeyStatus({
      is_free_tier: true,
      free_model_daily_requests: 50,
    });
    const snapOff = configuredOpenRouterSnapshot(
      {
        zdr_only: false,
        enabled_models: [
          ...DEFAULT_ENABLED_OPENROUTER_MODELS,
          "qwen/qwen4-max",
          "custom-org/custom-coder",
        ],
      },
      freeKeyStatus,
    );
    ctrl.update(makeState({ snapshot: snapOff, openrouterKeyStatus: freeKeyStatus }), false);

    assert.ok(root.textContent.includes("sk-o...abcd"));
    assert.ok(root.textContent.includes("Free tier \u00b7 50/day"));
    const zdrSub = root.querySelector(".or-zdr-sub")!;
    assert.equal(zdrSub.textContent, ZDR_SUBTITLE_OFF);
    assert.equal(zdrSub.textContent, "Standard & ZDR endpoints");
    assert.equal(zdrSub.classList.contains("is-active"), false);

    const zdrSwitch = root.querySelector("#or-zdr-switch")!;
    assert.equal(zdrSwitch.getAttribute("aria-checked"), "false");
    zdrSwitch.click();
    assert.equal(calls.at(-1), "zdr:true");

    // Hover (i) button shows concise policy popover
    const infoBtn = root.querySelector(".or-info-btn")!;
    infoBtn.dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    assert.equal(pop.classList.contains("visible"), true);
    assert.ok(pop.textContent.includes("zero-retention endpoints"));
    assert.ok(pop.textContent.includes("ZDR*"));
    assert.ok(pop.textContent.includes("BYOK"));

    // Configured with ZDR ON -> exact user-refined copy + non-destructive chip warnings
    const snapOn = configuredOpenRouterSnapshot({
      zdr_only: true,
      enabled_models: [
        "anthropic/claude-opus-5.5",
        "google/gemini-4-neon",
        "qwen/qwen4-max",
        "custom-org/custom-coder",
      ],
    });
    ctrl.update(makeState({ snapshot: snapOn }), false);
    assert.equal(zdrSub.textContent, ZDR_SUBTITLE_ON);
    assert.equal(zdrSub.textContent, "Enforces ZDR on requests \u00b7 blocks non-ZDR models");
    assert.equal(zdrSub.classList.contains("is-active"), true);
    assert.equal(zdrSwitch.getAttribute("aria-checked"), "true");

    const qwenChip = root.querySelector('.m-chip[data-model-id="qwen/qwen4-max"]')!;
    assert.equal(qwenChip.classList.contains("is-zdr-warn"), true);
    assert.ok(qwenChip.textContent.includes("\u26a0 No ZDR"));

    const customChip = root.querySelector('.m-chip[data-model-id="custom-org/custom-coder"]')!;
    assert.equal(customChip.classList.contains("is-custom"), true);
    assert.equal(customChip.classList.contains("is-zdr-warn"), true);
    assert.ok(customChip.textContent.includes("\u26a0 ZDR unverified"));

    const geminiChip = root.querySelector('.m-chip[data-model-id="google/gemini-4-neon"]')!;
    assert.ok(geminiChip.textContent.includes("ZDR*"));

    // Cold-start /endpoints/zdr outage (openrouterZdrFetched = false)
    // MUST show outage banner + Retry and MUST NOT show false "No ZDR" chip warnings!
    ctrl.update(
      makeState({
        snapshot: snapOn,
        openrouterZdrFetched: false,
        openrouterZdrError: "HTTP 503",
      }),
      false,
    );
    const banner = root.querySelector(".or-zdr-banner")!;
    assert.equal(banner.hidden, false);
    assert.ok(banner.textContent.includes("ZDR endpoint list unavailable"));
    banner.querySelector("button")!.click();
    assert.equal(calls.at(-1), "refreshCatalog");

    const qwenOutageChip = root.querySelector('.m-chip[data-model-id="qwen/qwen4-max"]')!;
    assert.equal(qwenOutageChip.textContent.includes("No ZDR"), false);
    const customOutageChip = root.querySelector('.m-chip[data-model-id="custom-org/custom-coder"]')!;
    assert.equal(customOutageChip.textContent.includes("ZDR unverified"), false);

    ctrl.destroy();
  });

  it("drives Option A+ tray filters, prevents :free deadlock, auto-flips above, supports custom slug & keyboard nav", () => {
    const { ctrl, root, calls } = makeCardHarness();
    const snapOff = configuredOpenRouterSnapshot({ zdr_only: false });
    ctrl.update(makeState({ snapshot: snapOff }), false);

    const searchBox = root.querySelector(".or-search-box")!;
    const searchInp = root.querySelector("#or-inline-search")!;
    const tray = root.querySelector(".or-tray")!;

    // Position searchBox near bottom of .pane-scroll (bottom=600) so spaceBelow < 240 && spaceAbove > spaceBelow -> .is-above
    searchBox.rect = { left: 16, top: 520, right: 440, bottom: 548, width: 424, height: 28 };
    assert.equal(tray.hidden, true);
    searchInp.focus();
    assert.equal(tray.hidden, false);
    assert.equal(tray.classList.contains("is-above"), true);
    assert.equal(tray.classList.contains("is-below"), false);

    // Click [:free] pill ON -> shows only :free coding model
    const freePill = tray.querySelector('[data-pill="free"]')!;
    freePill.click();
    assert.equal(tray.querySelectorAll(".or-row").length, 1);
    assert.equal(tray.querySelector(".or-row")?.dataset.modelId, "google/gemma-4-31b-it:free");

    // Click [ZDR] pill ON -> clears freeOnly=false so turning [ZDR] back OFF shows all coding models (no deadlock!)
    const zdrPill = tray.querySelector('[data-pill="zdr"]')!;
    zdrPill.click();
    assert.ok(tray.querySelector(".or-zdr-tip")?.textContent.includes("Filter only"));
    assert.equal(tray.querySelector('[data-pill="free"]')?.disabled, true);
    assert.equal(tray.querySelectorAll(".or-row").length, 5); // 5 ZDR coding models in sample

    // Turn [ZDR] pill OFF -> freeOnly was cleared, so all 7 coding models return (not stuck on :free!)
    tray.querySelector('[data-pill="zdr"]')!.click();
    assert.equal(tray.querySelector('[data-pill="free"]')?.getAttribute("aria-pressed"), "false");
    assert.equal(tray.querySelectorAll(".or-row").length, 7);

    // Activate [:free] again, then toggle Tier 3 zdr_only ON via state update -> clears freeOnly & locks [🔒 ZDR]
    tray.querySelector('[data-pill="free"]')!.click();
    assert.equal(tray.querySelectorAll(".or-row").length, 1);
    ctrl.update(makeState({ snapshot: configuredOpenRouterSnapshot({ zdr_only: true }) }), false);
    const lockedZdr = tray.querySelector('[data-pill="zdr"]')!;
    assert.equal(lockedZdr.classList.contains("is-zdr-locked"), true);
    assert.ok(lockedZdr.textContent.includes("\ud83d\udd12 ZDR"));
    assert.equal(tray.querySelector('[data-pill="free"]')?.disabled, true);
    // Turning Tier 3 zdr_only back OFF confirms freeOnly stayed cleared
    ctrl.update(makeState({ snapshot: configuredOpenRouterSnapshot({ zdr_only: false }) }), false);
    assert.equal(tray.querySelector('[data-pill="free"]')?.getAttribute("aria-pressed"), "false");
    assert.equal(tray.querySelectorAll(".or-row").length, 7);

    // Search for filtered non-coding model ("sonar") -> hidden-match banner + [Show all]
    searchInp.value = "sonar";
    searchInp.dispatchEvent(new FakeEvent("input"));
    const hint = tray.querySelector(".or-hint-banner")!;
    assert.ok(hint && hint.textContent.includes("1 match hidden by Coding-ready filter"));
    hint.querySelector("button")!.click();
    assert.equal(tray.querySelectorAll(".or-row").length, 1);
    assert.ok(tray.textContent.includes("\u26a0 No tools"));
    assert.ok(tray.textContent.includes("\u26a0 Utility"));

    // Exact uncached custom slug escape hatch
    searchInp.value = "acme/custom-coder-v1";
    searchInp.dispatchEvent(new FakeEvent("input"));
    const customRow = tray.querySelector(".or-row")!;
    assert.ok(customRow.textContent.includes("acme/custom-coder-v1"));
    assert.ok(customRow.textContent.includes("+ Add custom"));
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(calls.at(-1), "toggleModel:acme/custom-coder-v1");

    // Keyboard navigation: ArrowDown wraps & Enter toggles active row; Escape closes tray
    searchInp.value = "";
    searchInp.dispatchEvent(new FakeEvent("input"));
    tray.querySelector('[data-scope="coding"]')!.click();
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "ArrowDown" }));
    const rows = tray.querySelectorAll(".or-row");
    assert.equal(rows[1].classList.contains("is-active"), true);
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(calls.at(-1), `toggleModel:${rows[1].dataset.modelId}`);

    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
    assert.equal(tray.hidden, true);
    assert.equal(searchInp.getAttribute("aria-expanded"), "false");

    // 0-models pause notice + Restore defaults
    ctrl.update(
      makeState({ snapshot: configuredOpenRouterSnapshot({ enabled_models: [] }) }),
      false,
    );
    const zeroBox = root.querySelector(".zero-models-note")!;
    assert.equal(zeroBox.hidden, false);
    zeroBox.querySelector("button")!.click();
    assert.equal(calls.at(-1), "restoreDefaults");

    ctrl.destroy();
  });

  it("handles write-only key lifecycle (Save/Replace/Escape/2-click Clear), writeBusy lockout, and [+ Add anyway] for filtered cached models", () => {
    const { ctrl, root, calls } = makeCardHarness();

    // Unconfigured: Get API key, draft input, Enter to save
    ctrl.update(makeState({ openrouterApiKeyDraft: "" }), false);
    const getBtn = root.querySelector(".prov-actions .lnk")!;
    getBtn.click();
    assert.equal(calls.at(-1), "open:https://openrouter.ai/keys");

    const keyInp = root.querySelector("#openrouter-api-key")!;
    keyInp.value = "sk-or-v1-test-key-1234";
    keyInp.dispatchEvent(new FakeEvent("input"));
    assert.equal(calls.at(-1), "draft:sk-or-v1-test-key-1234");

    ctrl.update(makeState({ openrouterApiKeyDraft: "sk-or-v1-test-key-1234" }), false);
    keyInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(calls.at(-1), "saveKey");

    // Configured + Replace open: Escape cancels edit
    const snap = configuredOpenRouterSnapshot();
    ctrl.update(makeState({ snapshot: snap, openrouterKeyEditOpen: true }), false);
    keyInp.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
    assert.equal(calls.at(-1), "cancelEdit");

    // Configured + 2-click Clear confirm
    ctrl.update(makeState({ snapshot: snap, openrouterClearConfirmOpen: true }), false);
    const confirmRow = root.querySelector(".confirm-row")!;
    assert.equal(confirmRow.hidden, false);
    confirmRow.querySelector(".btn-danger-solid")!.click();
    assert.equal(calls.at(-1), "clearKey");

    // writeBusy disables ZDR switch & chips
    ctrl.update(makeState({ snapshot: snap, openrouterZdrSaving: true }), true);
    assert.equal(root.querySelector("#or-zdr-switch")!.disabled, true);
    assert.equal(root.querySelector(".m-chip")!.disabled, true);

    // Filtered cached model exact slug -> [+ Add anyway]
    ctrl.update(makeState({ snapshot: configuredOpenRouterSnapshot({ zdr_only: true }) }), false);
    const searchInp = root.querySelector("#or-inline-search")!;
    searchInp.focus();
    searchInp.value = "qwen/qwen4-max";
    searchInp.dispatchEvent(new FakeEvent("input"));
    const tray = root.querySelector(".or-tray")!;
    assert.ok(tray.textContent.includes("qwen/qwen4-max"));
    assert.ok(tray.textContent.includes("+ Add anyway"));
    assert.ok(tray.textContent.includes("\u26a0 No ZDR"));
    tray.querySelector(".or-row button")!.click();
    assert.equal(calls.at(-1), "toggleModel:qwen/qwen4-max");

    ctrl.destroy();
  });

  it("does not toggle models on Enter when tray is closed or card is busy/disconnected", () => {
    const { ctrl, root, calls } = makeCardHarness();
    const snap = configuredOpenRouterSnapshot({ zdr_only: false });
    ctrl.update(makeState({ snapshot: snap }), false);

    const searchInp = root.querySelector("#or-inline-search")!;
    const tray = root.querySelector(".or-tray")!;

    // Focus opens tray, Escape closes tray while keeping focus; Enter re-opens tray WITHOUT toggling a hidden model
    searchInp.focus();
    assert.equal(tray.hidden, false);
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Escape" }));
    assert.equal(tray.hidden, true);
    const countBeforeClosedEnter = calls.length;
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(tray.hidden, false);
    assert.equal(
      calls.slice(countBeforeClosedEnter).filter((c) => c.startsWith("toggleModel:")).length,
      0,
      "Enter while tray is closed must not toggle a hidden model",
    );

    // With tray open and writeBusy === true, Enter must not call onToggleOpenRouterModel
    ctrl.update(makeState({ snapshot: snap, openrouterSaving: true }), true);
    const countBeforeBusyEnter = calls.length;
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(
      calls.slice(countBeforeBusyEnter).filter((c) => c.startsWith("toggleModel:")).length,
      0,
      "Enter while writeBusy is true must not toggle a model",
    );

    // With tray open and canCall === false (disconnected), Enter must not call onToggleOpenRouterModel
    ctrl.update(makeState({ snapshot: snap, connected: false }), false);
    const countBeforeDisconnectedEnter = calls.length;
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(
      calls.slice(countBeforeDisconnectedEnter).filter((c) => c.startsWith("toggleModel:")).length,
      0,
      "Enter while disconnected must not toggle a model",
    );

    // Also guard custom-slug Enter while writeBusy is true
    ctrl.update(makeState({ snapshot: snap, openrouterSaving: true }), true);
    searchInp.value = "acme/custom-busy-model";
    searchInp.dispatchEvent(new FakeEvent("input"));
    const countBeforeCustomBusyEnter = calls.length;
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(
      calls.slice(countBeforeCustomBusyEnter).filter((c) => c.startsWith("toggleModel:")).length,
      0,
      "Enter on custom slug while writeBusy is true must not toggle a model",
    );

    ctrl.destroy();
  });

  it("clears prior key spend tiles when replacing an OpenRouter key and new key status returns null + error", async (t) => {
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const appRoot = env.document.createElement("div");
    appRoot.id = "app";
    env.document.body.append(appRoot);

    const keyAStatus = makeKeyStatus({
      label: "key-a",
      limit_usd: 50,
      limit_remaining_usd: 35,
      usage_daily_usd: 2.5,
      usage_monthly_usd: 15,
    });
    let replaced = false;
    let keyCalls = 0;

    t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body ?? "{}"));
      if (path === "/_api/get_settings") {
        return Response.json(
          configuredOpenRouterSnapshot(
            { api_key_hint: replaced ? "sk-o...keyB" : "sk-o...keyA" },
            replaced ? null : keyAStatus,
          ),
        );
      }
      if (path === "/_api/get_openrouter_models") {
        return Response.json({
          models: SAMPLE_CATALOG,
          total_count: SAMPLE_CATALOG.length,
          coding_ready_count: SAMPLE_CATALOG.filter((m) => m.coding_ready).length,
          zdr_fetched: true,
          zdr_error: null,
          cached: false,
          fetched_at_ms: 1_765_000_000_000,
          curated_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
        });
      }
      if (path === "/_api/get_openrouter_key") {
        keyCalls += 1;
        if (!replaced) {
          return Response.json({
            configured: true,
            key_status: keyAStatus,
            stale: false,
            last_error: null,
          });
        }
        return Response.json({
          configured: true,
          key_status: null,
          stale: false,
          last_error: "OpenRouter rejected key (HTTP 401)",
        });
      }
      if (path === "/_api/save_settings") {
        assert.equal(body.providers?.openrouter?.api_key?.set, "sk-or-v1-replacement-key-b");
        replaced = true;
        return Response.json(
          configuredOpenRouterSnapshot({ api_key_hint: "sk-o...keyB" }, null),
        );
      }
      throw new Error(`unexpected call ${path}`);
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      await setImmediate();
      await setImmediate();

      appRoot.querySelector("#tab-settings")!.click();
      const card = appRoot.querySelector('[data-provider="openrouter"]')!;
      const limits = card.querySelector("section[aria-labelledby=openrouter-limits-title]")!;

      // Key A tiles are visible initially
      assert.equal(limits.hidden, false);
      assert.equal(limits.querySelectorAll(".codex-limit").length, 3);
      assert.ok(limits.textContent.includes("$35.00"));

      // Replace Key A with Key B whose /api/v1/key fails with key_status: null + last_error
      const replaceBtn = card
        .querySelectorAll("button")
        .find((node) => node.textContent === "Replace")!;
      replaceBtn.click();

      const keyInp = card.querySelector("#openrouter-api-key")!;
      keyInp.value = "sk-or-v1-replacement-key-b";
      keyInp.dispatchEvent(new FakeEvent("input", { bubbles: true }));

      const saveBtn = card
        .querySelectorAll("button")
        .find((node) => node.textContent === "Save")!;
      saveBtn.click();
      await setImmediate();
      await setImmediate();

      assert.equal(keyCalls >= 2, true);
      assert.equal(
        limits.querySelectorAll(".codex-limit").length,
        0,
        "Key A spend/limit tiles must be cleared when replacing with Key B",
      );
      assert.equal(limits.textContent.includes("$35.00"), false);
      assert.equal(
        limits.querySelector(".codex-limit-note")?.textContent,
        "OpenRouter rejected key (HTTP 401)",
      );
    } finally {
      mounted.destroy();
    }
  });

  it("invalidates Monitor and Usage signatures when live OpenRouter prices update", () => {
    const state = makeState();
    const monBefore = computeMonitorSignature(state, true);
    const useBefore = computeUsageSignature(state);
    setLiveOpenRouterModelPrices(SAMPLE_CATALOG);
    assert.notEqual(computeMonitorSignature(state, true), monBefore);
    assert.notEqual(computeUsageSignature(state), useBefore);
  });

  it("derives publisher names from OpenRouter <org>/ prefixes with title-case fallback", () => {
    assert.equal(deriveOpenRouterPublisher("anthropic/claude-opus-5.5"), "Anthropic");
    assert.equal(deriveOpenRouterPublisher("openai/gpt-6.2-astra"), "OpenAI");
    assert.equal(deriveOpenRouterPublisher("google/gemini-4-neon"), "Google");
    assert.equal(deriveOpenRouterPublisher("deepseek/deepseek-v4.1-flash"), "DeepSeek");
    assert.equal(deriveOpenRouterPublisher("moonshotai/kimi-k3.1-pro"), "Moonshot AI");
    assert.equal(deriveOpenRouterPublisher("z-ai/glm-5.4"), "Z.ai");
    assert.equal(deriveOpenRouterPublisher("qwen/qwen4-max"), "Qwen");
    assert.equal(deriveOpenRouterPublisher("x-ai/grok-4"), "xAI");
    assert.equal(deriveOpenRouterPublisher("meta-llama/llama-4-maverick"), "Meta");
    assert.equal(deriveOpenRouterPublisher("mistralai/mistral-large-4"), "Mistral");
    assert.equal(deriveOpenRouterPublisher("minimax/minimax-m4"), "MiniMax");
    assert.equal(deriveOpenRouterPublisher("custom-org/custom-coder"), "Custom Org");
    assert.equal(deriveOpenRouterPublisher("no-slash"), null);
  });

  it("renders unified model-chip tooltips on hover/focus and cleans up via hideIfInside on re-render/destroy", () => {
    const { ctrl, root, tooltip } = makeCardHarness();
    const snap = configuredOpenRouterSnapshot({
      enabled_models: [
        ...DEFAULT_ENABLED_OPENROUTER_MODELS,
        "google/gemma-4-31b-it:free",
        "custom-org/custom-coder",
      ],
    });
    ctrl.update(makeState({ snapshot: snap }), false);

    const tipEl = env.document.getElementById("model-tooltip")!;

    // 1. Curated model chip with live catalog metadata (ZDR + Vision + Thinking + list price)
    const opusChip = root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]')!;
    opusChip.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(opusChip.getAttribute("aria-describedby"), "model-tooltip");
    assert.deepEqual(
      tipEl.children.map((c) => c.className),
      ["tip-title", "tip-sub", "tip-desc", "tip-meta num", "tip-price"],
    );
    assert.equal(tipEl.querySelector(".tip-title span")?.textContent, "Claude Opus 5.5");
    assert.equal(tipEl.querySelector(".tip-id")?.textContent, "anthropic/claude-opus-5.5");
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Anthropic");
    assert.ok(tipEl.querySelector(".tip-desc")?.textContent.includes("Flagship Anthropic"));
    assert.equal(
      tipEl.querySelector(".tip-meta")?.textContent,
      "1M context \u00b7 Vision \u00b7 Thinking \u00b7 ZDR \u00b7 OpenRouter",
    );
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$4.00"));
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$20.00"));

    opusChip.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();
    assert.equal(tipEl.classList.contains("visible"), false);

    // 2. Pinned :free catalog chip on keyboard focus
    const freeChip = root.querySelector('.m-chip[data-model-id="google/gemma-4-31b-it:free"]')!;
    freeChip.dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Google");
    assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Served via OpenRouter.");
    assert.equal(
      tipEl.querySelector(".tip-meta")?.textContent,
      "262K context \u00b7 Vision \u00b7 Thinking \u00b7 Free \u00b7 OpenRouter",
    );
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$0.00"));

    freeChip.dispatchEvent(new FakeEvent("blur"));
    assert.equal(tipEl.classList.contains("visible"), false);

    // 3. Uncached custom slug chip falls back cleanly and cleans up on re-render via hideIfInside
    const customChip = root.querySelector('.m-chip[data-model-id="custom-org/custom-coder"]')!;
    customChip.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(tipEl.classList.contains("visible"), true);
    assert.equal(tipEl.querySelector(".tip-sub")?.textContent, "by Custom Org");
    assert.equal(tipEl.querySelector(".tip-desc")?.textContent, "Served via OpenRouter.");
    assert.equal(tipEl.querySelector(".tip-meta")?.textContent, "OpenRouter");
    assert.equal(tipEl.querySelector(".tip-price"), null);

    // Re-rendering chips hides open tooltip via hideIfInside(chipStrip)
    ctrl.update(
      makeState({
        snapshot: configuredOpenRouterSnapshot({
          enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
        }),
      }),
      false,
    );
    assert.equal(tipEl.classList.contains("visible"), false);

    // Destroying the card hides open tooltip via hideIfInside(card)
    const opusChipAfter = root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]')!;
    opusChipAfter.dispatchEvent(new FakeEvent("focus"));
    assert.equal(tipEl.classList.contains("visible"), true);
    ctrl.destroy();
    assert.equal(tipEl.classList.contains("visible"), false);
    tooltip.destroy();
  });

  it("ignores stale test_connection follow-up fetches and feedback when OpenRouter key is cleared mid-flight", async (t) => {
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const appRoot = env.document.createElement("div");
    appRoot.id = "app";
    env.document.body.append(appRoot);

    const testCall = Promise.withResolvers<Response>();
    let cleared = false;
    let keyCalls = 0;
    let modelCalls = 0;

    t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body ?? "{}"));
      if (path === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      if (path === "/_api/get_settings") {
        return Response.json(
          cleared ? loadActiveSnapshot() : configuredOpenRouterSnapshot(),
        );
      }
      if (path === "/_api/get_openrouter_models") {
        modelCalls += 1;
        return Response.json({
          models: SAMPLE_CATALOG,
          total_count: SAMPLE_CATALOG.length,
          coding_ready_count: SAMPLE_CATALOG.filter((m) => m.coding_ready).length,
          zdr_fetched: true,
          zdr_error: null,
          cached: false,
          fetched_at_ms: 1_765_000_000_000,
          curated_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
        });
      }
      if (path === "/_api/get_openrouter_key") {
        keyCalls += 1;
        return Response.json({
          configured: !cleared,
          key_status: null,
          stale: false,
          last_error: null,
        });
      }
      if (path === "/_api/test_connection") {
        assert.equal(body.provider, "openrouter");
        return testCall.promise;
      }
      if (path === "/_api/save_settings") {
        assert.equal(body.providers?.openrouter?.api_key, "clear");
        cleared = true;
        return Response.json(loadActiveSnapshot());
      }
      throw new Error(`unexpected call ${path}`);
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      await setImmediate();
      await setImmediate();

      appRoot.querySelector("#tab-settings")!.click();
      const card = appRoot.querySelector('[data-provider="openrouter"]')!;
      const button = (label: string) =>
        card.querySelectorAll("button").find((node) => node.textContent === label)!;

      const keyCallsBeforeTest = keyCalls;
      const modelCallsBeforeTest = modelCalls;

      // Start OpenRouter Test and leave it pending
      button("Test").click();
      assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Testing connection\u2026");

      // Clear OpenRouter key while test_connection is still in flight
      button("Clear").click();
      button("Confirm clear").click();
      await setImmediate();
      await setImmediate();
      assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Key cleared");

      // Stale test_connection resolves with ok:true afterwards -> must NOT overwrite feedback or call get_openrouter_key/get_openrouter_models
      testCall.resolve(Response.json({ ok: true, message: "Connected to OpenRouter" }));
      await setImmediate();
      await setImmediate();

      assert.equal(card.querySelector(".prov-inline-status")?.textContent, "Key cleared");
      assert.equal(keyCalls, keyCallsBeforeTest);
      assert.equal(modelCalls, modelCallsBeforeTest);
    } finally {
      mounted.destroy();
    }
  });

  it("C3: clears unsubmitted OpenRouter draft on Clear after Replace, while preserving Day-0 unconfigured draft across 10s polls", async (t) => {
    const hostEvents = env.document.createElement("div");
    Object.assign(env.window, {
      location: new URL("https://example.test/?token=fake-sidecar-token"),
      addEventListener: hostEvents.addEventListener.bind(hostEvents),
    });
    const appRoot = env.document.createElement("div");
    appRoot.id = "app";
    env.document.body.append(appRoot);

    let configured = true;
    let saveCalls = 0;

    t.mock.method(globalThis, "fetch", async (path: string, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body ?? "{}"));
      if (path === "/_api/get_opencode_go") {
        return Response.json({
          api_key_configured: false,
          api_key_hint: null,
          enabled_models: [],
          supported_models: [],
        });
      }
      if (path === "/_api/get_settings") {
        return Response.json(
          configured ? configuredOpenRouterSnapshot() : loadActiveSnapshot(),
        );
      }
      if (path === "/_api/get_openrouter_models") {
        return Response.json({
          models: SAMPLE_CATALOG,
          total_count: SAMPLE_CATALOG.length,
          coding_ready_count: SAMPLE_CATALOG.filter((m) => m.coding_ready).length,
          zdr_fetched: true,
          zdr_error: null,
          cached: false,
          fetched_at_ms: 1_765_000_000_000,
          curated_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
        });
      }
      if (path === "/_api/get_openrouter_key") {
        return Response.json({
          configured,
          key_status: null,
          stale: false,
          last_error: null,
        });
      }
      if (path === "/_api/save_settings") {
        saveCalls += 1;
        assert.equal(body.providers?.openrouter?.api_key, "clear");
        configured = false;
        return Response.json(loadActiveSnapshot());
      }
      throw new Error(`unexpected call ${path}`);
    });

    const mounted = mountApp();
    assert.ok(mounted);
    try {
      await setImmediate();
      await setImmediate();

      appRoot.querySelector("#tab-settings")!.click();
      const card = appRoot.querySelector('[data-provider="openrouter"]')!;
      const button = (label: string) =>
        card.querySelectorAll("button").find((node) => node.textContent === label)!;
      const keyInp = () => card.querySelector("#openrouter-api-key")!;

      // 1. Open Replace and type an unsubmitted draft, then click Clear -> Confirm clear
      button("Replace").click();
      keyInp().value = "sk-or-v1-unsubmitted-draft";
      keyInp().dispatchEvent(new FakeEvent("input", { bubbles: true }));

      button("Clear").click();
      assert.equal(keyInp().value, "", "opening Clear confirmation must clear #openrouter-api-key DOM value");

      button("Confirm clear").click();
      await setImmediate();
      await setImmediate();

      assert.equal(saveCalls, 1);
      assert.equal(keyInp().value, "", "C3: unsubmitted draft must not reappear when unconfigured");
      button("Save").click();
      await setImmediate();
      assert.equal(saveCalls, 1, "C3: openrouterApiKeyDraft must also be empty so Save cannot submit stale draft");

      // 2. Day-0 unconfigured user typing into #openrouter-api-key preserves draft across 10s polls
      keyInp().value = "sk-or-v1-day0-typing";
      keyInp().dispatchEvent(new FakeEvent("input", { bubbles: true }));
      env.flushTimers();
      await setImmediate();
      await setImmediate();
      assert.equal(
        keyInp().value,
        "sk-or-v1-day0-typing",
        "Day-0 unconfigured draft must survive 10s get_settings polls",
      );
    } finally {
      mounted.destroy();
    }
  });

  it("updates chipStrip in-place without dropping focus on writeBusy/enabled flips and keeps openTray() stable across unchanged polls", () => {
    const { ctrl, root } = makeCardHarness();
    const snap = configuredOpenRouterSnapshot();
    ctrl.update(makeState({ snapshot: snap }), false);

    // 1) chipStrip: writeBusy flip & enabled_models toggle update existing <button> nodes in-place without dropping focus
    const opusChip = root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]')!;
    const geminiChip = root.querySelector('.m-chip[data-model-id="google/gemini-4-neon"]')!;
    opusChip.focus();
    assert.equal(env.document.activeElement, opusChip);
    assert.equal(opusChip.disabled, false);

    ctrl.update(makeState({ snapshot: snap }), true);
    assert.equal(
      root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]'),
      opusChip,
      "writeBusy=true must update chip disabled state in-place without rebuilding DOM",
    );
    assert.equal(opusChip.disabled, true);
    assert.equal(env.document.activeElement, opusChip);

    const toggledSnap = configuredOpenRouterSnapshot({
      enabled_models: DEFAULT_ENABLED_OPENROUTER_MODELS.filter((id) => id !== "google/gemini-4-neon"),
    });
    ctrl.update(makeState({ snapshot: toggledSnap }), false);
    assert.equal(root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]'), opusChip);
    assert.equal(root.querySelector('.m-chip[data-model-id="google/gemini-4-neon"]'), geminiChip);
    assert.equal(opusChip.disabled, false);
    assert.equal(geminiChip.getAttribute("aria-checked"), "false");
    assert.equal(env.document.activeElement, opusChip);

    // 1b) Structural renderChipStrip() rebuild (adding a custom slug) restores focus by modelId
    const customChipSnap = configuredOpenRouterSnapshot({
      enabled_models: [...toggledSnap.config.providers.openrouter.enabled_models, "custom-org/custom-model"],
    });
    ctrl.update(makeState({ snapshot: customChipSnap }), false);
    const rebuiltOpusChip = root.querySelector('.m-chip[data-model-id="anthropic/claude-opus-5.5"]')!;
    assert.notEqual(rebuiltOpusChip, opusChip, "structural chipStrip rebuild must create a new <button>");
    assert.equal(
      env.document.activeElement,
      rebuiltOpusChip,
      "structural renderChipStrip() must restore focus onto the rebuilt chip for the same modelId",
    );

    // 2) openTray(): sets lastTraySig so immediate unchanged update() does not rebuild tray or dismiss #quota-popover
    const searchInp = root.querySelector("#or-inline-search")!;
    const tray = root.querySelector(".or-tray")!;
    searchInp.focus();
    assert.equal(tray.hidden, false);

    const firstRow = tray.querySelector(".or-row")!;
    const rowIdSpan = firstRow.querySelector(".or-row-id")!;
    rowIdSpan.dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    assert.equal(pop.classList.contains("visible"), true);

    ctrl.update(makeState({ snapshot: customChipSnap }), false);
    assert.equal(
      tray.querySelector(".or-row"),
      firstRow,
      "unchanged update() right after openTray() must not rebuild tray rows",
    );
    assert.equal(
      pop.classList.contains("visible"),
      true,
      "unchanged update() right after openTray() must not dismiss #quota-popover",
    );

    // 2b) Toggling :free inside open tray keeps lastTraySig synced across immediate unchanged polls
    const freePill = tray.querySelector('button[data-pill="free"]')!;
    freePill.click();
    assert.equal(tray.querySelector('button[data-pill="free"]')!.getAttribute("aria-pressed"), "true");
    const freeFirstRow = tray.querySelector(".or-row")!;
    freeFirstRow.querySelector(".or-row-id")!.dispatchEvent(new FakeEvent("mouseenter"));
    assert.equal(pop.classList.contains("visible"), true);

    ctrl.update(makeState({ snapshot: customChipSnap }), false);
    assert.equal(
      tray.querySelector(".or-row"),
      freeFirstRow,
      "unchanged update() after :free filter toggle must not rebuild tray rows",
    );
    assert.equal(
      pop.classList.contains("visible"),
      true,
      "unchanged update() after :free filter toggle must not dismiss #quota-popover",
    );

    ctrl.destroy();
  });

  it("canonicalizes DeepSeek V4.1 Flash across chip ZDR/pricing tooltip, search tray click/Enter, and :tee custom independence", () => {
    const { ctrl, root, calls, tooltip } = makeCardHarness();
    const snap = configuredOpenRouterSnapshot({ zdr_only: true });
    ctrl.update(makeState({ snapshot: snap }), false);

    // Canonical chip matches live deepseek/deepseek-v4.1-flash-1214 for ZDR* badge, 1.05M ctx & OpenRouter tooltip pricing
    const dsChip = root.querySelector('.m-chip[data-model-id="deepseek-v4.1-flash"]')!;
    assert.equal(dsChip.getAttribute("aria-checked"), "true");
    assert.ok(dsChip.textContent.includes("ZDR*"));
    dsChip.dispatchEvent(new FakeEvent("mouseenter"));
    const tipEl = env.document.getElementById("model-tooltip")!;
    assert.equal(tipEl.querySelector(".tip-id")?.textContent, "deepseek-v4.1-flash");
    assert.ok(tipEl.querySelector(".tip-meta")?.textContent.includes("1.05M context"));
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$0.10"));
    assert.ok(tipEl.querySelector(".tip-price")?.textContent.includes("$0.40"));
    dsChip.dispatchEvent(new FakeEvent("mouseleave"));
    env.flushTimers();

    // Search tray matches deepseek/deepseek-v4.1-flash-1214 as Added and toggles canonical deepseek-v4.1-flash on click & Enter
    const searchInp = root.querySelector("#or-inline-search")!;
    const tray = root.querySelector(".or-tray")!;
    searchInp.focus();
    searchInp.value = "deepseek-v4.1-flash";
    searchInp.dispatchEvent(new FakeEvent("input"));
    const rows = tray.querySelectorAll(".or-row");
    const canonRow = rows.find((r) => r.dataset.modelId === "deepseek/deepseek-v4.1-flash-1214")!;
    assert.equal(canonRow.querySelector("button")?.textContent, "\u2713 Added");
    canonRow.querySelector("button")!.click();
    assert.equal(calls.at(-1), "toggleModel:deepseek-v4.1-flash");

    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(calls.at(-1), "toggleModel:deepseek-v4.1-flash");

    // :tee custom variant remains independent
    const teeRow = rows.find((r) => r.dataset.modelId === "deepseek/deepseek-v4.1-flash-1017:tee")!;
    assert.equal(teeRow.querySelector("button")?.textContent, "+ Add");
    teeRow.querySelector("button")!.click();
    assert.equal(calls.at(-1), "toggleModel:deepseek/deepseek-v4.1-flash-1017:tee");

    // Uncached legacy slug typed in search toggles canonical deepseek-v4.1-flash on Enter
    searchInp.value = "deepseek/deepseek-v4.1-flash";
    searchInp.dispatchEvent(new FakeEvent("input"));
    searchInp.dispatchEvent(new FakeEvent("keydown", { key: "Enter" }));
    assert.equal(calls.at(-1), "toggleModel:deepseek-v4.1-flash");

    ctrl.destroy();
    tooltip.destroy();
  });
});
