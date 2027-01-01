import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { createProviderLogoSvg, type KnownProviderLogoId } from "../src/provider_logos.ts";
import { installFakeDom, type FakeElement } from "./fake_dom.ts";

const ALL_IDS: readonly KnownProviderLogoId[] = [
  "antigravity",
  "gemini",
  "codex",
  "ollama",
  "openrouter",
  "opencode-go",
  "deepseek",
  "custom",
];

function collectSubtree(root: FakeElement): FakeElement[] {
  const out: FakeElement[] = [];
  const walk = (node: FakeElement): void => {
    out.push(node);
    for (const child of node.children) walk(child);
  };
  walk(root);
  return out;
}

function collectIds(root: FakeElement): string[] {
  const ids: string[] = [];
  for (const node of collectSubtree(root)) {
    const id = node.getAttribute("id");
    if (id) ids.push(id);
  }
  return ids;
}

function collectUrlRefs(root: FakeElement): string[] {
  const refs: string[] = [];
  for (const node of collectSubtree(root)) {
    for (const attr of ["fill", "stroke", "clip-path", "filter"]) {
      const value = node.getAttribute(attr);
      if (!value) continue;
      for (const m of value.matchAll(/url\(#([^)]+)\)/g)) {
        if (m[1]) refs.push(m[1]);
      }
    }
  }
  return refs;
}

test("renders every KnownProviderLogoId variant with accessibility attrs and options", (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  for (const id of ALL_IDS) {
    const svg = createProviderLogoSvg(id, { size: 18, className: `logo-${id}` }) as unknown as FakeElement;
    assert.equal(svg.tagName, "svg");
    assert.equal(svg.getAttribute("aria-hidden"), "true");
    assert.equal(svg.getAttribute("focusable"), "false");
    assert.equal(svg.getAttribute("width"), "18");
    assert.equal(svg.getAttribute("height"), "18");
    assert.equal(svg.getAttribute("class"), `logo-${id}`);
    assert.equal(svg.getAttribute("viewBox"), id === "antigravity" ? "0 0 128 128" : "0 0 24 24");
    assert.ok(svg.children.length > 0, `expected children for ${id}`);
  }
});

test("keeps gradient and clipPath IDs unique per SVG instance with valid url(#...) refs", (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  for (const [id, hint] of [
    ["gemini", undefined],
    ["antigravity", undefined],
    ["custom", "https://api.minimax.chat/v1"],
  ] as const) {
    const a = createProviderLogoSvg(id, { customHint: hint }) as unknown as FakeElement;
    const b = createProviderLogoSvg(id, { customHint: hint }) as unknown as FakeElement;
    const idsA = collectIds(a);
    const idsB = collectIds(b);

    assert.ok(idsA.length > 0, `expected <defs> IDs for ${id}`);
    assert.ok(idsB.length > 0, `expected <defs> IDs for second ${id}`);
    const overlap = idsA.filter((x) => idsB.includes(x));
    assert.deepEqual(overlap, [], `expected zero ID collisions for ${id}`);

    for (const [svg, ids] of [
      [a, new Set(idsA)],
      [b, new Set(idsB)],
    ] as const) {
      for (const ref of collectUrlRefs(svg)) {
        assert.ok(ids.has(ref), `dangling url(#${ref}) in ${id}`);
      }
    }
  }
});

test("detects vendor marks from customHint name or baseUrl and falls back to custom", (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  const fallback = createProviderLogoSvg("custom") as unknown as FakeElement;
  const fallbackD = fallback.querySelector("path")?.getAttribute("d") ?? "";
  assert.ok(fallback.querySelector("circle"), "fallback custom mark includes center circle");

  const cases: ReadonlyArray<readonly [hint: string, expectedFill: string | null, expectDifferentFromFallback: boolean]> = [
    ["DeepSeek", "#4D6BFE", true],
    ["https://api.deepseek.com/v1", "#4D6BFE", true],
    ["Mistral AI", "#FFD800", true],
    ["https://dashscope.aliyuncs.com/compatible-mode/v1", "light-dark(#082DFF, #7C78FF)", true],
    ["https://api.moonshot.cn/v1", "#1783FF", true],
    ["https://open.bigmodel.cn/api/paas/v4", "light-dark(#18181B, #F4F4F5)", true],
    ["MiniMax Gateway", null, true],
    ["https://api.x.ai/v1", "light-dark(#18181B, #F4F4F5)", true],
    ["Local Llama", "#0081FB", true],
    ["https://integrate.api.nvidia.com/v1", "light-dark(#5A9312, #74B71B)", true],
    ["https://api.anthropic.com/v1", "#D97757", true],
    ["My Internal Gateway", "light-dark(#18181B, #F4F4F5)", false],
  ];

  for (const [hint, expectedFill, expectDiff] of cases) {
    const svg = createProviderLogoSvg("custom", { customHint: hint }) as unknown as FakeElement;
    const firstPath = svg.querySelector("path");
    assert.ok(firstPath, `expected path for hint ${hint}`);
    if (expectDiff) {
      assert.notEqual(firstPath.getAttribute("d"), fallbackD, `expected vendor path for ${hint}`);
    } else {
      assert.equal(firstPath.getAttribute("d"), fallbackD, `expected fallback path for ${hint}`);
    }
    if (expectedFill) {
      const actualFill = firstPath.getAttribute("fill") ?? svg.getAttribute("fill");
      assert.equal(actualFill, expectedFill, `unexpected fill for ${hint}`);
    }
  }
});

test("prioritizes domain registry over generic hints and ignores openai-compatible", (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  const fallback = createProviderLogoSvg("custom") as unknown as FakeElement;
  const fallbackD = fallback.querySelector("path")?.getAttribute("d") ?? "";
  const opencodeD =
    (createProviderLogoSvg("opencode-go") as unknown as FakeElement).querySelector("path")?.getAttribute("d") ?? "";
  const deepseekD =
    (createProviderLogoSvg("custom", { customHint: "deepseek" }) as unknown as FakeElement)
      .querySelector("path")
      ?.getAttribute("d") ?? "";

  // Explicit baseUrl wins even when customHint contains "openai-compatible"
  const ocgogo = createProviderLogoSvg("custom", {
    baseUrl: "https://opencode.ai/zen/go/v1",
    customHint: "openai-compatible ocgogo",
  }) as unknown as FakeElement;
  assert.equal(ocgogo.querySelector("path")?.getAttribute("d"), opencodeD);

  // URL embedded in customHint also matches domain registry before fallback rules
  const embeddedUrl = createProviderLogoSvg("custom", {
    customHint: "openai-compatible https://api.opencode.ai/v1",
  }) as unknown as FakeElement;
  assert.equal(embeddedUrl.querySelector("path")?.getAttribute("d"), opencodeD);

  // Pre-registered subdomain suffix match
  const dsSub = createProviderLogoSvg("custom", {
    baseUrl: "https://api.deepseek.com/v1",
    customHint: "My Proxy",
  }) as unknown as FakeElement;
  assert.equal(dsSub.querySelector("path")?.getAttribute("d"), deepseekD);

  // Generic openai-compatible / openai_compatible on unknown domain falls back to custom hexagon
  for (const [baseUrl, customHint] of [
    ["https://llm.internal.example/v1", "openai-compatible"],
    ["https://llm.internal.example/v1", "openai_compatible gateway"],
    [undefined, "OpenAI-Compatible"],
    [undefined, "OpenAI compatible"],
  ] as const) {
    const svg = createProviderLogoSvg("custom", { baseUrl, customHint }) as unknown as FakeElement;
    assert.equal(
      svg.querySelector("path")?.getAttribute("d"),
      fallbackD,
      `expected custom fallback for ${baseUrl ?? ""} ${customHint}`,
    );
  }
});

test("uses light-dark ink for monochrome marks and keeps brand colors on colored marks", (t) => {
  const env = installFakeDom();
  t.after(() => env.teardown());

  for (const id of ["codex", "ollama", "openrouter", "custom"] as const) {
    const svg = createProviderLogoSvg(id) as unknown as FakeElement;
    assert.equal(svg.getAttribute("fill"), "light-dark(#18181B, #F4F4F5)", `expected dual-theme fill for ${id}`);
  }
  const opencode = createProviderLogoSvg("opencode-go") as unknown as FakeElement;
  const opencodePaths = opencode.querySelectorAll("path");
  assert.equal(opencodePaths.length, 2);
  assert.equal(opencodePaths[1]?.getAttribute("fill"), "light-dark(#18181B, #F4F4F5)");

  const gemini = createProviderLogoSvg("gemini") as unknown as FakeElement;
  assert.equal(gemini.querySelector("path")?.getAttribute("fill"), "#3186FF");

  const deepseek = createProviderLogoSvg("deepseek") as unknown as FakeElement;
  assert.equal(deepseek.querySelector("path")?.getAttribute("fill"), "#4D6BFE");
});

test("provider_logos.ts contains zero innerHTML and zero external URLs", () => {
  const src = readFileSync(new URL("../src/provider_logos.ts", import.meta.url), "utf8");
  assert.equal(/\binnerHTML\b/.test(src), false, "provider_logos.ts must not use innerHTML");
  assert.equal(/https?:\/\/(?!www\.w3\.org\/2000\/svg)/.test(src), false, "provider_logos.ts must not reference external URLs");
});
