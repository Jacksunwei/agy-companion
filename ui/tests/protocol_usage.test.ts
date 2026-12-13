import assert from "node:assert/strict";
import fs from "node:fs";
import { describe, it } from "node:test";
import { parseSettingsSnapshot } from "../src/decoders.ts";
import { parseSessionUsage, parseUsageSummary } from "../src/usage_decoders.ts";

function loadFixture(name: string): unknown {
  const url = new URL(`./fixtures/${name}`, import.meta.url);
  return JSON.parse(fs.readFileSync(url, "utf8")) as unknown;
}

function cloneJson<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

const usageBase = loadFixture("usage_summary_7d.json") as Record<string, unknown>;

describe("usage & session protocol decoders", () => {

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

  it("parses session_usage.json inside a settings snapshot", () => {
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
  });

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
        provider: "opencode-go", source: "proxy", model: "claude-haiku-5-5", requests: 2,
        input_tokens: 24_012_000, cached_tokens: 11_966_000, cache_write_tokens: 11_966_000,
        output_tokens: 396_000, reasoning_tokens: 80_000, total_latency_ms: 200,
        subagent: { requests: 1, input_tokens: 12_006_000, cached_tokens: 5_966_000, cache_write_tokens: 6_000_000, output_tokens: 198_000, reasoning_tokens: 40_000 },
      }],
      generated_at_utc: "2026-05-15T10:00:00Z",
      last_persisted_at_utc: "2026-05-15T10:00:00Z",
    });
    assert.ok(session !== null);
    assert.equal(session.totals.cache_write, 11_966_000);
    assert.equal(session.by_model[0].model, "claude-haiku-5-5");
    assert.equal(session.by_model[0].cache_write_tokens, 11_966_000);
    assert.equal(session.by_model[0].subagent?.cache_write_tokens, 6_000_000);
  });

  it("preserves non-zero cache_write_tokens through usage summary decoders", () => {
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
