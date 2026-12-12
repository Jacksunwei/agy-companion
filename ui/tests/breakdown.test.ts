import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  rankBreakdownRows,
  safeNonNeg,
  safeNonNegSum,
  safeNullableCost,
  type BreakdownRowInput,
} from "../src/breakdown.ts";

describe("breakdown.ts numeric guards", () => {
  it("clamps non-finite and negative numbers via safeNonNeg, safeNonNegSum, and safeNullableCost", () => {
    assert.equal(safeNonNeg(42), 42);
    assert.equal(safeNonNeg(0), 0);
    assert.equal(safeNonNeg(-0), 0);
    assert.equal(safeNonNeg(-10), 0);
    assert.equal(safeNonNeg(Number.NaN), 0);
    assert.equal(safeNonNeg(Number.POSITIVE_INFINITY), 0);
    assert.equal(safeNonNeg(Number.NEGATIVE_INFINITY), 0);

    assert.equal(safeNonNegSum(100, 250), 350);
    assert.equal(safeNonNegSum(-5, 10), 10);
    assert.equal(safeNonNegSum(Number.NaN, 7), 7);
    assert.equal(safeNonNegSum(Number.POSITIVE_INFINITY, 7), 7);
    assert.equal(safeNonNegSum(Number.MAX_VALUE, Number.MAX_VALUE), Number.MAX_VALUE);

    assert.equal(safeNullableCost(12.5), 12.5);
    assert.equal(safeNullableCost(0), 0);
    assert.equal(safeNullableCost(-0), 0);
    assert.equal(safeNullableCost(-3.2), 0);
    assert.equal(safeNullableCost(null), null);
    assert.equal(safeNullableCost(undefined), null);
    assert.equal(safeNullableCost(Number.NaN), null);
    assert.equal(safeNullableCost(Number.POSITIVE_INFINITY), null);
    assert.equal(safeNullableCost(Number.NEGATIVE_INFINITY), null);
  });
});

describe("rankBreakdownRows sorting, scaling & corner cases", () => {
  it("returns empty array for empty input", () => {
    assert.deepEqual(rankBreakdownRows([], { sortBy: "usd", scale: "max" }), []);
    assert.deepEqual(rankBreakdownRows([], { sortBy: "tok", scale: "share" }), []);
  });

  it("sorts screenshot provider cost-vs-token inversion by dollar amount desc with monotonic max-scaled bars", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "antigravity",
        costUsd: 84.3,
        inputTokens: 120_000_000,
        outputTokens: 500_000,
        requests: 6709,
        tieBreakKeys: ["antigravity", "antigravity", "antigravity", ""],
      },
      {
        row: "gemini",
        costUsd: 562.96,
        inputTokens: 90_000_000,
        outputTokens: 1_200_000,
        requests: 2660,
        tieBreakKeys: ["google ai studio", "gemini", "gemini", ""],
      },
      {
        row: "openai-codex",
        costUsd: 16.39,
        inputTokens: 40_000_000,
        outputTokens: 300_000,
        requests: 427,
        tieBreakKeys: ["openai codex", "openai-codex", "openai-codex", ""],
      },
    ];

    const ranked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(
      ranked.map((r) => r.row),
      ["gemini", "antigravity", "openai-codex"],
    );
    assert.deepEqual(
      ranked.map((r) => r.barPct),
      [100, 15, 3],
    );
    assert.ok(ranked.every((r) => r.usesCostScale));
  });

  it("sorts Tokens mode by input + output desc even when output_tokens flips input_tokens order", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "high-in",
        costUsd: 50,
        inputTokens: 1000,
        outputTokens: 100,
        requests: 10,
        tieBreakKeys: ["high-in"],
      },
      {
        row: "high-out",
        costUsd: 1,
        inputTokens: 800,
        outputTokens: 600,
        requests: 2,
        tieBreakKeys: ["high-out"],
      },
    ];

    const ranked = rankBreakdownRows(inputs, { sortBy: "tok", scale: "max" });
    assert.deepEqual(
      ranked.map((r) => r.row),
      ["high-out", "high-in"],
    );
    assert.deepEqual(
      ranked.map((r) => r.totalTokens),
      [1400, 1100],
    );
    assert.deepEqual(
      ranked.map((r) => r.barPct),
      [100, 79],
    );
    assert.ok(ranked.every((r) => !r.usesCostScale));
  });

  it("places priced rows desc before unpriced rows (by totalTokens desc) and assigns 0% bars to unpriced rows in both max and share scales", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "unpriced-huge",
        costUsd: null,
        inputTokens: 10_000_000,
        outputTokens: 500_000,
        requests: 50,
        tieBreakKeys: ["unpriced-huge"],
      },
      {
        row: "priced-small",
        costUsd: 25,
        inputTokens: 50_000,
        outputTokens: 1_000,
        requests: 5,
        tieBreakKeys: ["priced-small"],
      },
      {
        row: "unpriced-small",
        costUsd: null,
        inputTokens: 200_000,
        outputTokens: 10_000,
        requests: 2,
        tieBreakKeys: ["unpriced-small"],
      },
      {
        row: "priced-large",
        costUsd: 75,
        inputTokens: 100_000,
        outputTokens: 2_000,
        requests: 8,
        tieBreakKeys: ["priced-large"],
      },
    ];

    const maxRanked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(
      maxRanked.map((r) => r.row),
      ["priced-large", "priced-small", "unpriced-huge", "unpriced-small"],
    );
    assert.deepEqual(
      maxRanked.map((r) => r.barPct),
      [100, 33, 0, 0],
    );
    assert.ok(maxRanked.every((r) => r.usesCostScale));

    const shareRanked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "share" });
    assert.deepEqual(
      shareRanked.map((r) => r.row),
      ["priced-large", "priced-small", "unpriced-huge", "unpriced-small"],
    );
    assert.deepEqual(
      shareRanked.map((r) => r.barPct),
      [75, 25, 0, 0],
    );
    assert.ok(shareRanked.every((r) => r.usesCostScale));
  });

  it("places priced $0.00 before unpriced null and keeps both at 0% bar", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "unpriced",
        costUsd: null,
        inputTokens: 500_000,
        outputTokens: 50_000,
        requests: 10,
        tieBreakKeys: ["unpriced"],
      },
      {
        row: "zero-usd",
        costUsd: 0,
        inputTokens: 0,
        outputTokens: 0,
        requests: 1,
        tieBreakKeys: ["zero-usd"],
      },
    ];

    for (const scale of ["max", "share"] as const) {
      const ranked = rankBreakdownRows(inputs, { sortBy: "usd", scale });
      assert.deepEqual(
        ranked.map((r) => r.row),
        ["zero-usd", "unpriced"],
      );
      assert.deepEqual(
        ranked.map((r) => r.barPct),
        [0, 0],
      );
      assert.ok(ranked.every((r) => r.usesCostScale));
    }
  });

  it("breaks ties across all-$0.00 priced rows by totalTokens desc -> requests desc -> tieBreakKeys asc with 0% bars", () => {
    const inputs: BreakdownRowInput<string>[] = [
      { row: "b-low-req", costUsd: 0, inputTokens: 100, outputTokens: 0, requests: 1, tieBreakKeys: ["b"] },
      { row: "a-low-req", costUsd: 0, inputTokens: 100, outputTokens: 0, requests: 1, tieBreakKeys: ["a"] },
      { row: "high-req", costUsd: 0, inputTokens: 100, outputTokens: 0, requests: 5, tieBreakKeys: ["z"] },
      { row: "high-tok", costUsd: 0, inputTokens: 200, outputTokens: 50, requests: 1, tieBreakKeys: ["z"] },
    ];

    const ranked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(
      ranked.map((r) => r.row),
      ["high-tok", "high-req", "a-low-req", "b-low-req"],
    );
    assert.deepEqual(
      ranked.map((r) => r.barPct),
      [0, 0, 0, 0],
    );
    assert.ok(ranked.every((r) => r.usesCostScale));
  });

  it("falls back to token-scaled bars when all rows are unpriced (usesCostScale === false)", () => {
    const inputs: BreakdownRowInput<string>[] = [
      { row: "small", costUsd: null, inputTokens: 100, outputTokens: 150, requests: 1, tieBreakKeys: ["small"] },
      { row: "large", costUsd: null, inputTokens: 500, outputTokens: 250, requests: 3, tieBreakKeys: ["large"] },
    ];

    const maxRanked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(maxRanked.map((r) => r.row), ["large", "small"]);
    assert.deepEqual(maxRanked.map((r) => r.barPct), [100, 33]);
    assert.ok(maxRanked.every((r) => !r.usesCostScale));

    const shareRanked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "share" });
    assert.deepEqual(shareRanked.map((r) => r.row), ["large", "small"]);
    assert.deepEqual(shareRanked.map((r) => r.barPct), [75, 25]);
    assert.ok(shareRanked.every((r) => !r.usesCostScale));
  });

  it("enforces deterministic full tie-breaker chain including same model across providers and sources", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "gemini-proxy",
        costUsd: 10,
        inputTokens: 1000,
        outputTokens: 200,
        requests: 4,
        tieBreakKeys: ["gemini 4 carbon", "gemini-4-carbon", "gemini", "proxy"],
      },
      {
        row: "gemini-direct",
        costUsd: 10,
        inputTokens: 1000,
        outputTokens: 200,
        requests: 4,
        tieBreakKeys: ["gemini 4 carbon", "gemini-4-carbon", "gemini", "direct"],
      },
      {
        row: "antigravity-builtin",
        costUsd: 10,
        inputTokens: 1000,
        outputTokens: 200,
        requests: 4,
        tieBreakKeys: ["gemini 4 carbon", "gemini-4-carbon", "antigravity", "builtin"],
      },
      {
        row: "same-cost-more-req",
        costUsd: 10,
        inputTokens: 1000,
        outputTokens: 200,
        requests: 5,
        tieBreakKeys: ["zzz", "zzz", "zzz", "zzz"],
      },
      {
        row: "same-cost-more-tok",
        costUsd: 10,
        inputTokens: 1000,
        outputTokens: 201,
        requests: 1,
        tieBreakKeys: ["zzz", "zzz", "zzz", "zzz"],
      },
    ];

    const expected = [
      "same-cost-more-tok",
      "same-cost-more-req",
      "antigravity-builtin",
      "gemini-direct",
      "gemini-proxy",
    ];
    assert.deepEqual(
      rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" }).map((r) => r.row),
      expected,
    );
    // Reverse input order yields the exact same deterministic order (strict weak ordering)
    assert.deepEqual(
      rankBreakdownRows([...inputs].reverse(), { sortBy: "usd", scale: "max" }).map((r) => r.row),
      expected,
    );
  });

  it("sanitizes NaN, Infinity, and negative inputs without NaN% bars or broken sort", () => {
    const inputs: BreakdownRowInput<string>[] = [
      {
        row: "nan-cost",
        costUsd: Number.NaN,
        inputTokens: Number.NaN,
        outputTokens: Number.POSITIVE_INFINITY,
        requests: -3,
        tieBreakKeys: ["nan-cost"],
      },
      {
        row: "inf-cost",
        costUsd: Number.POSITIVE_INFINITY,
        inputTokens: 1000,
        outputTokens: 0,
        requests: Number.NaN,
        tieBreakKeys: ["inf-cost"],
      },
      {
        row: "neg-cost",
        costUsd: -5,
        inputTokens: -10,
        outputTokens: -20,
        requests: 1,
        tieBreakKeys: ["neg-cost"],
      },
      {
        row: "valid",
        costUsd: 4.5,
        inputTokens: 500,
        outputTokens: 100,
        requests: 2,
        tieBreakKeys: ["valid"],
      },
    ];

    const ranked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(
      ranked.map((r) => r.row),
      ["valid", "neg-cost", "inf-cost", "nan-cost"],
    );
    assert.deepEqual(
      ranked.map((r) => r.costUsd),
      [4.5, 0, null, null],
    );
    assert.deepEqual(
      ranked.map((r) => r.barPct),
      [100, 0, 0, 0],
    );
    for (const item of ranked) {
      assert.ok(Number.isFinite(item.barPct));
      assert.ok(Number.isFinite(item.totalTokens) && item.totalTokens >= 0);
      assert.ok(Number.isFinite(item.requests) && item.requests >= 0);
    }
  });

  it("never mutates frozen input arrays or entries", () => {
    const inputs: ReadonlyArray<BreakdownRowInput<{ readonly id: string }>> = Object.freeze<
      BreakdownRowInput<{ readonly id: string }>[]
    >([
      Object.freeze({
        row: Object.freeze({ id: "second" }),
        costUsd: 1,
        inputTokens: 500,
        outputTokens: 100,
        requests: 2,
        tieBreakKeys: Object.freeze(["second"]),
      }),
      Object.freeze({
        row: Object.freeze({ id: "first" }),
        costUsd: 10,
        inputTokens: 100,
        outputTokens: 50,
        requests: 1,
        tieBreakKeys: Object.freeze(["first"]),
      }),
    ]);

    const ranked = rankBreakdownRows(inputs, { sortBy: "usd", scale: "max" });
    assert.deepEqual(
      ranked.map((r) => r.row.id),
      ["first", "second"],
    );
    assert.deepEqual(
      inputs.map((r) => r.row.id),
      ["second", "first"],
    );
  });
});
