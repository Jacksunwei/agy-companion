/** Static placeholder-model table, rolling-alias helpers, and display-name fallbacks.
 * Extracted from pricing.ts to keep every ui/src file under 1,100 prod LOC and avoid circular imports. */

export const DEEPSEEK_V4_1_FLASH_CANONICAL_ID = "deepseek-v4.1-flash";
export const DEEPSEEK_V4_1_FLASH_DISPLAY_NAME = "DeepSeek V4.1 Flash";
export const OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID = "deepseek-v4.1-flash:1214";
export const OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID = "deepseek/deepseek-v4.1-flash-1214";

export const OLLAMA_DEEPSEEK_V4_1_FLASH_SNAPSHOT_IDS: ReadonlySet<string> = new Set([
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
  "deepseek-v4.1-flash:1017",
  OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID,
]);

export const OPENROUTER_DEEPSEEK_V4_1_FLASH_SNAPSHOT_IDS: ReadonlySet<string> = new Set([
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
  "deepseek/deepseek-v4.1-flash",
  "deepseek/deepseek-v4.1-flash-1017",
  OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID,
]);

export const PICKER_PROVIDER_SUFFIXES: ReadonlyArray<string> = [
  " (AI Studio)",
  " (Codex)",
  " (Ollama)",
  " (Ollama Local)",
  " (OpenRouter)",
  " (OpenCode Go)",
];

const PICKER_EFFORT_SUFFIX_RE =
  /\s*\((?:off|on|minimal|low|medium|high|xhigh|max)\)$/i;

/** Strips a single trailing Antigravity picker effort suffix (e.g. ` (High)`) and/or backend
 * suffix (e.g. ` (OpenRouter)`), while preserving model variant labels like ` (TEE)`, ` (Free)`,
 * ` (free)`, or `~v1`. */
export function stripPickerProviderSuffix(label: string): string {
  const trimmed = label.trim().replace(PICKER_EFFORT_SUFFIX_RE, "").trimEnd();
  for (const suffix of PICKER_PROVIDER_SUFFIXES) {
    if (trimmed.endsWith(suffix)) {
      return trimmed.slice(0, -suffix.length).trimEnd();
    }
    if (trimmed === suffix.trimStart()) {
      return "";
    }
  }
  return trimmed;
}

/** Normalizes legacy/concrete Ollama DeepSeek V4.1 Flash snapshot tags (`:1017`, `:1214`) to
 * the canonical rolling alias `"deepseek-v4.1-flash"`. */
export function normalizeOllamaConfigModelId(id: string): string {
  const trimmed = id.trim();
  return OLLAMA_DEEPSEEK_V4_1_FLASH_SNAPSHOT_IDS.has(trimmed)
    ? DEEPSEEK_V4_1_FLASH_CANONICAL_ID
    : trimmed;
}

/** Normalizes legacy/concrete OpenRouter DeepSeek V4.1 Flash snapshot IDs to the canonical
 * rolling alias `"deepseek-v4.1-flash"`, leaving `:tee`/`:free` variants and other slugs untouched. */
export function normalizeOpenRouterConfigModelId(id: string): string {
  const trimmed = id.trim();
  return OPENROUTER_DEEPSEEK_V4_1_FLASH_SNAPSHOT_IDS.has(trimmed)
    ? DEEPSEEK_V4_1_FLASH_CANONICAL_ID
    : trimmed;
}

/** Maps canonical or legacy OpenRouter DeepSeek V4.1 Flash IDs to the live OpenRouter catalog
 * upstream ID (`"deepseek/deepseek-v4.1-flash-1214"`), leaving `:tee`/`:free` and others untouched. */
export function resolveOpenRouterCatalogUpstreamId(id: string): string {
  const trimmed = id.trim();
  return OPENROUTER_DEEPSEEK_V4_1_FLASH_SNAPSHOT_IDS.has(trimmed.toLowerCase())
    ? OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
    : trimmed;
}

/** Resolves canonical `"deepseek-v4.1-flash"` to the provider's concrete price-table key when
 * provider-scoped (`"ollama"` or `"openrouter"`). Returns `null` otherwise. */
export function resolveDeepSeekV41FlashPricingId(
  upstream: string,
  provider: string,
): string | null {
  if (upstream !== DEEPSEEK_V4_1_FLASH_CANONICAL_ID) return null;
  if (provider === "ollama") return OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID;
  if (provider === "openrouter") return OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID;
  return null;
}

export function dedupeNormalizedModelIds(
  ids: ReadonlyArray<string>,
  normalizer: (id: string) => string,
): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of ids) {
    const normalized = normalizer(raw);
    if (!normalized || seen.has(normalized)) continue;
    seen.add(normalized);
    out.push(normalized);
  }
  return out;
}

/** Normalizes provider-scoped rolling-alias snapshot IDs to their canonical display grouping ID
 * while leaving distinct models and custom `:tee`/`:free` variants separate. */
export function canonicalizeDisplayModelId(modelId: string, provider: string): string {
  const p = provider.trim().toLowerCase();
  if (p === "ollama") return normalizeOllamaConfigModelId(modelId);
  if (p === "openrouter") return normalizeOpenRouterConfigModelId(modelId);
  return modelId.trim();
}

export const STATIC_PLACEHOLDER_MAP: Readonly<
  Record<number, { id: string; displayName: string }>
> = {
  // Gemini Helium (built-in autorun placeholders M561 / M567)
  561: { id: "gemini-helium", displayName: "Gemini Helium" },
  567: { id: "gemini-helium", displayName: "Gemini Helium" },
  // Gemini 4 Hydrogen
  432: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  433: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  434: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  525: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  526: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  527: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  528: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  529: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  530: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  531: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  669: { id: "gemini-4-hydrogen", displayName: "Gemini 4 Hydrogen" },
  // Gemini 4 Neon
  465: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  466: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  467: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  468: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  532: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  533: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  534: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  535: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  536: { id: "gemini-4-neon", displayName: "Gemini 4 Neon" },
  // Gemini 4 Carbon
  427: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  437: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  438: { id: "gemini-4-carbon", displayName: "Gemini 4 Carbon" },
  // Gemini 4 Argon
  417: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  418: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  419: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  420: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  421: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  670: { id: "gemini-4-argon", displayName: "Gemini 4 Argon" },
  // Gemini 3.8 Flash
  318: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  319: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  320: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  322: { id: "gemini-3.8-flash", displayName: "Gemini 3.8 Flash" },
  // Claude Opus 5.5 / Sonnet 5.5
  400: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  401: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  402: { id: "claude-opus-5-5", displayName: "Claude Opus 5.5" },
  403: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  404: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  405: { id: "claude-sonnet-5-5", displayName: "Claude Sonnet 5.5" },
  // Gemini 2.5 Flash & Orchestrators
  50: { id: "gemini-2.5-flash", displayName: "Gemini 2.5 Flash" },
  198: { id: "gemini-2.5-flash", displayName: "Gemini 2.5 Flash" },
  537: { id: "gemini-pro-orchestrator-neon", displayName: "Orchestrator (Neon)" },
  667: { id: "gemini-pro-orchestrator", displayName: "Orchestrator (Carbon)" },
  668: { id: "gemini-pro-orchestrator", displayName: "Orchestrator (Carbon)" },
  681: { id: "gemini-pro-orchestrator-argon", displayName: "Orchestrator (Argon)" },
};

export const EXTRA_MODEL_DISPLAY_NAMES: Readonly<Record<string, string>> = {
  "gemini-helium": "Gemini Helium",
  // Gemini 4 Hydrogen (curated + historical rows)
  "gemini-4-hydrogen": "Gemini 4 Hydrogen",
  "claude-opus-5-5": "Claude Opus 5.5",
  "claude-sonnet-5-5": "Claude Sonnet 5.5",
  "gpt-6.2-astra": "GPT-6.2 Astra",
  "gemini-2.5-flash": "Gemini 2.5 Flash",
  "gemini-pro-orchestrator": "Orchestrator (Carbon)",
  "gemini-pro-orchestrator-neon": "Orchestrator (Neon)",
  "gemini-pro-orchestrator-argon": "Orchestrator (Argon)",
  [DEEPSEEK_V4_1_FLASH_CANONICAL_ID]: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
  "deepseek-v4.1-flash:1017": DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
  [OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID]: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
  "deepseek/deepseek-v4.1-flash": DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
  "deepseek/deepseek-v4.1-flash-1017": DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
  [OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID]: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
};

export function lookupStaticPlaceholder(norm: string): { id: string; displayName: string } | null {
  const m = /^(?:model_placeholder_m)?(\d+)$/i.exec(norm.trim());
  if (!m) return null;
  const num = Number.parseInt(m[1], 10);
  return STATIC_PLACEHOLDER_MAP[num] ?? null;
}
