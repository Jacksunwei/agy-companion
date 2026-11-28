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
