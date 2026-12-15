import { CURATED_OPENROUTER_MODEL_CATALOG } from "./catalogs.ts";
import { el, type TooltipContent } from "./dom.ts";
import {
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
  normalizeOpenRouterConfigModelId,
  resolveOpenRouterCatalogUpstreamId,
} from "./placeholder_models.ts";
import { getModelListPrice } from "./pricing.ts";
import type { CodingFilterReason, OpenRouterModelInfo } from "./types.ts";

export {
  normalizeOpenRouterConfigModelId as toOpenRouterConfigModelId,
  resolveOpenRouterCatalogUpstreamId as toOpenRouterCatalogUpstreamId,
};

export type OpenRouterCatalogScopeUi = "coding" | "all";

export interface OpenRouterFilterOptions {
  vision: boolean;
  zdr: boolean;
  free: boolean;
  zdrFetched: boolean;
}

export interface FilteredOpenRouterCatalog {
  visible: OpenRouterModelInfo[];
  hiddenCount: number;
  totalMatches: number;
}

const CODING_REASON_LABELS: Readonly<Record<CodingFilterReason, string>> = {
  non_text_input: "No text in",
  non_text_output: "Image/Audio/Video out",
  no_tools: "No tools",
  low_context: "<64k ctx",
  low_max_output: "<8k out",
  dynamic_router: "Meta-router",
  batch_only: "Batch queue",
  web_search_surcharge: "Web search $",
  non_coding_specialty: "Utility",
};

export function formatOpenRouterCodingReason(reason: CodingFilterReason): string {
  return CODING_REASON_LABELS[reason];
}

export function hasColonModifier(id: string, modifier: string): boolean {
  const target = modifier.toLowerCase();
  return id
    .split(":")
    .slice(1)
    .some((part) => part.toLowerCase() === target);
}

/** Matches `crates/companion-core/src/models/openrouter.rs::validate_openrouter_config_model_id`. */
export function isValidOpenRouterSlug(raw: string): boolean {
  const s = raw.trim();
  if (s === DEEPSEEK_V4_1_FLASH_CANONICAL_ID) return true;
  if (s.length < 3 || s.length > 160) return false;
  if (s.includes("..") || !/^[a-zA-Z0-9._:/-]+$/.test(s)) return false;
  const parts = s.split("/");
  if (parts.length !== 2) return false;
  const [org, model] = parts;
  if (!/^[a-zA-Z0-9](?:[a-zA-Z0-9._-]*[a-zA-Z0-9])?$/.test(org)) return false;
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._:-]*$/.test(model)) return false;
  if (model.endsWith(":") || model.includes("::")) return false;
  return true;
}

export function isFreeOpenRouterModel(model: OpenRouterModelInfo): boolean {
  return model.pricing.prompt === 0 && model.pricing.completion === 0;
}

export function hasCacheReadDiscount(model: OpenRouterModelInfo): boolean {
  return (
    model.pricing.input_cache_read !== null &&
    model.pricing.prompt !== null &&
    model.pricing.input_cache_read < model.pricing.prompt
  );
}

export function findCatalogModel(
  catalog: ReadonlyArray<OpenRouterModelInfo> | null,
  id: string,
): OpenRouterModelInfo | null {
  if (!catalog) return null;
  const lower = resolveOpenRouterCatalogUpstreamId(id).toLowerCase();
  return catalog.find((m) => m.id.toLowerCase() === lower) ?? null;
}

export function computeCatalogSig(catalog: ReadonlyArray<OpenRouterModelInfo> | null): string {
  return JSON.stringify([
    catalog?.length ?? -1,
    catalog
      ?.map(
        (m) =>
          `${m.id}:${m.zdr_supported ? 1 : 0}:${m.zdr_strict ? 1 : 0}:${m.coding_ready ? 1 : 0}`,
      )
      .join(",") ?? "",
  ]);
}

export function filterOpenRouterCatalog(
  catalog: ReadonlyArray<OpenRouterModelInfo>,
  query: string,
  scope: OpenRouterCatalogScopeUi,
  filters: OpenRouterFilterOptions,
): FilteredOpenRouterCatalog {
  const q = query.trim().toLowerCase();
  const matchesQuery = (m: OpenRouterModelInfo): boolean => {
    if (!q) return true;
    const isFree = isFreeOpenRouterModel(m);
    const isTee = hasColonModifier(m.id, "tee");
    return (
      m.id.toLowerCase().includes(q) ||
      m.name.toLowerCase().includes(q) ||
      (q === ":free" && isFree) ||
      (q === "free" && isFree) ||
      (q === ":tee" && isTee)
    );
  };

  const matchesExtra = (m: OpenRouterModelInfo): boolean => {
    if (filters.vision && !m.supports_vision) return false;
    if (filters.zdr && filters.zdrFetched && !m.zdr_supported) return false;
    if (filters.free && !isFreeOpenRouterModel(m)) return false;
    return true;
  };

  const allMatches = catalog.filter((m) => matchesQuery(m) && matchesExtra(m));
  const visible =
    scope === "coding" ? allMatches.filter((m) => m.coding_ready) : allMatches;
  const hiddenCount = scope === "coding" ? allMatches.length - visible.length : 0;
  return {
    visible,
    hiddenCount,
    totalMatches: allMatches.length,
  };
}

export function formatCtx(ctx: number | null | undefined): string {
  if (!ctx || !Number.isFinite(ctx) || ctx <= 0) return "\u2014";
  if (ctx >= 1_000_000) {
    const m = ctx / 1_000_000;
    return `${m % 1 === 0 ? m.toFixed(0) : m.toFixed(2).replace(/0$/, "")}M`;
  }
  return `${Math.round(ctx / 1000)}k`;
}

function formatRatePerM(perTokenUsd: number): string {
  const perM = perTokenUsd * 1_000_000;
  if (perM < 0.01 && perM > 0) return "<$0.01";
  if (perM < 1) return `$${perM.toFixed(2)}`;
  return `$${Number.isInteger(perM) ? perM.toFixed(0) : perM.toFixed(2)}`;
}

export function formatModelPriceSummary(model: OpenRouterModelInfo): string {
  if (isFreeOpenRouterModel(model)) return "Free";
  if (model.pricing.prompt === null || model.pricing.completion === null) {
    return "Dynamic";
  }
  return `${formatRatePerM(model.pricing.prompt)}/${formatRatePerM(model.pricing.completion)}`;
}

export function shortLabelFromSlug(slug: string): string {
  const idx = slug.indexOf("/");
  return idx >= 0 ? slug.slice(idx + 1) : slug;
}

export function buildPopoverNodes(
  title: string,
  badge: string,
  tone: "" | "is-warn" | "is-danger" | "is-disabled",
  lines: ReadonlyArray<string>,
): HTMLElement[] {
  const hdr = el("div", "quota-pop-hdr");
  hdr.append(
    el("span", null, title),
    el("span", tone ? `quota-pop-pct ${tone}` : "quota-pop-pct", badge),
  );
  const nodes: HTMLElement[] = [hdr];
  for (const line of lines) {
    if (line.trim().length > 0) {
      nodes.push(el("p", "quota-pop-detail", line));
    }
  }
  return nodes;
}

export function getZdrPolicyPopoverLines(): string[] {
  return [
    "Routes only to zero-retention endpoints and blocks non-ZDR or :free models.",
    "ZDR = zero storage; ZDR* = abuse checks only (no training). BYOK requires enabling ZDR on your key in OpenRouter.",
  ];
}

export function getZdrStarPopoverLines(): string[] {
  return [
    "Safety-retention only: no training, but abuse-prevention checks may retain prompts.",
    "Allowed on standard OpenRouter accounts; Enterprise strict-ZDR accounts block it.",
  ];
}

const OPENROUTER_PUBLISHER_MAP: Readonly<Record<string, string>> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
  google: "Google",
  deepseek: "DeepSeek",
  moonshotai: "Moonshot AI",
  "z-ai": "Z.ai",
  qwen: "Qwen",
  "x-ai": "xAI",
  "meta-llama": "Meta",
  mistralai: "Mistral",
  minimax: "MiniMax",
};

export function deriveOpenRouterPublisher(modelId: string): string | null {
  const slashIdx = modelId.indexOf("/");
  if (slashIdx <= 0) return null;
  const org = modelId.slice(0, slashIdx).trim().toLowerCase();
  if (!org) return null;
  const mapped = OPENROUTER_PUBLISHER_MAP[org];
  if (mapped) return mapped;
  const titled = org
    .split(/[-_.]+/)
    .filter((part) => part.length > 0)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
  return titled || null;
}

function formatContextLabel(ctx: number | null | undefined): string | null {
  if (!ctx || !Number.isFinite(ctx) || ctx <= 0) return null;
  if (ctx >= 1_000_000) {
    const m = (ctx / 1_000_000).toFixed(2).replace(/\.?0+$/, "");
    return `${m}M context`;
  }
  if (ctx >= 1_000) {
    return `${Math.round(ctx / 1_000)}K context`;
  }
  return `${Math.round(ctx)} context`;
}

function resolveOpenRouterTooltipPrice(
  id: string,
  catalogMatch: OpenRouterModelInfo | null,
): TooltipContent["price"] {
  const priced = getModelListPrice(id, "openrouter");
  if (priced) return priced;
  if (!catalogMatch) return null;
  const { prompt, completion, input_cache_read } = catalogMatch.pricing;
  if (
    prompt === null ||
    completion === null ||
    !Number.isFinite(prompt) ||
    !Number.isFinite(completion) ||
    prompt < 0 ||
    completion < 0
  ) {
    return null;
  }
  const inputPerM = prompt * 1_000_000;
  const outputPerM = completion * 1_000_000;
  const cachedPerM =
    input_cache_read !== null && Number.isFinite(input_cache_read) && input_cache_read >= 0
      ? input_cache_read * 1_000_000
      : inputPerM;
  return { inputPerM, cachedPerM, outputPerM };
}

export function buildOpenRouterChipTooltip(
  id: string,
  label: string,
  catalogMatch: OpenRouterModelInfo | null,
  zdrKnown: boolean,
): TooltipContent {
  const canonicalId = normalizeOpenRouterConfigModelId(id);
  const curated = CURATED_OPENROUTER_MODEL_CATALOG.find((c) => c.id === canonicalId) ?? null;
  const publisher = curated?.publisher ?? deriveOpenRouterPublisher(id);
  const desc = curated?.desc ?? "Served via OpenRouter.";
  const isFreeSlug = hasColonModifier(id, "free");
  const price = resolveOpenRouterTooltipPrice(id, catalogMatch);

  let meta: string;
  if (catalogMatch) {
    const parts: string[] = [];
    const ctxLabel = formatContextLabel(
      catalogMatch.context_length ?? getModelListPrice(id, "openrouter")?.contextWindow,
    );
    if (ctxLabel) parts.push(ctxLabel);
    if (catalogMatch.supports_vision) parts.push("Vision");
    if (catalogMatch.supports_reasoning) parts.push("Thinking");
    if (zdrKnown && catalogMatch.zdr_supported) {
      parts.push(catalogMatch.zdr_strict ? "ZDR" : "ZDR*");
    }
    if (isFreeSlug || isFreeOpenRouterModel(catalogMatch)) parts.push("Free");
    parts.push("OpenRouter");
    meta = parts.join(" \u00b7 ");
  } else if (curated) {
    meta = curated.meta;
  } else {
    const parts: string[] = [];
    const ctxLabel = formatContextLabel(getModelListPrice(id, "openrouter")?.contextWindow);
    if (ctxLabel) parts.push(ctxLabel);
    if (isFreeSlug) parts.push("Free");
    parts.push("OpenRouter");
    meta = parts.join(" \u00b7 ");
  }

  return {
    title: label,
    badge: id,
    publisher,
    desc,
    meta,
    price,
  };
}
