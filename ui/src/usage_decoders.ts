import {
  asBoolean,
  asFiniteNumber,
  asOptionalNonNegativeNumber,
  asString,
  isRecord,
  lenientOptionalNumber,
  lenientOptionalString,
} from "./decoder_primitives.ts";
import type {
  ModelSessionStats,
  SessionUsage,
  SessionUsageScope,
  SubagentModelStats,
  UsageBreakdownRow,
  UsageBucket,
  UsageProjectModelRow,
  UsageSummary,
} from "./types.ts";

function parseSubagentModelStats(raw: unknown): SubagentModelStats | null {
  if (!isRecord(raw)) return null;
  const requests = asFiniteNumber(raw.requests);
  const inputTokens = asFiniteNumber(raw.input_tokens);
  const cachedTokens = asFiniteNumber(raw.cached_tokens);
  const cacheWriteTokens = asOptionalNonNegativeNumber(raw.cache_write_tokens) ?? undefined;
  const outputTokens = asFiniteNumber(raw.output_tokens);
  const reasoningTokens = asFiniteNumber(raw.reasoning_tokens) ?? 0;

  if (
    requests === null ||
    requests <= 0 ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    requests,
    input_tokens: Math.max(0, inputTokens),
    cached_tokens: Math.max(0, cachedTokens),
    ...(cacheWriteTokens !== undefined ? { cache_write_tokens: cacheWriteTokens } : {}),
    output_tokens: Math.max(0, outputTokens),
    reasoning_tokens: Math.max(0, reasoningTokens),
  };
}

export function parseByModel(raw: unknown): ModelSessionStats[] {
  if (!Array.isArray(raw)) return [];
  const rows: ModelSessionStats[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const provider = asString(item.provider);
    const source = asString(item.source);
    const model = asString(item.model);
    const requests = asFiniteNumber(item.requests);
    const inputTokens = asFiniteNumber(item.input_tokens);
    const cachedTokens = asFiniteNumber(item.cached_tokens);
    const cacheWriteTokens = asOptionalNonNegativeNumber(item.cache_write_tokens);
    const outputTokens = asFiniteNumber(item.output_tokens);
    const reasoningTokens = asFiniteNumber(item.reasoning_tokens) ?? 0;
    const totalLatencyMs = asFiniteNumber(item.total_latency_ms) ?? 0;

    if (
      provider === null ||
      source === null ||
      model === null ||
      requests === null ||
      inputTokens === null ||
      cachedTokens === null ||
      outputTokens === null
    ) {
      continue;
    }
    rows.push({
      provider,
      source,
      model,
      model_display_name: lenientOptionalString(item.model_display_name),
      requests,
      input_tokens: inputTokens,
      cached_tokens: cachedTokens,
      ...(cacheWriteTokens !== null ? { cache_write_tokens: cacheWriteTokens } : {}),
      output_tokens: outputTokens,
      reasoning_tokens: reasoningTokens,
      total_latency_ms: totalLatencyMs,
      subagent: parseSubagentModelStats(item.subagent),
    });
  }
  return rows;
}

export function parseSessionUsage(raw: unknown): SessionUsage | null {
  if (!isRecord(raw) || !isRecord(raw.totals) || !Array.isArray(raw.by_model)) return null;
  const t = raw.totals;
  const requests = asFiniteNumber(t.requests);
  const input = asFiniteNumber(t.input);
  const cached = asFiniteNumber(t.cached);
  const cacheWrite = asOptionalNonNegativeNumber(t.cache_write) ?? undefined;
  const output = asFiniteNumber(t.output);
  const reasoning = asFiniteNumber(t.reasoning);
  const cacheHitRatio = asFiniteNumber(t.cache_hit_ratio);
  if (
    requests === null ||
    input === null ||
    cached === null ||
    output === null ||
    reasoning === null ||
    cacheHitRatio === null
  ) {
    return null;
  }

  let scope: SessionUsageScope | null = null;
  if (isRecord(raw.scope)) {
    const conversationId = asString(raw.scope.conversation_id);
    if (conversationId !== null) {
      scope = {
        conversation_id: conversationId,
        root_conversation_id: asString(raw.scope.root_conversation_id) ?? conversationId,
        is_subagent: asBoolean(raw.scope.is_subagent) ?? false,
        conversation_count: asFiniteNumber(raw.scope.conversation_count) ?? 0,
        since_utc: lenientOptionalString(raw.scope.since_utc),
      };
    }
  }

  return {
    scope,
    totals: {
      requests,
      input,
      cached,
      ...(cacheWrite !== undefined ? { cache_write: cacheWrite } : {}),
      output,
      reasoning,
      cache_hit_ratio: cacheHitRatio,
    },
    by_model: parseByModel(raw.by_model),
    generated_at_utc: asString(raw.generated_at_utc) ?? "",
    last_persisted_at_utc: lenientOptionalString(raw.last_persisted_at_utc),
  };
}

export function parseUsageBucket(raw: unknown): UsageBucket | null {
  if (!isRecord(raw)) return null;
  const label = asString(raw.label);
  const requests = asFiniteNumber(raw.requests);
  const inputTokens = asFiniteNumber(raw.input_tokens);
  const cachedTokens = asFiniteNumber(raw.cached_tokens);
  const cacheWriteTokens = asOptionalNonNegativeNumber(raw.cache_write_tokens) ?? undefined;
  const outputTokens = asFiniteNumber(raw.output_tokens);
  const reasoningTokens = asFiniteNumber(raw.reasoning_tokens) ?? 0;

  if (
    label === null ||
    requests === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    label,
    requests,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    ...(cacheWriteTokens !== undefined ? { cache_write_tokens: cacheWriteTokens } : {}),
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
  };
}

export function parseUsageBreakdownRow(raw: unknown): UsageBreakdownRow | null {
  if (!isRecord(raw)) return null;
  const key = asString(raw.key);
  const provider = asString(raw.provider);
  const requests = asFiniteNumber(raw.requests);
  const inputTokens = asFiniteNumber(raw.input_tokens);
  const cachedTokens = asFiniteNumber(raw.cached_tokens);
  const cacheWriteTokens = asOptionalNonNegativeNumber(raw.cache_write_tokens) ?? undefined;
  const outputTokens = asFiniteNumber(raw.output_tokens);
  const reasoningTokens = asFiniteNumber(raw.reasoning_tokens) ?? 0;
  const avgLatencyMs = asFiniteNumber(raw.avg_latency_ms) ?? 0;

  if (
    key === null ||
    provider === null ||
    requests === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    key,
    provider,
    source: lenientOptionalString(raw.source),
    model_display_name: lenientOptionalString(raw.model_display_name),
    project_display_name: lenientOptionalString(raw.project_display_name),
    model_count: lenientOptionalNumber(raw.model_count),
    requests,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    ...(cacheWriteTokens !== undefined ? { cache_write_tokens: cacheWriteTokens } : {}),
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
    avg_latency_ms: avgLatencyMs,
  };
}

export function parseUsageProjectModelRow(raw: unknown): UsageProjectModelRow | null {
  if (!isRecord(raw)) return null;
  const project = asString(raw.project);
  const provider = asString(raw.provider);
  const source = asString(raw.source);
  const model = asString(raw.model);
  const inputTokens = asFiniteNumber(raw.input_tokens);
  const cachedTokens = asFiniteNumber(raw.cached_tokens);
  const cacheWriteTokens = asOptionalNonNegativeNumber(raw.cache_write_tokens) ?? undefined;
  const outputTokens = asFiniteNumber(raw.output_tokens);
  const reasoningTokens = asFiniteNumber(raw.reasoning_tokens) ?? 0;

  if (
    project === null ||
    provider === null ||
    source === null ||
    model === null ||
    inputTokens === null ||
    cachedTokens === null ||
    outputTokens === null
  ) {
    return null;
  }

  return {
    project,
    provider,
    source,
    model,
    input_tokens: inputTokens,
    cached_tokens: cachedTokens,
    ...(cacheWriteTokens !== undefined ? { cache_write_tokens: cacheWriteTokens } : {}),
    output_tokens: outputTokens,
    reasoning_tokens: reasoningTokens,
  };
}

export function parseUsageSummary(raw: unknown): UsageSummary | null {
  if (!isRecord(raw)) return null;
  const rangeRaw = raw.range;
  if (rangeRaw !== "1d" && rangeRaw !== "7d" && rangeRaw !== "30d") {
    return null;
  }
  const sinceUtc = asString(raw.since_utc);
  const totals = parseUsageBucket(raw.totals);
  if (sinceUtc === null || !totals) return null;

  const buckets: UsageBucket[] = [];
  if (Array.isArray(raw.buckets)) {
    for (const item of raw.buckets) {
      const b = parseUsageBucket(item);
      if (b) buckets.push(b);
    }
  }

  const byModel: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_model)) {
    for (const item of raw.by_model) {
      const r = parseUsageBreakdownRow(item);
      if (r) byModel.push(r);
    }
  }

  const byProvider: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_provider)) {
    for (const item of raw.by_provider) {
      const r = parseUsageBreakdownRow(item);
      if (r) byProvider.push(r);
    }
  }

  const byProject: UsageBreakdownRow[] = [];
  if (Array.isArray(raw.by_project)) {
    for (const item of raw.by_project) {
      const r = parseUsageBreakdownRow(item);
      if (r) byProject.push(r);
    }
  }

  const byProjectModels: UsageProjectModelRow[] = [];
  if (Array.isArray(raw.by_project_models)) {
    for (const item of raw.by_project_models) {
      const r = parseUsageProjectModelRow(item);
      if (r) byProjectModels.push(r);
    }
  }

  return {
    range: rangeRaw,
    since_utc: sinceUtc,
    totals,
    buckets,
    by_model: byModel,
    by_provider: byProvider,
    by_project: byProject,
    by_project_models: byProjectModels,
  };
}
