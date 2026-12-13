import assert from "node:assert/strict";
import fs from "node:fs";
import { describe, it } from "node:test";
import {
  CURATED_OLLAMA_MODEL_CATALOG,
  CURATED_OPENROUTER_MODEL_CATALOG,
  DEFAULT_CODEX_CONFIG,
  DEFAULT_CODEX_MODEL_PRESETS,
  DEFAULT_ENABLED_CODEX_MODELS,
  DEFAULT_ENABLED_MODELS,
  DEFAULT_ENABLED_OLLAMA_MODELS,
  DEFAULT_ENABLED_OPENROUTER_MODELS,
  DEFAULT_MODEL_PRESETS,
  DEFAULT_OLLAMA_CONFIG,
  DEFAULT_OLLAMA_MODEL_PRESETS,
  DEFAULT_OPENROUTER_CONFIG,
  DEFAULT_OPENROUTER_MODEL_PRESETS,
  PLACEHOLDER_API_KEY,
} from "../src/catalogs.ts";
import { formatCaughtError } from "../src/decoder_primitives.ts";
import {
  normalizeHostPlatform,
  parseGetOpenRouterKeyResult,
  parseGetOpenRouterModelsResult,
  parseOllamaBalanceStatus,
  parseOpenRouterKeyStatusSnapshot,
  parseRedactedOpenRouterConfig,
  parseSettingsSnapshot,
  parseStartCodexLoginPayload,
  parseTestConnectionPayload,
  parseUpdateStatusSnapshot,
  validateApiKey,
} from "../src/decoders.ts";
import { type InstallChannel } from "../src/types.ts";
import { parseSessionUsage, parseUsageSummary } from "../src/usage_decoders.ts";

function loadFixture(name: string): unknown {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as unknown;
}

function cloneJson<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

describe("golden wire fixtures (Rust <-> TS parity)", () => {
  it("parses the authenticated Settings Codex quota projection, including a missing reset", () => {
    const active = loadFixture("settings_snapshot_active.json") as {
      config: { providers: { codex: { authenticated: boolean } } };
    };
    assert.equal(parseSettingsSnapshot(active)?.codex_usage_limits, null);
    active.config.providers.codex.authenticated = true;
    const parsed = parseSettingsSnapshot({
      ...active,
      codex_usage_limits: loadFixture("settings_codex_usage_limits.json"),
    });
    assert.deepEqual(parsed?.codex_usage_limits, {
      five_hour: {
        used_percent: 37.5,
        resets_at: 1_747_310_400,
        observed_at_ms: 1_747_299_990_000,
      },
      weekly: {
        used_percent: 72.25,
        resets_at: null,
        observed_at_ms: 1_747_299_900_000,
      },
    });
  });

  it("parses the Antigravity subscription projection and fails closed on malformed parts", () => {
    const active = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
    assert.equal(parseSettingsSnapshot(active)?.antigravity_subscription, null);
    assert.equal(
      parseSettingsSnapshot({ ...active, antigravity_subscription: null })?.antigravity_subscription,
      null,
    );
    const fixture = loadFixture("settings_antigravity_subscription.json");
    const parsed = parseSettingsSnapshot({ ...active, antigravity_subscription: fixture });
    assert.deepEqual(parsed?.antigravity_subscription, {
      tier_name: "Google AI Pro",
      email: "user@example.com",
      groups: [
        {
          display_name: "Gemini Models",
          buckets: [
            { window: "5h", remaining_fraction: 0, resets_at_ms: 1_764_501_412_000, disabled: true },
            { window: "weekly", remaining_fraction: 0, resets_at_ms: 1_764_745_377_000, disabled: false },
          ],
        },
        {
          display_name: "Claude and GPT models",
          buckets: [
            { window: "5h", remaining_fraction: 1, resets_at_ms: 1_764_504_559_000, disabled: false },
            { window: "weekly", remaining_fraction: 0.36778185, resets_at_ms: 1_764_745_574_000, disabled: false },
          ],
        },
      ],
    });

    const messy = cloneJson(fixture) as {
      email: unknown;
      groups: Array<{ display_name: unknown; buckets: Array<Record<string, unknown>> }>;
    };
    messy.email = null;
    messy.groups[0].buckets.reverse();
    messy.groups[0].buckets[0].resets_at_ms = null;
    messy.groups[1].buckets[0].window = "daily";
    messy.groups[1].buckets[1].remaining_fraction = 1.5;
    messy.groups.push({ display_name: 7, buckets: [] });
    messy.groups.push({ display_name: "   ", buckets: messy.groups[0].buckets });
    messy.groups[0].display_name = "Gemini Models (Preview) ";
    assert.deepEqual(
      parseSettingsSnapshot({ ...active, antigravity_subscription: messy })?.antigravity_subscription,
      {
        tier_name: "Google AI Pro",
        email: null,
        groups: [
          {
            display_name: "Gemini Models (Preview) ",
            buckets: [
              { window: "5h", remaining_fraction: 0, resets_at_ms: 1_764_501_412_000, disabled: true },
              { window: "weekly", remaining_fraction: 0, resets_at_ms: null, disabled: false },
            ],
          },
        ],
      },
      "display names stay verbatim; buckets sort 5h-first; bad windows, fractions and groups drop",
    );

    const allGroupsInvalid = cloneJson(fixture) as { groups: Array<{ buckets: unknown[] }> };
    for (const group of allGroupsInvalid.groups) group.buckets = [{ window: "daily" }];
    for (const bad of [
      { ...(fixture as object), tier_name: "" },
      { ...(fixture as object), groups: [] },
      allGroupsInvalid,
      { groups: [] },
      "Pro",
      [],
    ]) {
      const snap = parseSettingsSnapshot({ ...active, antigravity_subscription: bad });
      assert.ok(snap, "a malformed subscription must not invalidate the snapshot");
      assert.equal(snap.antigravity_subscription, null);
    }
  });

  it("decodes antigravity_subscription_state across valid, omitted/null, and invalid inputs without invalidating the snapshot", () => {
    const active = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
    assert.equal(parseSettingsSnapshot(active)?.antigravity_subscription_state, null);
    assert.equal(
      parseSettingsSnapshot({ ...active, antigravity_subscription_state: null })
        ?.antigravity_subscription_state,
      null,
    );

    for (const valid of ["loading", "ready", "unavailable"] as const) {
      const parsed = parseSettingsSnapshot({ ...active, antigravity_subscription_state: valid });
      assert.ok(parsed);
      assert.equal(parsed.antigravity_subscription_state, valid);
    }

    for (const invalid of ["", "pending", "Ready", 123, true, {}, []]) {
      const parsed = parseSettingsSnapshot({ ...active, antigravity_subscription_state: invalid });
      assert.ok(parsed, `invalid state ${String(invalid)} must not invalidate snapshot`);
      assert.equal(parsed.antigravity_subscription_state, null);
    }
  });

  it("parses settings_snapshot_active.json with RSS, account_plan, mixed calls, and strips Rust-only cloudcode", () => {
    const raw = loadFixture("settings_snapshot_active.json");
    const parsed = parseSettingsSnapshot(raw);
    assert.ok(parsed !== null);

    assert.equal(parsed.binary_version, "0.1.0");
    assert.equal(parsed.proxy.reachable, true);
    assert.equal(parsed.proxy.status, "ok");
    assert.equal(parsed.proxy.version, "0.1.0");
    assert.equal(parsed.proxy.protocol_version, 1);
    assert.equal(parsed.proxy.error, null);
    assert.equal(parsed.version_skew, false);

    assert.equal(parsed.proxy_rss_bytes, 25_165_824);
    assert.equal(parsed.stats?.proxy_rss_bytes, 25_165_824);
    assert.equal(parsed.stats?.max_context_tokens, 512_000);
    assert.deepEqual(parsed.account_plan, {
      mode: "auto",
      resolved: "organization",
    });
    assert.equal(parsed.platform, "macos");
    assert.equal(parsed.ls_telemetry_active, false);
    assert.equal(parsed.ls_catalog_refreshed, false);
    assert.equal(parsed.last_catalog_refresh_at_ms, 1_747_299_990_000);

    assert.equal(parsed.config.schema_version, 1);
    assert.deepEqual(parsed.config.proxy, { host: "127.0.0.1", port: 24141 });
    assert.equal(parsed.config.launcher_auto_start, true);
    assert.equal(parsed.config.providers.gemini.api_key_configured, true);
    assert.equal(parsed.config.providers.gemini.api_key_hint, "AIza...1234");
    assert.deepEqual(parsed.config.providers.gemini.enabled_models, [
      "gemini-4-carbon",
      "gemini-4-neon",
      "gemini-4-hydrogen",
    ]);
    assert.deepEqual(parsed.config.providers.codex, DEFAULT_CODEX_CONFIG);
    assert.deepEqual(parsed.config.providers.ollama, DEFAULT_OLLAMA_CONFIG);
    assert.deepEqual(parsed.config.providers.opencode_go, {
      base_url: "https://opencode.ai/inference/go",
      enabled_models: ["kimi-k3.1-pro", "deepseek-v4.1-flash"],
      timeout_secs: 900,
    });

    const withoutOpenCodeGo = cloneJson(raw) as {
      config: { providers: Record<string, unknown> };
    };
    delete withoutOpenCodeGo.config.providers.opencode_go;
    const parsedWithoutOpenCodeGo = parseSettingsSnapshot(withoutOpenCodeGo);
    assert.ok(parsedWithoutOpenCodeGo !== null);
    assert.equal("cloudcode" in parsedWithoutOpenCodeGo.config, false);
    const ocgoOmitted = parsedWithoutOpenCodeGo.config.providers.opencode_go;
    assert.ok(
      ocgoOmitted === undefined ||
        (typeof ocgoOmitted.base_url === "string" &&
          Array.isArray(ocgoOmitted.enabled_models) &&
          typeof ocgoOmitted.timeout_secs === "number"),
      "omitted providers.opencode_go in partial fixtures must omit or default cleanly",
    );

    assert.equal(parsed.launcher_integration?.state, "active");
    assert.equal(parsed.launcher_integration?.enabled, true);
    assert.equal(parsed.launcher_integration?.hybrid_active, true);
    assert.equal(parsed.launcher_integration?.shell, "zsh");

    assert.equal(parsed.supported_models.length, 5);
    assert.deepEqual(parsed.supported_models, DEFAULT_MODEL_PRESETS);
    assert.equal(parsed.supported_codex_models.length, 4);
    assert.deepEqual(parsed.supported_codex_models, DEFAULT_CODEX_MODEL_PRESETS);
    assert.equal(parsed.supported_ollama_models.length, 12);
    assert.deepEqual(parsed.supported_ollama_models, DEFAULT_OLLAMA_MODEL_PRESETS);
    assert.equal(CURATED_OLLAMA_MODEL_CATALOG.length, 12);
    assert.deepEqual(DEFAULT_ENABLED_OLLAMA_MODELS, [
      "deepseek-v4.1-flash:1017",
      "gemma4:31b",
      "glm-5.3",
      "kimi-k3.1-pro",
    ]);
    assert.deepEqual(
      CURATED_OLLAMA_MODEL_CATALOG.filter((m) => m.defaultOn).map((m) => m.id),
      DEFAULT_ENABLED_OLLAMA_MODELS,
    );
    assert.equal(parsed.ollama_balance, null);
    assert.equal(parsed.codex_login_pending, false);

    assert.ok(parsed.stats !== null);
    assert.equal(parsed.stats.usage.requests, 2);
    assert.equal(parsed.stats.usage.cache_hit_ratio, 0.625);
    assert.equal(parsed.stats.recent_calls.length, 2);
    assert.equal(parsed.stats.recent_calls[0].provider, "antigravity");
    assert.equal(parsed.stats.recent_calls[0].source, "builtin");
    assert.equal(parsed.stats.recent_calls[0].cold_start, true);
    assert.equal(parsed.stats.recent_calls[1].provider, "gemini");
    assert.equal(parsed.stats.recent_calls[1].source, "proxy");
    assert.equal(parsed.stats.by_model.length, 2);

    // Rust-only wire fields are ignored cleanly by the TS surface
    assert.equal("cloudcode" in parsed, false);
    assert.equal("cloudcode" in parsed.config, false);
    assert.equal("cloudcode" in parsed.stats, false);
  });

  it("normalizes stats.max_context_tokens across missing, non-positive, non-finite, and positive inputs", () => {
    const cases: Array<[unknown, number | null]> = [
      [undefined, null],
      [null, null],
      [0, null],
      [-100, null],
      [Number.NaN, null],
      [Number.POSITIVE_INFINITY, null],
      ["512000", null],
      [512_000, 512_000],
    ];
    for (const [input, expected] of cases) {
      const raw = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
      const stats = { ...(raw.stats as Record<string, unknown>) };
      if (input === undefined) {
        delete stats.max_context_tokens;
      } else {
        stats.max_context_tokens = input;
      }
      const parsed = parseSettingsSnapshot({ ...raw, stats });
      assert.ok(parsed !== null && parsed.stats !== null);
      assert.equal(parsed.stats.max_context_tokens, expected);
    }
  });

  it("parses settings_snapshot_day0_offline.json", () => {
    const raw = loadFixture("settings_snapshot_day0_offline.json");
    const parsed = parseSettingsSnapshot(raw);
    assert.ok(parsed !== null);

    assert.equal(parsed.config.providers.gemini.api_key_configured, false);
    assert.equal(parsed.config.providers.gemini.api_key_hint, null);
    assert.deepEqual(parsed.config.providers.codex, DEFAULT_CODEX_CONFIG);
    assert.equal(parsed.config.launcher_auto_start, null);
    assert.equal(parsed.proxy.reachable, false);
    assert.equal(parsed.proxy.status, null);
    assert.equal(parsed.proxy.version, null);
    assert.equal(parsed.proxy.protocol_version, null);
    assert.equal(parsed.proxy.error, "connection refused");
    assert.equal(parsed.stats, null);
    assert.equal(parsed.proxy_rss_bytes, null);
    assert.equal(parsed.launcher_integration?.state, "manual_required");
    assert.equal(parsed.launcher_integration?.enabled, false);
    assert.equal(parsed.launcher_integration?.hybrid_active, false);
    assert.ok(parsed.launcher_integration?.manual_snippet?.includes("env.sh"));
    assert.equal(parsed.platform, "macos");
    assert.equal(parsed.ls_telemetry_active, false);
    assert.equal(parsed.last_catalog_refresh_at_ms, null);
    assert.deepEqual(parsed.account_plan, { mode: "auto", resolved: null });
  });

  it("parses usage_summary_7d.json with 7 buckets and model/provider breakdowns", () => {
    const raw = loadFixture("usage_summary_7d.json");
    const parsed = parseUsageSummary(raw);
    assert.ok(parsed !== null);

    assert.equal(parsed.range, "7d");
    assert.equal(parsed.since_utc, "2026-05-09T00:00:00Z");
    assert.equal(parsed.totals.label, "");
    assert.equal(parsed.totals.requests, 3);
    assert.equal(parsed.totals.input_tokens, 3500);
    assert.equal(parsed.totals.cached_tokens, 2000);
    assert.equal(parsed.totals.output_tokens, 850);
    assert.equal(parsed.totals.reasoning_tokens, 170);

    assert.equal(parsed.buckets.length, 7);
    assert.equal(parsed.by_model.length, 3);
    assert.equal(parsed.by_model[0].source, "proxy");
    assert.equal(parsed.by_model[0].model_count, null);
    assert.equal(parsed.by_model[1].provider, "antigravity");
    assert.equal(parsed.by_model[1].source, "builtin");

    assert.equal(parsed.by_provider.length, 2);
    assert.equal(parsed.by_provider[0].key, "gemini");
    assert.equal(parsed.by_provider[0].source, null);
    assert.equal(parsed.by_provider[0].model_count, 2);
    assert.equal(parsed.by_provider[1].key, "antigravity");
    assert.equal(parsed.by_provider[1].source, null);
    assert.equal(parsed.by_provider[1].model_count, 1);

    assert.equal(parsed.by_project.length, 3);
    assert.equal(parsed.by_project[0].key, "agy:proj-acme-web");
    assert.equal(parsed.by_project[0].project_display_name, "acme-web");
    assert.equal(parsed.by_project[0].model_count, 1);
    assert.equal(parsed.by_project[1].key, "agy:proj-acme-cloud");
    assert.equal(parsed.by_project[1].project_display_name, "acme-org/cloud-app");
    assert.equal(parsed.by_project[2].key, "");
    assert.equal(parsed.by_project[2].project_display_name, null);
    assert.equal(
      parsed.by_project.reduce((acc, r) => acc + r.requests, 0),
      parsed.totals.requests,
    );
    assert.equal(
      parsed.by_project.reduce((acc, r) => acc + r.input_tokens, 0),
      parsed.totals.input_tokens,
    );
    assert.equal(parsed.by_project_models.length, 3);
    assert.equal(parsed.by_project_models[0].project, "agy:proj-acme-web");
    assert.equal(parsed.by_project_models[0].model, "gemini-4-carbon");
    assert.equal(parsed.by_project_models[1].project, "agy:proj-acme-cloud");
    assert.equal(parsed.by_project_models[2].project, "");
  });

  it("parses test_connection_ok.json and start_codex_login.json", () => {
    const raw = loadFixture("test_connection_ok.json");
    const parsed = parseTestConnectionPayload(raw);
    assert.deepEqual(parsed, {
      ok: true,
      message: "Connected \u00b7 Google AI Studio",
    });

    const startRaw = loadFixture("start_codex_login.json");
    const startParsed = parseStartCodexLoginPayload(startRaw);
    assert.deepEqual(startParsed, {
      authorize_url:
        "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann",
      callback_listening: true,
      manual_fallback: false,
    });
    assert.equal(parseStartCodexLoginPayload({ authorize_url: "", callback_listening: true, manual_fallback: false }), null);
    assert.equal(parseStartCodexLoginPayload({ authorize_url: "https://auth.openai.com", callback_listening: "yes", manual_fallback: false }), null);
    assert.equal(parseStartCodexLoginPayload(null), null);
  });

  it("parses update_status_available.json golden fixture with all sleep-resilient fields", () => {
    const raw = loadFixture("update_status_available.json");
    const parsed = parseUpdateStatusSnapshot(raw);
    assert.deepEqual(parsed, {
      state: "available",
      channel: "npx",
      current_version: "0.1.3-dev.2",
      latest_version: "0.2.0",
      can_one_click_upgrade: true,
      fallback_command: "npx -y agy-companion@latest install",
      checked_at_ms: 1_760_000_000_000,
      error: null,
      checking: false,
      check_error: null,
      last_attempt_at_ms: 1_760_000_000_000,
      manual_cooldown_remaining_secs: null,
      auto_check_enabled: true,
      auto_check_disabled_by_env: false,
    });
  });

  it("parses openrouter_models_catalog.json and openrouter_key_status.json golden fixtures", () => {
    const catalogRaw = loadFixture("openrouter_models_catalog.json");
    const catalog = parseGetOpenRouterModelsResult(catalogRaw);
    assert.ok(catalog !== null);
    assert.equal(catalog.total_count, 6);
    assert.equal(catalog.coding_ready_count, 4);
    assert.equal(catalog.zdr_fetched, true);
    assert.equal(catalog.zdr_error, null);
    assert.equal(catalog.cached, false);
    assert.equal(catalog.fetched_at_ms, 1_747_300_000_000);
    assert.equal(catalog.models.length, 6);
    assert.equal(catalog.curated_models.length, 8);
    assert.deepEqual(
      catalog.curated_models.map((m) => m.id),
      CURATED_OPENROUTER_MODEL_CATALOG.map((m) => m.id),
    );

    const opus = catalog.models[0];
    assert.equal(opus.id, "anthropic/claude-opus-5.5");
    assert.equal(opus.context_length, 1_000_000);
    assert.equal(opus.max_output_tokens, 128_000);
    assert.equal(opus.pricing.prompt, 0.000005);
    assert.equal(opus.pricing.completion, 0.000025);
    assert.equal(opus.pricing.input_cache_read, 0.0000005);
    assert.equal(opus.pricing.input_cache_write, 0.00000625);
    assert.equal(opus.coding_ready, true);
    assert.deepEqual(opus.coding_filter_reasons, []);
    assert.equal(opus.zdr_supported, true);
    assert.equal(opus.zdr_strict, true);

    const sonnet = catalog.models[1];
    assert.equal(sonnet.id, "anthropic/claude-sonnet-5.5");
    assert.equal(sonnet.zdr_supported, true);
    assert.equal(sonnet.zdr_strict, false);

    const freeModel = catalog.models[3];
    assert.equal(freeModel.id, "qwen/qwen4-coder:free");
    assert.equal(freeModel.pricing.prompt, 0);
    assert.equal(freeModel.pricing.completion, 0);
    assert.equal(freeModel.coding_ready, true);
    assert.equal(freeModel.zdr_supported, false);

    const autoRouter = catalog.models[4];
    assert.equal(autoRouter.id, "openrouter/auto");
    assert.equal(autoRouter.pricing.prompt, null);
    assert.equal(autoRouter.pricing.completion, null);
    assert.equal(autoRouter.coding_ready, false);
    assert.deepEqual(autoRouter.coding_filter_reasons, ["no_tools", "dynamic_router"]);

    const flux = catalog.models[5];
    assert.equal(flux.id, "black-forest-labs/flux-2-pro");
    assert.equal(flux.pricing.image, 0.04);
    assert.equal(flux.coding_ready, false);
    assert.deepEqual(flux.coding_filter_reasons, [
      "non_text_output",
      "no_tools",
      "low_context",
    ]);

    const keyRaw = loadFixture("openrouter_key_status.json");
    const keyRes = parseGetOpenRouterKeyResult(keyRaw);
    assert.deepEqual(keyRes, {
      configured: true,
      stale: false,
      last_error: null,
      key_status: {
        label: "dev-coding-key",
        limit_usd: 50,
        limit_remaining_usd: 31.4,
        limit_reset: "monthly",
        include_byok_in_limit: false,
        usage_usd: 18.6,
        usage_daily_usd: 1.42,
        usage_weekly_usd: 6.1,
        usage_monthly_usd: 18.6,
        byok_usage_usd: 0.85,
        byok_usage_daily_usd: 0.2,
        byok_usage_weekly_usd: 0.5,
        byok_usage_monthly_usd: 0.85,
        is_free_tier: false,
        rate_limit_requests: 200,
        rate_limit_interval: "10s",
        free_model_daily_requests: 1000,
        fetched_at_ms: 1_747_300_000_000,
        next_allowed_poll_at_ms: 1_747_300_060_000,
        last_error: null,
      },
    });
  });
});

describe("parseSettingsSnapshot defensive invariants", () => {
  const activeBase = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;

  it("rejects non-object inputs and missing required top-level fields", () => {
    assert.equal(parseSettingsSnapshot(null), null);
    assert.equal(parseSettingsSnapshot(undefined), null);
    assert.equal(parseSettingsSnapshot([]), null);
    assert.equal(parseSettingsSnapshot("string"), null);

    const noConfig = cloneJson(activeBase);
    delete noConfig.config;
    assert.equal(parseSettingsSnapshot(noConfig), null);

    const noProxy = cloneJson(activeBase);
    delete noProxy.proxy;
    assert.equal(parseSettingsSnapshot(noProxy), null);

    const badSkew = cloneJson(activeBase);
    badSkew.version_skew = "false";
    assert.equal(parseSettingsSnapshot(badSkew), null);
  });

  it("enforces strict nullable fields (rejects undefined or non-finite numbers) and malformed stats", () => {
    const missingHint = cloneJson(activeBase) as {
      config: { providers: { gemini: Record<string, unknown> } };
    };
    delete missingHint.config.providers.gemini.api_key_hint;
    assert.equal(parseSettingsSnapshot(missingHint), null);

    const missingProxyStatus = cloneJson(activeBase) as { proxy: Record<string, unknown> };
    delete missingProxyStatus.proxy.status;
    assert.equal(parseSettingsSnapshot(missingProxyStatus), null);

    const nonFinitePort = cloneJson(activeBase) as { config: { proxy: Record<string, unknown> } };
    nonFinitePort.config.proxy.port = Number.NaN;
    assert.equal(parseSettingsSnapshot(nonFinitePort), null);

    const badStats = cloneJson(activeBase);
    badStats.stats = { usage: { requests: 1 } };
    assert.equal(parseSettingsSnapshot(badStats), null);

    const omittedStats = cloneJson(activeBase);
    delete omittedStats.stats;
    const parsedOmitted = parseSettingsSnapshot(omittedStats);
    assert.ok(parsedOmitted !== null);
    assert.equal(parsedOmitted.stats, null);
  });

  it("handles launcher_integration leniently (null, missing, or unknown state)", () => {
    for (const candidate of [null, undefined, { state: "bogus", enabled: true, hybrid_active: true }]) {
      const sample = cloneJson(activeBase);
      sample.launcher_integration = candidate;
      const parsed = parseSettingsSnapshot(sample);
      assert.ok(parsed !== null);
      assert.equal(parsed.launcher_integration, null);
    }
  });

  it("resolves proxy_rss_bytes from top-level first, then falls back to stats.proxy_rss_bytes", () => {
    const topWins = cloneJson(activeBase) as Record<string, unknown> & {
      stats: Record<string, unknown>;
    };
    topWins.proxy_rss_bytes = 33_554_432;
    topWins.stats.proxy_rss_bytes = 12_582_912;
    assert.equal(parseSettingsSnapshot(topWins)?.proxy_rss_bytes, 33_554_432);

    const fallbackFromNull = cloneJson(activeBase) as Record<string, unknown> & {
      stats: Record<string, unknown>;
    };
    fallbackFromNull.proxy_rss_bytes = null;
    fallbackFromNull.stats.proxy_rss_bytes = 18_874_368;
    assert.equal(parseSettingsSnapshot(fallbackFromNull)?.proxy_rss_bytes, 18_874_368);

    const fallbackFromOmitted = cloneJson(activeBase) as Record<string, unknown> & {
      stats: Record<string, unknown>;
    };
    delete fallbackFromOmitted.proxy_rss_bytes;
    fallbackFromOmitted.stats.proxy_rss_bytes = 18_874_368;
    assert.equal(parseSettingsSnapshot(fallbackFromOmitted)?.proxy_rss_bytes, 18_874_368);

    const bothNull = cloneJson(activeBase) as Record<string, unknown> & {
      stats: Record<string, unknown>;
    };
    bothNull.proxy_rss_bytes = null;
    bothNull.stats.proxy_rss_bytes = null;
    assert.equal(parseSettingsSnapshot(bothNull)?.proxy_rss_bytes, null);
  });

  it("preserves explicit empty enabled_models [] pause and falls back when omitted", () => {
    const paused = cloneJson(activeBase) as {
      config: { providers: { gemini: Record<string, unknown> } };
    };
    paused.config.providers.gemini.enabled_models = [];
    assert.deepEqual(
      parseSettingsSnapshot(paused)?.config.providers.gemini.enabled_models,
      [],
    );

    const dirty = cloneJson(activeBase) as {
      config: { providers: { gemini: Record<string, unknown> } };
    };
    dirty.config.providers.gemini.enabled_models = ["  gemini-4-carbon ", "", 42, "   "];
    assert.deepEqual(
      parseSettingsSnapshot(dirty)?.config.providers.gemini.enabled_models,
      ["gemini-4-carbon"],
    );

    const omitted = cloneJson(activeBase) as {
      config: { providers: { gemini: Record<string, unknown> } };
    };
    delete omitted.config.providers.gemini.enabled_models;
    assert.deepEqual(
      parseSettingsSnapshot(omitted)?.config.providers.gemini.enabled_models,
      DEFAULT_ENABLED_MODELS,
    );
  });

  it("parses authenticated, omitted, paused, and rejects malformed providers.codex", () => {
    const authed = cloneJson(activeBase) as {
      config: { providers: { codex?: Record<string, unknown> } };
    };
    authed.config.providers.codex = {
      base_url: "https://chatgpt.com/backend-api/codex",
      default_model: "gpt-6.2-astra",
      enabled_models: [],
      timeout_secs: 600,
      authenticated: true,
      account_hint: "j***@example.com",
      plan_type: "pro",
      expires_at_ms: 1_950_000_000_000,
    };
    const parsedAuthed = parseSettingsSnapshot(authed);
    assert.deepEqual(parsedAuthed?.config.providers.codex, {
      base_url: "https://chatgpt.com/backend-api/codex",
      default_model: "gpt-6.2-astra",
      enabled_models: [],
      timeout_secs: 600,
      authenticated: true,
      account_hint: "j***@example.com",
      plan_type: "pro",
      expires_at_ms: 1_950_000_000_000,
    });

    // Omitted providers.codex defaults cleanly for backwards compatibility (e.g. legacy mock snapshots)
    const omittedCodex = cloneJson(activeBase) as {
      config: { providers: { codex?: Record<string, unknown> } };
    };
    delete omittedCodex.config.providers.codex;
    const parsedOmitted = parseSettingsSnapshot(omittedCodex);
    assert.deepEqual(parsedOmitted?.config.providers.codex, {
      ...DEFAULT_CODEX_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
    });

    // Present-but-malformed providers.codex fails closed (returns null)
    const malformedCases: Array<(c: Record<string, unknown>) => void> = [
      (c) => {
        c.codex = "not-an-object";
      },
      (c) => {
        c.codex = { ...(c.codex as Record<string, unknown>), authenticated: "true" };
      },
      (c) => {
        const copy = { ...(c.codex as Record<string, unknown>) };
        delete copy.account_hint;
        c.codex = copy;
      },
      (c) => {
        c.codex = { ...(c.codex as Record<string, unknown>), expires_at_ms: Number.NaN };
      },
      (c) => {
        c.codex = { ...(c.codex as Record<string, unknown>), enabled_models: "gpt-6.2-sol" };
      },
    ];
    for (const mutate of malformedCases) {
      const sample = cloneJson(activeBase) as {
        config: { providers: Record<string, unknown> };
      };
      mutate(sample.config.providers);
      assert.equal(parseSettingsSnapshot(sample), null);
    }
  });

  it("falls back to DEFAULT_MODEL_PRESETS when supported_models is empty or invalid", () => {
    for (const candidate of [[], null, [{ id: "", display_name: "X", short_label: "X" }]]) {
      const sample = cloneJson(activeBase);
      sample.supported_models = candidate;
      assert.deepEqual(parseSettingsSnapshot(sample)?.supported_models, DEFAULT_MODEL_PRESETS);
    }

    const partial = cloneJson(activeBase);
    partial.supported_models = [
      { id: "custom-1", display_name: "Custom 1", short_label: "C1" },
      { id: "", display_name: "Broken", short_label: "B" },
    ];
    assert.deepEqual(parseSettingsSnapshot(partial)?.supported_models, [
      { id: "custom-1", display_name: "Custom 1", short_label: "C1" },
    ]);

    // supported_codex_models fallback and strict boolean codex_login_pending validation
    const codexOmitted = cloneJson(activeBase);
    delete codexOmitted.supported_codex_models;
    delete codexOmitted.codex_login_pending;
    const parsedCodexOmitted = parseSettingsSnapshot(codexOmitted);
    assert.deepEqual(parsedCodexOmitted?.supported_codex_models, DEFAULT_CODEX_MODEL_PRESETS);
    assert.equal(parsedCodexOmitted?.codex_login_pending, false);

    const badPending = cloneJson(activeBase);
    badPending.codex_login_pending = "true";
    assert.equal(parseSettingsSnapshot(badPending), null);
  });

  it("parses all account_plan modes and defaults unknown values safely", () => {
    for (const mode of ["auto", "personal", "organization", "custom"] as const) {
      const sample = cloneJson(activeBase);
      sample.account_plan = { mode, resolved: "personal" };
      assert.deepEqual(parseSettingsSnapshot(sample)?.account_plan, {
        mode,
        resolved: "personal",
      });
    }

    const unknown = cloneJson(activeBase);
    unknown.account_plan = { mode: "enterprise", resolved: "other" };
    assert.deepEqual(parseSettingsSnapshot(unknown)?.account_plan, {
      mode: "auto",
      resolved: null,
    });

    const missing = cloneJson(activeBase);
    delete missing.account_plan;
    assert.deepEqual(parseSettingsSnapshot(missing)?.account_plan, {
      mode: "auto",
      resolved: null,
    });
  });

  it("skips malformed recent_calls and by_model rows and defaults optional fields", () => {
    const sample = cloneJson(activeBase) as {
      stats: { recent_calls: unknown[]; by_model: unknown[] };
    };
    sample.stats.recent_calls = [
      { broken: true },
      {
        timestamp_ms: 1747300100000,
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-neon",
        input_tokens: 100,
        cached_tokens: 50,
        output_tokens: 20,
      },
    ];
    sample.stats.by_model = [
      null,
      {
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-neon",
        requests: 1,
        input_tokens: 100,
        cached_tokens: 50,
        output_tokens: 20,
      },
    ];

    const parsed = parseSettingsSnapshot(sample);
    assert.ok(parsed?.stats);
    assert.equal(parsed.stats.recent_calls.length, 1);
    assert.equal(parsed.stats.recent_calls[0].reasoning_tokens, 0);
    assert.equal(parsed.stats.recent_calls[0].latency_ms, 0);
    assert.equal(parsed.stats.recent_calls[0].cold_start, false);
    assert.equal(parsed.stats.recent_calls[0].cache_break, false);
    assert.equal(parsed.stats.by_model.length, 1);
    assert.equal(parsed.stats.by_model[0].reasoning_tokens, 0);
    assert.equal(parsed.stats.by_model[0].total_latency_ms, 0);
    assert.equal(parsed.stats.by_model[0].model_display_name, null);
    assert.equal(parsed.stats.by_model[0].subagent, null);

    const withSubagent = cloneJson(activeBase) as { stats: { by_model: unknown[] } };
    withSubagent.stats.by_model = [
      {
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-hydrogen",
        requests: 68,
        input_tokens: 16_400_000,
        cached_tokens: 14_596_000,
        output_tokens: 58_000,
        reasoning_tokens: 2_000,
        total_latency_ms: 12_000,
        subagent: {
          requests: 50,
          input_tokens: 11_100_000,
          cached_tokens: 10_323_000,
          output_tokens: 40_000,
          reasoning_tokens: 1_500,
        },
      },
      {
        provider: "antigravity",
        source: "builtin",
        model: "gemini-4-neon",
        requests: 5,
        input_tokens: 500_000,
        cached_tokens: 400_000,
        output_tokens: 2_000,
        subagent: {
          requests: 2,
          input_tokens: 200_000,
          cached_tokens: 150_000,
          output_tokens: 800,
        },
      },
      {
        provider: "antigravity",
        source: "builtin",
        model: "gemini-4-carbon",
        requests: 3,
        input_tokens: 100_000,
        cached_tokens: 50_000,
        output_tokens: 500,
        subagent: {
          requests: 0,
          input_tokens: 0,
          cached_tokens: 0,
          output_tokens: 0,
        },
      },
      {
        provider: "antigravity",
        source: "builtin",
        model: "gemini-3.8-flash",
        requests: 1,
        input_tokens: 10_000,
        cached_tokens: 0,
        output_tokens: 100,
        subagent: { requests: "bad", input_tokens: 100 },
      },
    ];
    const parsedSub = parseSettingsSnapshot(withSubagent);
    assert.ok(parsedSub?.stats);
    assert.equal(parsedSub.stats.by_model.length, 4);
    assert.deepEqual(parsedSub.stats.by_model[0].subagent, {
      requests: 50,
      input_tokens: 11_100_000,
      cached_tokens: 10_323_000,
      output_tokens: 40_000,
      reasoning_tokens: 1_500,
    });
    assert.deepEqual(parsedSub.stats.by_model[1].subagent, {
      requests: 2,
      input_tokens: 200_000,
      cached_tokens: 150_000,
      output_tokens: 800,
      reasoning_tokens: 0,
    });
    assert.equal(parsedSub.stats.by_model[2].subagent, null);
    assert.equal(parsedSub.stats.by_model[3].subagent, null);

    const withDisplay = cloneJson(activeBase) as { stats: { by_model: unknown[] } };
    withDisplay.stats.by_model = [
      {
        provider: "antigravity",
        source: "builtin",
        model: "gemini-5-nova",
        model_display_name: "Gemini 5 Nova (High)",
        requests: 2,
        input_tokens: 1000,
        cached_tokens: 800,
        output_tokens: 100,
      },
    ];
    const parsedWithDisplay = parseSettingsSnapshot(withDisplay);
    assert.equal(
      parsedWithDisplay?.stats?.by_model[0].model_display_name,
      "Gemini 5 Nova (High)",
    );
  });

  it("parses ls_telemetry_active true, false, omitted, and non-boolean safely", () => {
    const activeLs = cloneJson(activeBase);
    activeLs.ls_telemetry_active = true;
    assert.equal(parseSettingsSnapshot(activeLs)?.ls_telemetry_active, true);

    const inactiveLs = cloneJson(activeBase);
    inactiveLs.ls_telemetry_active = false;
    assert.equal(parseSettingsSnapshot(inactiveLs)?.ls_telemetry_active, false);

    const omittedLs = cloneJson(activeBase);
    delete omittedLs.ls_telemetry_active;
    assert.equal(parseSettingsSnapshot(omittedLs)?.ls_telemetry_active, false);

    const nonBoolLs = cloneJson(activeBase);
    nonBoolLs.ls_telemetry_active = "true";
    assert.equal(parseSettingsSnapshot(nonBoolLs)?.ls_telemetry_active, false);
  });

  it("parses reopen_pending true, false, omitted, and non-boolean safely", () => {
    const pending = cloneJson(activeBase);
    pending.reopen_pending = true;
    assert.equal(parseSettingsSnapshot(pending)?.reopen_pending, true);

    const idle = cloneJson(activeBase);
    idle.reopen_pending = false;
    assert.equal(parseSettingsSnapshot(idle)?.reopen_pending, false);

    const omitted = cloneJson(activeBase);
    delete omitted.reopen_pending;
    assert.equal(parseSettingsSnapshot(omitted)?.reopen_pending, false);

    const nonBool = cloneJson(activeBase);
    nonBool.reopen_pending = "true";
    assert.equal(parseSettingsSnapshot(nonBool)?.reopen_pending, false);
  });

  it("parses ls_catalog_refreshed true, false, omitted, and non-boolean safely", () => {
    const warmed = cloneJson(activeBase);
    warmed.ls_catalog_refreshed = true;
    assert.equal(parseSettingsSnapshot(warmed)?.ls_catalog_refreshed, true);

    const notWarmed = cloneJson(activeBase);
    notWarmed.ls_catalog_refreshed = false;
    assert.equal(parseSettingsSnapshot(notWarmed)?.ls_catalog_refreshed, false);

    const omitted = cloneJson(activeBase);
    delete omitted.ls_catalog_refreshed;
    assert.equal(parseSettingsSnapshot(omitted)?.ls_catalog_refreshed, false);

    const nonBool = cloneJson(activeBase);
    nonBool.ls_catalog_refreshed = "true";
    assert.equal(parseSettingsSnapshot(nonBool)?.ls_catalog_refreshed, false);
  });

  it("parses top-level last_catalog_refresh_at_ms safely across number, null, omitted, and invalid inputs", () => {
    const withTs = cloneJson(activeBase);
    withTs.last_catalog_refresh_at_ms = 1_750_000_000_000;
    assert.equal(parseSettingsSnapshot(withTs)?.last_catalog_refresh_at_ms, 1_750_000_000_000);

    const nullTs = cloneJson(activeBase);
    nullTs.last_catalog_refresh_at_ms = null;
    assert.equal(parseSettingsSnapshot(nullTs)?.last_catalog_refresh_at_ms, null);

    const omittedTs = cloneJson(activeBase);
    delete omittedTs.last_catalog_refresh_at_ms;
    assert.equal(parseSettingsSnapshot(omittedTs)?.last_catalog_refresh_at_ms, null);

    const nonFiniteTs = cloneJson(activeBase);
    nonFiniteTs.last_catalog_refresh_at_ms = Number.NaN;
    assert.equal(parseSettingsSnapshot(nonFiniteTs)?.last_catalog_refresh_at_ms, null);

    const stringTs = cloneJson(activeBase);
    stringTs.last_catalog_refresh_at_ms = "1750000000000";
    assert.equal(parseSettingsSnapshot(stringTs)?.last_catalog_refresh_at_ms, null);
  });

  it("parses config.check_for_updates across true, false, null, omitted, and invalid inputs", () => {
    const enabled = cloneJson(activeBase) as { config: Record<string, unknown> };
    enabled.config.check_for_updates = true;
    assert.equal(parseSettingsSnapshot(enabled)?.config.check_for_updates, true);

    const disabled = cloneJson(activeBase) as { config: Record<string, unknown> };
    disabled.config.check_for_updates = false;
    assert.equal(parseSettingsSnapshot(disabled)?.config.check_for_updates, false);

    const explicitNull = cloneJson(activeBase) as { config: Record<string, unknown> };
    explicitNull.config.check_for_updates = null;
    assert.equal(parseSettingsSnapshot(explicitNull)?.config.check_for_updates, null);

    const omitted = cloneJson(activeBase) as { config: Record<string, unknown> };
    delete omitted.config.check_for_updates;
    assert.equal(parseSettingsSnapshot(omitted)?.config.check_for_updates, null);

    const invalid = cloneJson(activeBase) as { config: Record<string, unknown> };
    invalid.config.check_for_updates = "false";
    assert.equal(parseSettingsSnapshot(invalid)?.config.check_for_updates, null);
  });

  it("parses parseUpdateStatusSnapshot channels (npx/uvx/direct/local) and all 6 additive fields with defensive defaults", () => {
    const channels: InstallChannel[] = ["npx", "uvx", "direct", "local"];
    for (const channel of channels) {
      const parsed = parseUpdateStatusSnapshot({
        state: "up_to_date",
        channel,
        current_version: "0.2.0",
        can_one_click_upgrade: channel === "npx" || channel === "uvx",
        fallback_command: "git pull && ./scripts/dev-install.sh",
      });
      assert.ok(parsed !== null, `channel ${channel} must parse`);
      assert.equal(parsed.channel, channel);
      // Defensive defaults when additive fields are omitted (backward compatibility)
      assert.equal(parsed.latest_version, null);
      assert.equal(parsed.checked_at_ms, null);
      assert.equal(parsed.error, null);
      assert.equal(parsed.checking, false);
      assert.equal(parsed.check_error, null);
      assert.equal(parsed.last_attempt_at_ms, null);
      assert.equal(parsed.manual_cooldown_remaining_secs, null);
      assert.equal(parsed.auto_check_enabled, true);
      assert.equal(parsed.auto_check_disabled_by_env, false);
    }

    // Explicit additive fields populated
    const full = parseUpdateStatusSnapshot({
      state: "available",
      channel: "direct",
      current_version: "0.2.0",
      latest_version: "0.3.0",
      can_one_click_upgrade: false,
      fallback_command: "https://github.com/Jacksunwei/agy-companion/releases/latest",
      checked_at_ms: 1_760_000_000_000,
      error: null,
      checking: true,
      check_error: "registry request failed: timed out",
      last_attempt_at_ms: 1_760_000_060_000,
      manual_cooldown_remaining_secs: 42,
      auto_check_enabled: false,
      auto_check_disabled_by_env: true,
    });
    assert.deepEqual(full, {
      state: "available",
      channel: "direct",
      current_version: "0.2.0",
      latest_version: "0.3.0",
      can_one_click_upgrade: false,
      fallback_command: "https://github.com/Jacksunwei/agy-companion/releases/latest",
      checked_at_ms: 1_760_000_000_000,
      error: null,
      checking: true,
      check_error: "registry request failed: timed out",
      last_attempt_at_ms: 1_760_000_060_000,
      manual_cooldown_remaining_secs: 42,
      auto_check_enabled: false,
      auto_check_disabled_by_env: true,
    });

    // Malformed additive field types fall back safely without rejecting the snapshot
    const fallbackOnBadTypes = parseUpdateStatusSnapshot({
      state: "up_to_date",
      channel: "local",
      current_version: "0.2.0",
      can_one_click_upgrade: false,
      fallback_command: "git pull && ./scripts/dev-install.sh",
      checking: "yes",
      check_error: 123,
      last_attempt_at_ms: Number.NaN,
      manual_cooldown_remaining_secs: "30",
      auto_check_enabled: "no",
      auto_check_disabled_by_env: 1,
    });
    assert.ok(fallbackOnBadTypes !== null);
    assert.equal(fallbackOnBadTypes.checking, false);
    assert.equal(fallbackOnBadTypes.check_error, null);
    assert.equal(fallbackOnBadTypes.last_attempt_at_ms, null);
    assert.equal(fallbackOnBadTypes.manual_cooldown_remaining_secs, null);
    assert.equal(fallbackOnBadTypes.auto_check_enabled, true);
    assert.equal(fallbackOnBadTypes.auto_check_disabled_by_env, false);

    // Unknown channel still rejected
    assert.equal(
      parseUpdateStatusSnapshot({
        state: "up_to_date",
        channel: "homebrew",
        current_version: "0.2.0",
        can_one_click_upgrade: false,
        fallback_command: "brew upgrade",
      }),
      null,
    );
  });
});

describe("parseUsageSummary & parseTestConnectionPayload edge cases", () => {
  const usageBase = loadFixture("usage_summary_7d.json") as Record<string, unknown>;

  it("accepts 1d/7d/30d, rejects invalid ranges or missing totals, and skips malformed rows", () => {
    for (const range of ["1d", "7d", "30d"] as const) {
      const sample = cloneJson(usageBase);
      sample.range = range;
      assert.equal(parseUsageSummary(sample)?.range, range);
    }

    const badRange = cloneJson(usageBase);
    badRange.range = "90d";
    assert.equal(parseUsageSummary(badRange), null);

    const noSince = cloneJson(usageBase);
    delete noSince.since_utc;
    assert.equal(parseUsageSummary(noSince), null);

    const badTotals = cloneJson(usageBase);
    badTotals.totals = { label: "" };
    assert.equal(parseUsageSummary(badTotals), null);

    const partialRows = cloneJson(usageBase);
    partialRows.buckets = [
      { label: "bad" },
      { label: "2026-05-15", requests: 1, input_tokens: 10, cached_tokens: 0, output_tokens: 5 },
    ];
    partialRows.by_model = [
      "junk",
      {
        key: "gemini-4-carbon",
        provider: "gemini",
        requests: 1,
        input_tokens: 10,
        cached_tokens: 0,
        output_tokens: 5,
      },
    ];
    const parsed = parseUsageSummary(partialRows);
    assert.ok(parsed !== null);
    assert.equal(parsed.buckets.length, 1);
    assert.equal(parsed.buckets[0].reasoning_tokens, 0);
    assert.equal(parsed.by_model.length, 1);
    assert.equal(parsed.by_model[0].avg_latency_ms, 0);
    assert.equal(parsed.by_model[0].source, null);
    assert.equal(parsed.by_model[0].model_count, null);

    // Omitted by_project / by_project_models fall back safely to [] for older payloads
    const legacy = cloneJson(usageBase);
    delete legacy.by_project;
    delete legacy.by_project_models;
    const parsedLegacy = parseUsageSummary(legacy);
    assert.ok(parsedLegacy !== null);
    assert.deepEqual(parsedLegacy.by_project, []);
    assert.deepEqual(parsedLegacy.by_project_models, []);

    // Malformed by_project / by_project_models entries are skipped cleanly
    const malformedProj = cloneJson(usageBase);
    malformedProj.by_project = [
      null,
      { key: 123 },
      {
        key: "/workspace/acme-web",
        provider: "",
        requests: 2,
        input_tokens: 100,
        cached_tokens: 20,
        output_tokens: 10,
      },
    ];
    malformedProj.by_project_models = [
      "junk",
      { project: "/workspace/acme-web", provider: "gemini" },
      {
        project: "/workspace/acme-web",
        provider: "gemini",
        source: "proxy",
        model: "gemini-4-carbon",
        input_tokens: 100,
        cached_tokens: 20,
        output_tokens: 10,
      },
    ];
    const parsedMalformedProj = parseUsageSummary(malformedProj);
    assert.ok(parsedMalformedProj !== null);
    assert.equal(parsedMalformedProj.by_project.length, 1);
    assert.equal(parsedMalformedProj.by_project[0].key, "/workspace/acme-web");
    assert.equal(parsedMalformedProj.by_project[0].project_display_name, null);
    assert.equal(parsedMalformedProj.by_project_models.length, 1);
    assert.equal(parsedMalformedProj.by_project_models[0].reasoning_tokens, 0);

    // Non-string project_display_name falls back cleanly to null
    const badDisplayName = cloneJson(usageBase);
    badDisplayName.by_project = [
      {
        key: "agy:proj-bad-name",
        provider: "",
        project_display_name: 42,
        requests: 1,
        input_tokens: 100,
        cached_tokens: 0,
        output_tokens: 10,
      },
    ];
    const parsedBadDisplay = parseUsageSummary(badDisplayName);
    assert.equal(parsedBadDisplay?.by_project[0].project_display_name, null);
  });

  it("handles parseTestConnectionPayload failure payloads and malformed objects", () => {
    assert.deepEqual(parseTestConnectionPayload({ ok: false, message: "401 Unauthorized" }), {
      ok: false,
      message: "401 Unauthorized",
    });
    assert.equal(parseTestConnectionPayload({ ok: true }), null);
    assert.equal(parseTestConnectionPayload({ ok: "true", message: "ok" }), null);
    assert.equal(parseTestConnectionPayload(null), null);
  });
});

describe("formatCaughtError, normalizeHostPlatform & validateApiKey", () => {
  it("formats caught error objects and falls back cleanly on blank or non-Error values", () => {
    assert.equal(formatCaughtError(new Error("Boom")), "Boom");
    assert.equal(
      formatCaughtError(new Error("   ")),
      "Request failed. Check the companion sidecar connection.",
    );
    assert.equal(
      formatCaughtError("plain string"),
      "Request failed. Check the companion sidecar connection.",
    );
  });

  it("normalizes explicit host platforms and falls back safely via userAgent", () => {
    assert.equal(normalizeHostPlatform("macos"), "macos");
    assert.equal(normalizeHostPlatform("linux"), "linux");
    assert.equal(normalizeHostPlatform("windows"), "windows");

    const origDesc = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    try {
      Object.defineProperty(globalThis, "navigator", {
        value: { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
        configurable: true,
        enumerable: true,
        writable: true,
      });
      assert.equal(normalizeHostPlatform("unknown"), "windows");

      Object.defineProperty(globalThis, "navigator", {
        value: { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)" },
        configurable: true,
        enumerable: true,
        writable: true,
      });
      assert.equal(normalizeHostPlatform(undefined), "macos");

      Object.defineProperty(globalThis, "navigator", {
        value: { userAgent: "Node.js/24" },
        configurable: true,
        enumerable: true,
        writable: true,
      });
      assert.equal(normalizeHostPlatform(null), "linux");
    } finally {
      if (origDesc) {
        Object.defineProperty(globalThis, "navigator", origDesc);
      }
    }
  });

  it("validates API keys rejecting blanks, placeholder key, whitespace, non-ASCII, and control chars", () => {
    assert.equal(validateApiKey(""), "Paste a Google AI Studio API key first.");
    assert.equal(validateApiKey("   "), "Paste a Google AI Studio API key first.");

    for (const candidate of [
      PLACEHOLDER_API_KEY,
      `  ${PLACEHOLDER_API_KEY}  `,
      PLACEHOLDER_API_KEY.toUpperCase(),
    ]) {
      assert.equal(
        validateApiKey(candidate),
        "Placeholder key cannot be saved. Paste a real Gemini API key.",
      );
    }

    assert.equal(
      validateApiKey("test bad key"),
      "API key must contain printable ASCII characters with no spaces.",
    );
    assert.equal(
      validateApiKey("test-key-\u2603"),
      "API key must contain printable ASCII characters with no spaces.",
    );
    assert.equal(
      validateApiKey("test-key\r\nnext"),
      "API key must contain printable ASCII characters with no spaces.",
    );

    assert.equal(validateApiKey("test-valid-key-1234"), null);
    assert.equal(validateApiKey("  test-valid-key-1234  "), null);

    // Ollama-specific validation messages
    assert.equal(validateApiKey("", "ollama"), "Paste an Ollama API key first.");
    assert.equal(validateApiKey("   ", "ollama"), "Paste an Ollama API key first.");
    assert.equal(
      validateApiKey(PLACEHOLDER_API_KEY, "ollama"),
      "Placeholder key cannot be saved. Paste a real Ollama API key.",
    );
    assert.equal(
      validateApiKey("ol bad key", "ollama"),
      "API key must contain printable ASCII characters with no spaces.",
    );
    assert.equal(validateApiKey("ol_valid_key_1234", "ollama"), null);

    assert.equal(validateApiKey("", "openrouter"), "Paste an OpenRouter API key first.");
    assert.equal(validateApiKey("   ", "openrouter"), "Paste an OpenRouter API key first.");
    assert.equal(
      validateApiKey(PLACEHOLDER_API_KEY, "openrouter"),
      "Placeholder key cannot be saved. Paste a real OpenRouter API key.",
    );
    assert.equal(
      validateApiKey("sk-or-v1 bad key", "openrouter"),
      "API key must contain printable ASCII characters with no spaces.",
    );
    assert.equal(validateApiKey("sk-or-v1-valid-token-1234", "openrouter"), null);
  });

  it("parses settings_ollama_balance.json, fails safe on malformed ollama_balance, and gates on api_key_configured", () => {
    const active = cloneJson(loadFixture("settings_snapshot_active.json")) as Record<string, unknown> & {
      config: { providers: { ollama: Record<string, unknown> } };
    };
    const balanceFixture = loadFixture("settings_ollama_balance.json");

    // When api_key_configured is false, ollama_balance is forced null even if present on wire
    assert.equal(
      parseSettingsSnapshot({ ...active, ollama_balance: balanceFixture })?.ollama_balance,
      null,
    );

    // When api_key_configured is true, parses USD + legacy fields and metadata cleanly
    active.config.providers.ollama.api_key_configured = true;
    active.config.providers.ollama.api_key_hint = "ol_t...5678";
    const parsed = parseSettingsSnapshot({ ...active, ollama_balance: balanceFixture });
    assert.deepEqual(parsed?.ollama_balance, {
      snapshot: {
        included: {
          balance_usd: 14.25,
          allowance_usd: 20,
          period_from: "2026-12-01T00:00:00Z",
          period_until: "2027-01-01T00:00:00Z",
        },
        purchased_balance_usd: 5.5,
        session: null,
        weekly: null,
        plan_tier: "pro",
      },
      fetched_at_ms: 1_747_299_990_000,
      next_allowed_poll_at_ms: 1_747_300_110_000,
      last_error: null,
      last_attempt_at_ms: 1_747_299_990_000,
      refreshing: false,
    });

    // Legacy session/weekly + refreshing + last_error parse cleanly
    const legacy = parseOllamaBalanceStatus({
      snapshot: {
        session: { remaining_percent: 120, resets_at: "2026-12-02T12:00:00Z" },
        weekly: { remaining_percent: -5 },
      },
      last_error: "Ollama Cloud rate limit exceeded (HTTP 429)",
      refreshing: true,
    });
    assert.deepEqual(legacy, {
      snapshot: {
        included: null,
        purchased_balance_usd: null,
        session: { remaining_percent: 100, resets_at: "2026-12-02T12:00:00Z" },
        weekly: { remaining_percent: 0, resets_at: null },
        plan_tier: null,
      },
      fetched_at_ms: null,
      next_allowed_poll_at_ms: 0,
      last_error: "Ollama Cloud rate limit exceeded (HTTP 429)",
      last_attempt_at_ms: null,
      refreshing: true,
    });

    // Malformed ollama_balance fails safe to null without invalidating SettingsSnapshot
    for (const bad of ["bad", 123, [], { snapshot: { included: { balance_usd: -1, allowance_usd: 10 } } }]) {
      const snap = parseSettingsSnapshot({ ...active, ollama_balance: bad });
      assert.ok(snap !== null, "malformed ollama_balance must not invalidate SettingsSnapshot");
      assert.equal(snap.ollama_balance, null);
    }

    // Malformed providers.ollama fails closed (returns null)
    const badOllama = cloneJson(active);
    badOllama.config.providers.ollama = "bad" as unknown as Record<string, unknown>;
    assert.equal(parseSettingsSnapshot(badOllama), null);
  });

  it("parses OpenRouter config (including serde-omitted api_key_hint and zdr_only), catalog, and key status", () => {
    // Curated catalog invariants
    assert.equal(CURATED_OPENROUTER_MODEL_CATALOG.length, 8);
    assert.equal(DEFAULT_ENABLED_OPENROUTER_MODELS.length, 6);
    assert.equal(DEFAULT_OPENROUTER_MODEL_PRESETS.length, 8);
    assert.deepEqual(
      CURATED_OPENROUTER_MODEL_CATALOG.filter((m) => m.defaultOn).map((m) => m.id),
      DEFAULT_ENABLED_OPENROUTER_MODELS,
    );

    // Omitted providers.openrouter defaults cleanly
    assert.deepEqual(parseRedactedOpenRouterConfig(undefined), DEFAULT_OPENROUTER_CONFIG);

    // Serde omission parity: unconfigured with zdr_only: true and api_key_hint OMITTED
    const zdrUnconfigured = parseRedactedOpenRouterConfig({
      base_url: "https://openrouter.ai/api/v1",
      api_key_configured: false,
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
      timeout_secs: 900,
      zdr_only: true,
    });
    assert.deepEqual(zdrUnconfigured, {
      base_url: "https://openrouter.ai/api/v1",
      api_key_configured: false,
      api_key_hint: null,
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
      timeout_secs: 900,
      zdr_only: true,
    });

    // Omitted zdr_only defaults to false
    const omittedZdr = parseRedactedOpenRouterConfig({
      base_url: "https://openrouter.ai/api/v1",
      api_key_configured: true,
      api_key_hint: "sk-o...abcd",
      enabled_models: ["anthropic/claude-opus-5.5"],
      timeout_secs: 900,
    });
    assert.equal(omittedZdr?.zdr_only, false);
    assert.equal(omittedZdr?.api_key_hint, "sk-o...abcd");

    // Invalid types fail closed
    assert.equal(
      parseRedactedOpenRouterConfig({
        base_url: "https://openrouter.ai/api/v1",
        api_key_configured: false,
        api_key_hint: 123,
        timeout_secs: 900,
      }),
      null,
    );
    assert.equal(
      parseRedactedOpenRouterConfig({
        base_url: "https://openrouter.ai/api/v1",
        api_key_configured: false,
        zdr_only: "true",
        timeout_secs: 900,
      }),
      null,
    );

    // Inline GetOpenRouterModelsResult parsing
    const catalogParsed = parseGetOpenRouterModelsResult({
      models: [
        {
          id: "anthropic/claude-opus-5.5",
          name: "Claude Opus 5.5",
          context_length: 1_000_000,
          max_output_tokens: 128_000,
          pricing: {
            prompt: 0.000004,
            completion: 0.00002,
            input_cache_read: 0.0000004,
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
          id: "openrouter/auto",
          name: "OpenRouter Auto",
          context_length: 2_000_000,
          pricing: {},
          supports_reasoning: true,
          supports_vision: true,
          supports_tools: true,
          supports_structured_outputs: true,
          coding_ready: false,
          coding_filter_reasons: ["dynamic_router", "unknown_future_reason"],
          zdr_supported: false,
          zdr_strict: false,
        },
      ],
      total_count: 449,
      coding_ready_count: 279,
      zdr_fetched: true,
      cached: false,
      fetched_at_ms: 1_765_000_000_000,
      curated_models: [],
    });
    assert.ok(catalogParsed !== null);
    assert.equal(catalogParsed.models.length, 2);
    assert.equal(catalogParsed.total_count, 449);
    assert.equal(catalogParsed.coding_ready_count, 279);
    assert.equal(catalogParsed.zdr_fetched, true);
    assert.equal(catalogParsed.zdr_error, null);
    assert.deepEqual(catalogParsed.models[1].coding_filter_reasons, ["dynamic_router"]);
    assert.equal(catalogParsed.models[1].pricing.prompt, null);
    assert.deepEqual(catalogParsed.curated_models, DEFAULT_OPENROUTER_MODEL_PRESETS);
    assert.ok(DEFAULT_OPENROUTER_MODEL_PRESETS.length >= 6);
    for (const preset of DEFAULT_OPENROUTER_MODEL_PRESETS) {
      assert.ok(preset.short_label && preset.short_label.length > 0);
      assert.equal(preset.display_name, `${preset.short_label} (OpenRouter)`);
    }

    // Inline GetOpenRouterKeyResult + SettingsSnapshot openrouter_key_status gating
    const keyStatusRaw = {
      label: "dev-key",
      limit_usd: 50,
      limit_remaining_usd: 35.5,
      limit_reset: "monthly",
      include_byok_in_limit: false,
      usage_usd: 14.5,
      usage_daily_usd: 1.25,
      usage_weekly_usd: 6.0,
      usage_monthly_usd: 14.5,
      byok_usage_usd: 2.0,
      byok_usage_daily_usd: 0.5,
      byok_usage_weekly_usd: 1.5,
      byok_usage_monthly_usd: 2.0,
      is_free_tier: false,
      fetched_at_ms: 1_765_000_000_000,
      next_allowed_poll_at_ms: 1_765_000_060_000,
    };
    const keySnap = parseOpenRouterKeyStatusSnapshot(keyStatusRaw);
    assert.ok(keySnap !== null);
    assert.equal(keySnap.limit_usd, 50);
    assert.equal(keySnap.limit_remaining_usd, 35.5);
    assert.equal(keySnap.limit_reset, "monthly");
    assert.equal(keySnap.free_model_daily_requests, null);

    const keyResult = parseGetOpenRouterKeyResult({
      configured: true,
      key_status: keyStatusRaw,
      stale: false,
    });
    assert.ok(keyResult !== null);
    assert.equal(keyResult.configured, true);
    assert.equal(keyResult.stale, false);
    assert.deepEqual(keyResult.key_status, keySnap);

    // Gated on api_key_configured inside parseSettingsSnapshot
    const active = cloneJson(loadFixture("settings_snapshot_active.json")) as Record<string, unknown> & {
      config: { providers: Record<string, unknown> };
    };
    assert.equal(
      parseSettingsSnapshot({ ...active, openrouter_key_status: keyStatusRaw })?.openrouter_key_status,
      null,
    );
    active.config.providers.openrouter = {
      base_url: "https://openrouter.ai/api/v1",
      api_key_configured: true,
      api_key_hint: "sk-o...9999",
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
      timeout_secs: 900,
      zdr_only: true,
    };
    const parsedConfigured = parseSettingsSnapshot({ ...active, openrouter_key_status: keyStatusRaw });
    assert.deepEqual(parsedConfigured?.openrouter_key_status, keySnap);
    assert.equal(parsedConfigured?.config.providers.openrouter.zdr_only, true);
  });

  it("parses session_usage.json, reopen_with_companion.json, openrouter_models_zdr_outage.json, and openrouter_key_error.json", () => {
    const active = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
    const sessionRaw = loadFixture("session_usage.json");
    const withSession = parseSettingsSnapshot({ ...active, session_usage: sessionRaw });
    assert.ok(withSession !== null);
    assert.ok(withSession.session_usage != null);
    assert.equal(withSession.session_usage.scope?.conversation_id, "conv-session-usage-001");
    assert.equal(withSession.session_usage.scope?.conversation_count, 3);
    assert.equal(withSession.session_usage.totals.requests, 4);
    assert.equal(withSession.session_usage.totals.input, 12_000);
    assert.equal(withSession.session_usage.totals.cached, 6_000);
    assert.equal(withSession.session_usage.totals.output, 2_400);
    assert.equal(withSession.session_usage.by_model.length, 2);
    assert.equal(withSession.session_usage.by_model[0].subagent?.requests, 1);
    assert.equal(withSession.session_usage.generated_at_utc, "2026-05-15T12:00:00Z");

    const reopenRaw = loadFixture("reopen_with_companion.json");
    const reopenParsed = parseSettingsSnapshot(reopenRaw);
    assert.ok(reopenParsed !== null);
    assert.equal(reopenParsed.platform, "windows");
    assert.equal(reopenParsed.reopen_pending, true);
    assert.equal(reopenParsed.launcher_integration?.hybrid_active, false);

    const outageRaw = loadFixture("openrouter_models_zdr_outage.json");
    const outageParsed = parseGetOpenRouterModelsResult(outageRaw);
    assert.ok(outageParsed !== null);
    assert.equal(outageParsed.zdr_fetched, false);
    assert.equal(outageParsed.zdr_error, "OpenRouter ZDR endpoints request failed: HTTP 503");
    assert.equal(outageParsed.models.length, 2);
    assert.deepEqual(outageParsed.curated_models, DEFAULT_OPENROUTER_MODEL_PRESETS);

    const keyErrRaw = loadFixture("openrouter_key_error.json");
    const keyErrParsed = parseGetOpenRouterKeyResult(keyErrRaw);
    assert.ok(keyErrParsed !== null);
    assert.equal(keyErrParsed.configured, true);
    assert.equal(keyErrParsed.stale, true);
    assert.equal(keyErrParsed.key_status?.label, "dev-coding-key");
    assert.equal(keyErrParsed.last_error, "OpenRouter key poll rate-limited (HTTP 429)");
  });
});

describe("cache_write / cache_write_tokens decoder coverage", () => {
  it("preserves non-zero cache_write_tokens through settings stats and session usage", () => {
    const activeBase = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
    const sample = cloneJson(activeBase) as {
      stats: { usage: Record<string, unknown>; recent_calls: Array<Record<string, unknown>>; by_model: Array<Record<string, unknown>> };
    };
    sample.stats.usage.cache_write_tokens = 11_966_000;
    sample.stats.recent_calls[0].cache_write_tokens = 5_983;
    sample.stats.by_model[0].cache_write_tokens = 7_000;
    sample.stats.by_model[0].subagent = {
      requests: 1,
      input_tokens: 12_006_000,
      cached_tokens: 5_966_000,
      cache_write_tokens: 6_000_000,
      output_tokens: 198_000,
      reasoning_tokens: 40_000,
    };
    const parsed = parseSettingsSnapshot(sample);
    assert.ok(parsed?.stats);
    assert.equal(parsed.stats.usage.cache_write_tokens, 11_966_000);
    assert.equal(parsed.stats.recent_calls[0].cache_write_tokens, 5_983);
    assert.equal(parsed.stats.by_model[0].cache_write_tokens, 7_000);
    assert.equal(parsed.stats.by_model[0].subagent?.cache_write_tokens, 6_000_000);
    const session = parseSessionUsage({
      scope: { conversation_id: "conv-cw", root_conversation_id: "conv-cw", is_subagent: false, conversation_count: 1, since_utc: null },
      totals: { requests: 2, input: 24_012_000, cached: 11_966_000, cache_write: 11_966_000, output: 396_000, reasoning: 80_000, cache_hit_ratio: 0.4983 },
      by_model: [{
        provider: "opencode-go", source: "proxy", model: "ocgo-claude-haiku-5-5", requests: 2,
        input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000,
        output_tokens: 396_000, reasoning_tokens: 80_000, total_latency_ms: 200,
        subagent: { requests: 1, input_tokens: 12_006_000, cached_tokens: 5_966_000, cache_write_tokens: 6_000_000, output_tokens: 198_000, reasoning_tokens: 40_000 },
      }],
      generated_at_utc: "2026-05-15T10:00:00Z",
      last_persisted_at_utc: "2026-05-15T10:00:00Z",
    });
    assert.ok(session !== null);
    assert.equal(session.totals.cache_write, 11_966_000);
    assert.equal(session.by_model[0].cache_write_tokens, 11_966_000);
    assert.equal(session.by_model[0].subagent?.cache_write_tokens, 6_000_000);
  });

  it("preserves non-zero cache_write_tokens through usage summary decoders", () => {
    const usageBase = loadFixture("usage_summary_7d.json") as Record<string, unknown>;
    const sample = cloneJson(usageBase) as {
      totals: Record<string, unknown>;
      buckets: Array<Record<string, unknown>>;
      by_model: Array<Record<string, unknown>>;
      by_provider: Array<Record<string, unknown>>;
      by_project: Array<Record<string, unknown>>;
      by_project_models: Array<Record<string, unknown>>;
    };
    sample.totals.cache_write_tokens = 11_966_000;
    sample.buckets[6].cache_write_tokens = 11_966_000;
    sample.by_model[0].cache_write_tokens = 5_000;
    sample.by_provider[0].cache_write_tokens = 7_000;
    sample.by_project[0].cache_write_tokens = 9_000;
    sample.by_project_models[0].cache_write_tokens = 3_000;
    const parsed = parseUsageSummary(sample);
    assert.ok(parsed !== null);
    assert.equal(parsed.totals.cache_write_tokens, 11_966_000);
    assert.equal(parsed.buckets[6].cache_write_tokens, 11_966_000);
    assert.equal(parsed.by_model[0].cache_write_tokens, 5_000);
    assert.equal(parsed.by_provider[0].cache_write_tokens, 7_000);
    assert.equal(parsed.by_project[0].cache_write_tokens, 9_000);
    assert.equal(parsed.by_project_models[0].cache_write_tokens, 3_000);
  });

  it("omits cache_write fields when absent and preserves explicit zero", () => {
    const activeBase = loadFixture("settings_snapshot_active.json") as Record<string, unknown>;
    const parsedAbsent = parseSettingsSnapshot(activeBase);
    assert.ok(parsedAbsent?.stats);
    assert.equal(parsedAbsent.stats.usage.cache_write_tokens, undefined);
    const zeroed = cloneJson(activeBase) as { stats: { usage: Record<string, unknown> } };
    zeroed.stats.usage.cache_write_tokens = 0;
    assert.equal(parseSettingsSnapshot(zeroed)?.stats?.usage.cache_write_tokens, 0);
    const usageBase = loadFixture("usage_summary_7d.json") as Record<string, unknown>;
    const legacy = parseUsageSummary(usageBase);
    assert.ok(legacy !== null);
    assert.equal(legacy.totals.cache_write_tokens, undefined);
    const zeroUsage = cloneJson(usageBase) as { totals: Record<string, unknown> };
    zeroUsage.totals.cache_write_tokens = 0;
    assert.equal(parseUsageSummary(zeroUsage)?.totals.cache_write_tokens, 0);
    const sessionAbsent = parseSessionUsage({
      totals: { requests: 1, input: 100, cached: 0, output: 10, reasoning: 0, cache_hit_ratio: 0 },
      by_model: [],
      generated_at_utc: "2026-05-15T10:00:00Z",
    });
    assert.ok(sessionAbsent !== null);
    assert.equal(sessionAbsent.totals.cache_write, undefined);
  });
});
