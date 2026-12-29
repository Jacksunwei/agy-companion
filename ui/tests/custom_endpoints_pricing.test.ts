import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import {
  estimateSessionSummary,
  estimateUsageSummaryCosts,
  formatModelLabel,
  formatProviderBadge,
  formatProviderFullName,
  getModelContextWindow,
  getModelListPrice,
  resetLiveCustomEndpointsMeta,
  setLiveCustomEndpointsMeta,
  unwrapRoutingSlug,
} from "../src/pricing.ts";
import type { RedactedCustomEndpointConfig, UsageSummary } from "../src/types.ts";

function makeEndpoint(
  overrides: Partial<RedactedCustomEndpointConfig> = {},
): RedactedCustomEndpointConfig {
  return {
    id: "deepseek",
    name: "DeepSeek",
    base_url: "https://api.deepseek.com/v1",
    enabled: true,
    enabled_models: ["deepseek-chat", "deepseek-reasoner"],
    manual_models: [],
    timeout_secs: 600,
    api_key_configured: true,
    api_key_hint: "sk-...9a2f",
    ...overrides,
  };
}

describe("custom endpoints pricing.ts slug decoding & attribution", () => {
  afterEach(() => {
    resetLiveCustomEndpointsMeta();
  });

  it("unwrapRoutingSlug decodes custom--<eid>--<escaped>[~e<effort>] bijectively while preserving case and ':'", () => {
    assert.deepEqual(unwrapRoutingSlug("custom--deepseek--deepseek-reasoner"), {
      providerFromSlug: "custom:deepseek",
      upstream: "deepseek-reasoner",
    });

    assert.deepEqual(
      unwrapRoutingSlug("companion/custom--my-vllm--meta-llama~sLlama-3.3-70B~c70b~ehigh"),
      {
        providerFromSlug: "custom:my-vllm",
        upstream: "meta-llama/Llama-3.3-70B:70b",
      },
    );

    assert.deepEqual(
      unwrapRoutingSlug("gemini-api://custom--gw--my--model~0v2~emedium"),
      {
        providerFromSlug: "custom:gw",
        upstream: "my--model~v2",
      },
    );

    // Invalid endpoint ID containing '--' or invalid escape fails closed
    assert.deepEqual(unwrapRoutingSlug("custom--a--b--c"), {
      providerFromSlug: "custom:a",
      upstream: "b--c",
    });
    assert.equal(unwrapRoutingSlug("custom--bad_id--model").providerFromSlug, null);
    assert.equal(unwrapRoutingSlug("custom----model").providerFromSlug, null);
    assert.equal(unwrapRoutingSlug("custom--gw--model~ebogus").providerFromSlug, null);
  });

  it("formatModelLabel resolves manual_models display_name and strips dynamic (<endpointName>) picker suffixes", () => {
    setLiveCustomEndpointsMeta([
      makeEndpoint({
        id: "deepseek",
        name: "DeepSeek",
      }),
      makeEndpoint({
        id: "local",
        name: "Local Gateway",
        base_url: "http://127.0.0.1:20128/v1",
        api_key_configured: false,
        api_key_hint: null,
        manual_models: [
          { id: "Anna_max", display_name: "Anna Max" },
          { id: "meta-llama/Llama-3.3-70B:70b" },
        ],
      }),
    ]);

    assert.equal(
      formatModelLabel(
        "custom--deepseek--deepseek-reasoner",
        [],
        "deepseek-reasoner (DeepSeek)",
      ),
      "deepseek-reasoner",
    );
    assert.equal(
      formatModelLabel("custom--local--Anna_max", [], "Anna Max (Local Gateway)"),
      "Anna Max",
    );
    assert.equal(
      formatModelLabel("custom--local--Anna_max", [], null),
      "Anna Max",
    );
    assert.equal(
      formatModelLabel("Anna_max", [], null, "custom:local"),
      "Anna Max",
    );
    assert.equal(
      formatModelLabel(
        "custom--local--meta-llama~sLlama-3.3-70B~c70b~ehigh",
        [],
        null,
      ),
      "meta-llama/Llama-3.3-70B:70b",
    );
    assert.equal(
      formatModelLabel("custom--local--Anna_max", [], " (Local Gateway)"),
      "Anna Max",
    );
    assert.equal(
      formatModelLabel("custom--deepseek--deepseek-chat", [], " (DeepSeek)"),
      "deepseek-chat",
    );
    for (const effort of ["Off", "Low", "Medium", "High", "XHigh", "Max"]) {
      assert.equal(
        formatModelLabel(
          "deepseek-flash",
          [],
          `DeepSeek-V4.1-Flash (DeepSeek) (${effort})`,
          "custom:deepseek",
        ),
        "DeepSeek-V4.1-Flash",
      );
      assert.equal(
        formatModelLabel(
          "my-model",
          [],
          `MyModel (Local Gateway) (${effort})`,
          "custom:local",
        ),
        "MyModel",
      );
    }
  });

  it("formatProviderBadge and formatProviderFullName resolve custom:<id> via live metadata with Custom fallback", () => {
    assert.equal(formatProviderBadge("custom:deepseek", "proxy"), "Custom");
    assert.equal(formatProviderFullName("custom:deepseek", "proxy"), "Custom");
    assert.equal(formatProviderBadge("custom", "proxy"), "Custom");
    assert.equal(formatProviderFullName("custom", "proxy"), "Custom");

    setLiveCustomEndpointsMeta([
      makeEndpoint({ id: "deepseek", name: "DeepSeek" }),
      makeEndpoint({ id: "my-vllm", name: "My vLLM" }),
    ]);

    assert.equal(formatProviderBadge("custom:deepseek", "proxy"), "DeepSeek");
    assert.equal(formatProviderFullName("custom:deepseek", "proxy"), "DeepSeek");
    assert.equal(formatProviderBadge("custom:my-vllm", "proxy"), "My vLLM");
    assert.equal(formatProviderFullName("custom:my-vllm", "proxy"), "My vLLM");
    assert.equal(formatProviderBadge("custom:unknown", "proxy"), "Custom");
    assert.equal(formatProviderFullName("custom:unknown", "proxy"), "Custom");
  });

  it("getModelListPrice stays safe for custom-- slugs and handles custom--gw--my--model--v2~c128~ehigh and custom:<eid>", () => {
    assert.equal(getModelListPrice("custom--local--Anna_max"), null);
    assert.equal(getModelListPrice("claude-opus-5-5", "custom:gw"), null);
    assert.equal(getModelListPrice("custom--gw--claude-opus-5-5"), null);
    assert.equal(getModelListPrice("gemini-4-neon", "custom:gw"), null);
    assert.equal(getModelListPrice("deepseek/deepseek-v4.1-flash", "custom:gw"), null);

    setLiveCustomEndpointsMeta([makeEndpoint({ id: "gw", name: "My Gateway" })]);
    const slug = "custom--gw--my--model--v2~c128~ehigh";
    assert.deepEqual(unwrapRoutingSlug(slug), {
      providerFromSlug: "custom:gw",
      upstream: "my--model--v2:128",
    });
    assert.equal(formatModelLabel(slug, [], "my--model--v2:128 (My Gateway)"), "my--model--v2:128");
    assert.equal(formatModelLabel(slug, [], null), "my--model--v2:128");
    assert.equal(formatModelLabel("my--model--v2:128", [], null, "custom:gw"), "my--model--v2:128");
    assert.equal(formatProviderBadge("custom:gw", "proxy"), "My Gateway");
    assert.equal(formatProviderFullName("custom:gw", "proxy"), "My Gateway");
    assert.equal(getModelListPrice(slug, "custom:gw"), null);
    assert.equal(getModelContextWindow(slug, "custom:gw"), 1_000_000);

    const sessionCost = estimateSessionSummary([
      {
        provider: "custom:gw",
        source: "proxy",
        model: "my--model--v2:128",
        model_display_name: "my--model--v2:128 (My Gateway)",
        requests: 1,
        input_tokens: 100,
        cached_tokens: 20,
        output_tokens: 50,
        reasoning_tokens: 10,
        total_latency_ms: 42,
      },
    ]);
    assert.equal(sessionCost.hasPricedModels, false);
    assert.equal(sessionCost.byModelKey.get("custom:gw:proxy:my--model--v2:128"), null);

    const usageSummary: UsageSummary = {
      range: "7d",
      since_utc: "2026-12-22T00:00:00Z",
      totals: {
        label: "Total",
        requests: 1,
        input_tokens: 100,
        cached_tokens: 20,
        output_tokens: 50,
        reasoning_tokens: 10,
      },
      buckets: [],
      by_provider: [
        {
          key: "custom:gw",
          provider: "custom:gw",
          source: "proxy",
          model_count: 1,
          avg_latency_ms: 42,
          requests: 1,
          input_tokens: 100,
          cached_tokens: 20,
          output_tokens: 50,
          reasoning_tokens: 10,
        },
      ],
      by_model: [
        {
          key: "my--model--v2:128",
          provider: "custom:gw",
          source: "proxy",
          model_count: 1,
          avg_latency_ms: 42,
          requests: 1,
          input_tokens: 100,
          cached_tokens: 20,
          output_tokens: 50,
          reasoning_tokens: 10,
        },
      ],
      by_project: [],
      by_project_models: [],
    };
    const usageCost = estimateUsageSummaryCosts(usageSummary);
    assert.equal(usageCost.hasPricedModels, false);
    assert.equal(usageCost.byProviderKey.get("custom:gw"), null);
  });
});
