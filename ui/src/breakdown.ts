import { canonicalizeDisplayModelId } from "./placeholder_models.ts";
import type { ModelSessionStats, SubagentModelStats, UsageBreakdownRow } from "./types.ts";

export type BreakdownSortBy = "usd" | "tok";
export type BreakdownScaleMode = "max" | "share";

export interface BreakdownRowInput<T> {
  row: T;
  costUsd: number | null;
  inputTokens: number;
  outputTokens: number;
  requests: number;
  tieBreakKeys: ReadonlyArray<string>;
}

export interface RankBreakdownOptions {
  sortBy: BreakdownSortBy;
  scale: BreakdownScaleMode;
}

export interface RankedBreakdownItem<T> {
  row: T;
  costUsd: number | null;
  totalTokens: number;
  requests: number;
  barPct: number;
  usesCostScale: boolean;
}

export function safeNonNeg(n: number): number {
  return Number.isFinite(n) && n > 0 ? n : 0;
}

export function safeNonNegSum(a: number, b: number): number {
  const sum = safeNonNeg(a) + safeNonNeg(b);
  return Number.isFinite(sum) ? sum : Number.MAX_VALUE;
}

export function safeNullableCost(c: number | null | undefined): number | null {
  if (c === null || c === undefined || !Number.isFinite(c)) return null;
  return c > 0 ? c : 0;
}

function compareDesc(a: number, b: number): number {
  if (a > b) return -1;
  if (a < b) return 1;
  return 0;
}

function compareCodeUnit(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

interface NormalizedRow<T> {
  row: T;
  costUsd: number | null;
  totalTokens: number;
  requests: number;
  tieBreakKeys: ReadonlyArray<string>;
}

export function rankBreakdownRows<T>(
  inputs: ReadonlyArray<BreakdownRowInput<T>>,
  options: RankBreakdownOptions,
): RankedBreakdownItem<T>[] {
  if (inputs.length === 0) return [];

  let hasPricedRows = false;
  let maxCost = 0;
  let totalCost = 0;
  let maxTok = 0;
  let totalTokSum = 0;

  const normalized: NormalizedRow<T>[] = inputs.map((input) => {
    const costUsd = safeNullableCost(input.costUsd);
    const totalTokens = safeNonNegSum(input.inputTokens, input.outputTokens);
    const requests = safeNonNeg(input.requests);

    if (costUsd !== null) {
      hasPricedRows = true;
      if (costUsd > maxCost) maxCost = costUsd;
      totalCost = safeNonNegSum(totalCost, costUsd);
    }
    if (totalTokens > maxTok) maxTok = totalTokens;
    totalTokSum = safeNonNegSum(totalTokSum, totalTokens);

    return {
      row: input.row,
      costUsd,
      totalTokens,
      requests,
      tieBreakKeys: input.tieBreakKeys,
    };
  });

  normalized.sort((a, b) => {
    if (options.sortBy === "usd") {
      const aPriced = a.costUsd !== null;
      const bPriced = b.costUsd !== null;
      if (aPriced !== bPriced) return aPriced ? -1 : 1;
      if (aPriced && bPriced) {
        const costCmp = compareDesc(a.costUsd!, b.costUsd!);
        if (costCmp !== 0) return costCmp;
      }
    }

    const tokCmp = compareDesc(a.totalTokens, b.totalTokens);
    if (tokCmp !== 0) return tokCmp;

    const reqCmp = compareDesc(a.requests, b.requests);
    if (reqCmp !== 0) return reqCmp;

    const len = Math.max(a.tieBreakKeys.length, b.tieBreakKeys.length);
    for (let i = 0; i < len; i += 1) {
      const cmp = compareCodeUnit(a.tieBreakKeys[i] ?? "", b.tieBreakKeys[i] ?? "");
      if (cmp !== 0) return cmp;
    }
    return 0;
  });

  const usesCostScale = options.sortBy === "usd" && hasPricedRows;

  return normalized.map((item) => {
    let rawPct = 0;
    if (usesCostScale) {
      if (item.costUsd !== null) {
        const denom = options.scale === "max" ? maxCost : totalCost;
        rawPct = denom > 0 ? Math.round((item.costUsd / denom) * 100) : 0;
      } else {
        rawPct = 0;
      }
    } else {
      const denom = options.scale === "max" ? maxTok : totalTokSum;
      rawPct = denom > 0 ? Math.round((item.totalTokens / denom) * 100) : 0;
    }

    const barPct = Number.isFinite(rawPct) ? Math.max(0, Math.min(100, rawPct)) : 0;

    return {
      row: item.row,
      costUsd: item.costUsd,
      totalTokens: item.totalTokens,
      requests: item.requests,
      barPct,
      usesCostScale,
    };
  });
}

export interface MergedSessionModelRow {
  row: ModelSessionStats;
  costUsd: number | null;
}

export interface MergedUsageModelRow {
  row: UsageBreakdownRow;
  costUsd: number | null;
}

function mergeCost(a: number | null, b: number | null): number | null {
  const sa = safeNullableCost(a);
  const sb = safeNullableCost(b);
  if (sa === null && sb === null) return null;
  return (sa ?? 0) + (sb ?? 0);
}

function mergeCacheWrite(a: number | undefined, b: number | undefined): number | undefined {
  if (a === undefined && b === undefined) return undefined;
  return safeNonNegSum(a ?? 0, b ?? 0);
}

function mergeSubagentStats(
  a: SubagentModelStats | null | undefined,
  b: SubagentModelStats | null | undefined,
): SubagentModelStats | null | undefined {
  if (!a) return b;
  if (!b) return a;
  const cacheWrite = mergeCacheWrite(a.cache_write_tokens, b.cache_write_tokens);
  return {
    requests: safeNonNegSum(a.requests, b.requests),
    input_tokens: safeNonNegSum(a.input_tokens, b.input_tokens),
    cached_tokens: safeNonNegSum(a.cached_tokens, b.cached_tokens),
    ...(cacheWrite !== undefined ? { cache_write_tokens: cacheWrite } : {}),
    output_tokens: safeNonNegSum(a.output_tokens, b.output_tokens),
    reasoning_tokens: safeNonNegSum(a.reasoning_tokens, b.reasoning_tokens),
  };
}

/** Merges concrete rolling-alias snapshot rows (e.g. `deepseek/deepseek-v4.1-flash` +
 * `deepseek/deepseek-v4.1-flash-1214`) per `(provider, source, canonicalModel)` after computing
 * per-snapshot USD cost so Monitor's Overall usage shows one row per logical model per provider. */
export function mergeSessionModelRows(
  rows: ReadonlyArray<ModelSessionStats>,
  costForRow: (row: ModelSessionStats) => number | null,
): MergedSessionModelRow[] {
  const byKey = new Map<string, MergedSessionModelRow>();
  for (const row of rows) {
    const canonicalModel = canonicalizeDisplayModelId(row.model, row.provider);
    const key = `${row.provider}\0${row.source}\0${canonicalModel}`;
    const rowCost = safeNullableCost(costForRow(row));
    const existing = byKey.get(key);
    if (!existing) {
      byKey.set(key, {
        row: {
          ...row,
          model: canonicalModel,
          model_display_name: row.model === canonicalModel ? row.model_display_name : null,
        },
        costUsd: rowCost,
      });
      continue;
    }
    const prev = existing.row;
    const cacheWrite = mergeCacheWrite(prev.cache_write_tokens, row.cache_write_tokens);
    const subagent = mergeSubagentStats(prev.subagent, row.subagent);
    existing.row = {
      ...prev,
      requests: safeNonNegSum(prev.requests, row.requests),
      input_tokens: safeNonNegSum(prev.input_tokens, row.input_tokens),
      cached_tokens: safeNonNegSum(prev.cached_tokens, row.cached_tokens),
      ...(cacheWrite !== undefined ? { cache_write_tokens: cacheWrite } : {}),
      output_tokens: safeNonNegSum(prev.output_tokens, row.output_tokens),
      reasoning_tokens: safeNonNegSum(prev.reasoning_tokens, row.reasoning_tokens),
      total_latency_ms: safeNonNegSum(prev.total_latency_ms, row.total_latency_ms),
      ...(subagent !== undefined ? { subagent } : {}),
    };
    existing.costUsd = mergeCost(existing.costUsd, rowCost);
  }
  return Array.from(byKey.values());
}

/** Merges concrete rolling-alias snapshot rows per `(provider, source, canonicalModel)` after
 * computing per-snapshot USD cost so Usage's Model breakdown shows one row per logical model. */
export function mergeUsageModelRows(
  rows: ReadonlyArray<UsageBreakdownRow>,
  costForRow: (row: UsageBreakdownRow) => number | null,
): MergedUsageModelRow[] {
  const byKey = new Map<
    string,
    { entry: MergedUsageModelRow; weightedLatencySum: number; totalReqs: number }
  >();
  for (const row of rows) {
    const canonicalModel = canonicalizeDisplayModelId(row.key, row.provider);
    const key = `${row.provider}\0${row.source ?? ""}\0${canonicalModel}`;
    const rowCost = safeNullableCost(costForRow(row));
    const reqs = safeNonNeg(row.requests);
    const latency = safeNonNeg(row.avg_latency_ms);
    const existing = byKey.get(key);
    if (!existing) {
      byKey.set(key, {
        entry: {
          row: {
            ...row,
            key: canonicalModel,
            model_display_name: row.key === canonicalModel ? row.model_display_name : null,
          },
          costUsd: rowCost,
        },
        weightedLatencySum: latency * reqs,
        totalReqs: reqs,
      });
      continue;
    }
    const prev = existing.entry.row;
    const cacheWrite = mergeCacheWrite(prev.cache_write_tokens, row.cache_write_tokens);
    const newReqs = existing.totalReqs + reqs;
    const newWeightedSum = existing.weightedLatencySum + latency * reqs;
    existing.totalReqs = newReqs;
    existing.weightedLatencySum = newWeightedSum;
    existing.entry.row = {
      ...prev,
      requests: safeNonNegSum(prev.requests, row.requests),
      input_tokens: safeNonNegSum(prev.input_tokens, row.input_tokens),
      cached_tokens: safeNonNegSum(prev.cached_tokens, row.cached_tokens),
      ...(cacheWrite !== undefined ? { cache_write_tokens: cacheWrite } : {}),
      output_tokens: safeNonNegSum(prev.output_tokens, row.output_tokens),
      reasoning_tokens: safeNonNegSum(prev.reasoning_tokens, row.reasoning_tokens),
      avg_latency_ms: newReqs > 0 ? Math.round(newWeightedSum / newReqs) : 0,
    };
    existing.entry.costUsd = mergeCost(existing.entry.costUsd, rowCost);
  }
  return Array.from(byKey.values(), (v) => v.entry);
}
