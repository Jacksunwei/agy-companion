import {
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
  DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
} from "./placeholder_models.ts";
import type {
  CuratedModelInfo,
  ModelPreset,
  ProviderDescriptor,
  RedactedCodexConfig,
  RedactedConfig,
  RedactedOllamaConfig,
  RedactedOllamaLocalConfig,
  RedactedOpenCodeGoConfig,
  RedactedOpenRouterConfig,
} from "./types.ts";

export const PLACEHOLDER_API_KEY = "agy-companion-local";

export const DEFAULT_ENABLED_MODELS: ReadonlyArray<string> = [
  "gemini-4-neon",
  "gemini-helium",
];

export const CURATED_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "gemini-4-carbon",
    label: "4 Carbon",
    displayName: "Gemini 4 Carbon",
    defaultOn: false,
    desc: "Best for deep verification, hard debugging, security audits, and long-horizon tasks.",
    meta: "Strongest reasoning \u00b7 Deliberate \u00b7 Paid API tier",
  },
  {
    id: "gemini-4-neon",
    label: "4 Neon",
    displayName: "Gemini 4 Neon",
    defaultOn: true,
    desc: "Best for complex multi-file coding, refactoring, and analysis with faster turnaround than Carbon.",
    meta: "Frontier quality \u00b7 Balanced speed \u00b7 Paid API tier",
  },
  {
    id: "gemini-helium",
    label: "Helium",
    displayName: "Gemini Helium",
    defaultOn: true,
    desc: "Best for fast everyday coding, high-volume tasks, parallel subagent workflows, and scoped edits with high token efficiency.",
    meta: "Fast & efficient \u00b7 Free & Paid API tiers",
  },
  {
    id: "gemini-4-hydrogen",
    label: "4 Hydrogen",
    displayName: "Gemini 4 Hydrogen",
    defaultOn: false,
    desc: "Best for fast everyday coding, routine edits, and parallel agent workflows at lower cost.",
    meta: "Fast & efficient \u00b7 Free & Paid API tiers",
  },
  {
    id: "gemini-4-argon",
    label: "4 Argon",
    displayName: "Gemini 4 Argon",
    defaultOn: false,
    desc: "Best for efficient Gemini 4 coding, math, and science with lower token spend per turn than Carbon.",
    meta: "Efficient frontier \u00b7 Paid API tier",
  },
  {
    id: "gemini-3.8-flash",
    label: "3.8 Flash",
    displayName: "Gemini 3.8 Flash",
    defaultOn: false,
    desc: "Best for cost-efficient previous-gen Flash coding, multi-file edits, and steady tool execution.",
    meta: "Previous-gen Flash \u00b7 1M in / 64K out",
  },
];

export const DEFAULT_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const LIVE_PROVIDERS: ReadonlyArray<ProviderDescriptor> = [
  {
    id: "gemini",
    title: "Google AI Studio",
    keyPortalUrl: "https://aistudio.google.com/api-keys",
    keyPortalDisplay: "aistudio.google.com/api-keys",
    models: CURATED_MODEL_CATALOG,
  },
];

export const DEFAULT_ENABLED_CODEX_MODELS: ReadonlyArray<string> = [
  "gpt-6.3-astra",
  "gpt-6.2-sol",
];

export const CURATED_CODEX_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "gpt-6.3-astra",
    label: "6.3 Astra",
    displayName: "GPT-6.3 Astra",
    defaultOn: true,
    desc: "Best for complex coding, hard debugging, architecture, and deep professional work.",
    meta: "1.05M context \u00b7 Low / Medium / High / XHigh \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6.2-sol",
    label: "6.2 Sol",
    displayName: "GPT-6.2 Sol",
    defaultOn: true,
    desc: "Best as the fast, go-to model for everyday coding and large-context repositories.",
    meta: "1.05M context \u00b7 Low / Medium / High / XHigh \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6.1-terra",
    label: "6.1 Terra",
    displayName: "GPT-6.1 Terra",
    defaultOn: false,
    desc: "Best for visual understanding, screenshots, and efficient computer-use workflows.",
    meta: "1.05M context \u00b7 Low / Medium / High \u00b7 ChatGPT subscription",
  },
  {
    id: "gpt-6-luna",
    label: "6 Luna",
    displayName: "GPT-6 Luna",
    defaultOn: false,
    desc: "Best for fast, lightweight edits and preserving ChatGPT subscription quota.",
    meta: "1.05M context \u00b7 Low / Medium / High \u00b7 ChatGPT subscription",
  },
];

export const DEFAULT_CODEX_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_CODEX_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const DEFAULT_CODEX_COMPACTION_WINDOW = 258_000;

export interface CodexCompactionOption {
  tokens: number;
  label: string;
  sublabel: string;
  recommended: boolean;
}

export const CODEX_COMPACTION_OPTIONS: ReadonlyArray<CodexCompactionOption> = [
  { tokens: 258_000, label: "258k", sublabel: "Recommended", recommended: true },
  { tokens: 500_000, label: "500k", sublabel: "Medium", recommended: false },
  { tokens: 783_700, label: "784k", sublabel: "Max", recommended: false },
];

export function formatCodexCompactionLabel(tokens: number): string {
  const preset = CODEX_COMPACTION_OPTIONS.find((opt) => opt.tokens === tokens);
  if (preset) return preset.label;
  return `${Math.round(tokens / 1000)}k`;
}

export const DEFAULT_CODEX_CONFIG: RedactedCodexConfig = {
  base_url: "https://chatgpt.com/backend-api/codex",
  default_model: "gpt-6.2-sol",
  enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
  timeout_secs: 900,
  authenticated: false,
  account_hint: null,
  plan_type: null,
  expires_at_ms: null,
};

export const DEFAULT_ENABLED_OLLAMA_MODELS: ReadonlyArray<string> = [
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
  "gemma4:31b",
  "glm-5.3",
  "kimi-k3.1-pro",
];

export const CURATED_OLLAMA_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "deepseek-v4-pro:0813",
    label: "DeepSeek V4 Pro",
    displayName: "DeepSeek V4 Pro",
    defaultOn: false,
    publisher: "DeepSeek",
    provider: "ollama",
    desc: "Deep reasoning and multi-file engineering model.",
    meta: "1.05M context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
    label: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
    displayName: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
    defaultOn: true,
    publisher: "DeepSeek",
    provider: "ollama",
    desc: "Fast multimodal reasoning and iterative coding model.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "gemma4:31b",
    label: "Gemma 4 31B",
    displayName: "Gemma 4 31B",
    defaultOn: true,
    publisher: "Google",
    provider: "ollama",
    desc: "Compact multimodal coding model with optional thinking mode.",
    meta: "262K context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "glm-5.3",
    label: "GLM-5.3",
    displayName: "GLM-5.3",
    defaultOn: true,
    publisher: "Z.ai",
    provider: "ollama",
    desc: "High-capability coding and structured reasoning flagship model.",
    meta: "1.05M context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "glm-5.3-flash",
    label: "GLM-5.3 Flash",
    displayName: "GLM-5.3 Flash",
    defaultOn: false,
    publisher: "Z.ai",
    provider: "ollama",
    desc: "Fast multimodal reasoning model for interactive editing.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "gpt-oss:120b",
    label: "GPT-OSS 120B",
    displayName: "GPT-OSS 120B",
    defaultOn: false,
    publisher: "OpenAI",
    provider: "ollama",
    desc: "Open-weight reasoning model for structured coding and tool use.",
    meta: "131K context \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "hy4",
    label: "Hy4",
    displayName: "Hy4",
    defaultOn: false,
    publisher: "Tencent",
    provider: "ollama",
    desc: "Multimodal coding and general reasoning flagship.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "kimi-k3.1-pro",
    label: "Kimi K3.1 Pro",
    displayName: "Kimi K3.1 Pro",
    defaultOn: true,
    publisher: "Moonshot AI",
    provider: "ollama",
    desc: "Flagship agentic coding and long-horizon reasoning model on Ollama Cloud.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "mimo-v2.6-pro",
    label: "MiMo V2.6 Pro",
    displayName: "MiMo V2.6 Pro",
    defaultOn: false,
    publisher: "Xiaomi",
    provider: "ollama",
    desc: "High-throughput multimodal reasoning and coding model.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
  {
    id: "minimax-m3.1-flash",
    label: "MiniMax M3.1 Flash",
    displayName: "MiniMax M3.1 Flash",
    defaultOn: false,
    publisher: "MiniMax",
    provider: "ollama",
    desc: "Low-latency multimodal model for quick edits and tool runs.",
    meta: "1M context \u00b7 Vision \u00b7 Ollama Cloud",
  },
  {
    id: "mistral-large-4",
    label: "Mistral Large 4",
    displayName: "Mistral Large 4",
    defaultOn: false,
    publisher: "Mistral AI",
    provider: "ollama",
    desc: "Multimodal flagship for coding and tool-calling workflows.",
    meta: "1.05M context \u00b7 Vision \u00b7 Ollama Cloud",
  },
  {
    id: "muse-spark-open",
    label: "Muse Spark",
    displayName: "Muse Spark Open",
    defaultOn: false,
    publisher: "Meta",
    provider: "ollama",
    desc: "Multimodal model with extended reasoning effort levels.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 Ollama Cloud",
  },
];

export const DEFAULT_OLLAMA_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_OLLAMA_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: m.displayName,
    short_label: m.label,
  }));

export const DEFAULT_OLLAMA_CONFIG: RedactedOllamaConfig = {
  base_url: "https://ollama.com",
  default_model: "kimi-k3.1-pro",
  enabled_models: [...DEFAULT_ENABLED_OLLAMA_MODELS],
  timeout_secs: 900,
  api_key_configured: false,
  api_key_hint: null,
};

export const DEFAULT_ENABLED_OPENROUTER_MODELS: ReadonlyArray<string> = [
  "anthropic/claude-opus-5.5",
  "anthropic/claude-sonnet-5.5",
  "openai/gpt-6.3-astra",
  "google/gemini-4-neon",
  "moonshotai/kimi-k3.1-pro",
  DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
];

export const CURATED_OPENROUTER_MODEL_CATALOG: ReadonlyArray<CuratedModelInfo> = [
  {
    id: "anthropic/claude-opus-5.5",
    label: "Claude Opus 5.5",
    displayName: "Claude Opus 5.5",
    defaultOn: true,
    publisher: "Anthropic",
    provider: "openrouter",
    desc: "Flagship Anthropic reasoning and multi-file engineering model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "anthropic/claude-sonnet-5.5",
    label: "Claude Sonnet 5.5",
    displayName: "Claude Sonnet 5.5",
    defaultOn: true,
    publisher: "Anthropic",
    provider: "openrouter",
    desc: "Balanced frontier coding and refactoring model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "openai/gpt-6.3-astra",
    label: "GPT-6.3 Astra",
    displayName: "GPT-6.3 Astra",
    defaultOn: true,
    publisher: "OpenAI",
    provider: "openrouter",
    desc: "Deep reasoning and architecture model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "google/gemini-4-neon",
    label: "Gemini 4 Neon",
    displayName: "Gemini 4 Neon",
    defaultOn: true,
    publisher: "Google",
    provider: "openrouter",
    desc: "Frontier multimodal coding and analysis model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "moonshotai/kimi-k3.1-pro",
    label: "Kimi K3.1 Pro",
    displayName: "Kimi K3.1 Pro",
    defaultOn: true,
    publisher: "Moonshot AI",
    provider: "openrouter",
    desc: "Agentic coding and long-horizon reasoning model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
    label: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
    displayName: DEEPSEEK_V4_1_FLASH_DISPLAY_NAME,
    defaultOn: true,
    publisher: "DeepSeek",
    provider: "openrouter",
    desc: "Fast, ultra-budget multimodal reasoning model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "z-ai/glm-5.4",
    label: "GLM-5.4",
    displayName: "GLM-5.4",
    defaultOn: false,
    publisher: "Z.ai",
    provider: "openrouter",
    desc: "High-capability multimodal coding model via OpenRouter.",
    meta: "1.05M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
  {
    id: "qwen/qwen4-max",
    label: "Qwen4 Max",
    displayName: "Qwen4 Max",
    defaultOn: false,
    publisher: "Qwen",
    provider: "openrouter",
    desc: "Flagship Qwen multimodal reasoning model via OpenRouter.",
    meta: "1M context \u00b7 Vision \u00b7 Thinking \u00b7 OpenRouter",
  },
];

export const DEFAULT_OPENROUTER_MODEL_PRESETS: ReadonlyArray<ModelPreset> =
  CURATED_OPENROUTER_MODEL_CATALOG.map((m) => ({
    id: m.id,
    display_name: `${m.displayName} (OpenRouter)`,
    short_label: m.label,
  }));

export const DEFAULT_OPENROUTER_CONFIG: RedactedOpenRouterConfig = {
  base_url: "https://openrouter.ai/api/v1",
  api_key_configured: false,
  api_key_hint: null,
  enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
  timeout_secs: 900,
  zdr_only: false,
};

export const DEFAULT_ENABLED_OPENCODE_GO_MODELS: ReadonlyArray<string> = [
  "kimi-k3.1-pro",
  "deepseek-v4.1-flash",
];

export const DEFAULT_OPENCODE_GO_CONFIG: RedactedOpenCodeGoConfig = {
  base_url: "https://opencode.ai/inference/go",
  enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
  timeout_secs: 900,
};

export const DEFAULT_OLLAMA_LOCAL_CONFIG: RedactedOllamaLocalConfig = {
  enabled: false,
  base_url: "http://127.0.0.1:11434",
  enabled_models: [],
  timeout_secs: 900,
  num_ctx: null,
};

export const DEFAULT_CONFIG: RedactedConfig = {
  schema_version: 1,
  proxy: {
    host: "127.0.0.1",
    port: 24141,
  },
  providers: {
    gemini: {
      base_url: "https://generativelanguage.googleapis.com",
      default_model: "gemini-helium",
      enabled_models: [...DEFAULT_ENABLED_MODELS],
      timeout_secs: 900,
      api_key_configured: false,
      api_key_hint: null,
    },
    codex: {
      ...DEFAULT_CODEX_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_CODEX_MODELS],
    },
    ollama: {
      ...DEFAULT_OLLAMA_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OLLAMA_MODELS],
    },
    ollama_local: {
      ...DEFAULT_OLLAMA_LOCAL_CONFIG,
      enabled_models: [],
    },
    openrouter: {
      ...DEFAULT_OPENROUTER_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENROUTER_MODELS],
    },
    opencode_go: {
      ...DEFAULT_OPENCODE_GO_CONFIG,
      enabled_models: [...DEFAULT_ENABLED_OPENCODE_GO_MODELS],
    },
  },
  launcher_auto_start: null,
  check_for_updates: null,
};

/** Picker/usage model-ID prefix of OpenCode Go models (mirrors `OPENCODE_GO_MODEL_PREFIX`). */
export const OPENCODE_GO_MODEL_PREFIX = "ocgo-";

/** Curated OpenCode Go models keyed by bare upstream ID (mirrors `CURATED_OPENCODE_GO_MODELS`). */
export const CURATED_OPENCODE_GO_MODELS: Readonly<
  Record<string, { displayName: string; contextWindow: number }>
> = {
  "glm-5.4": { displayName: "GLM-5.4", contextWindow: 1_000_000 },
  "kimi-k3.1-pro": { displayName: "Kimi K3.1 Pro", contextWindow: 1_048_576 },
  "deepseek-v4-pro": { displayName: "DeepSeek V4 Pro", contextWindow: 1_000_000 },
  "minimax-m4": { displayName: "MiniMax M4", contextWindow: 1_000_000 },
  "deepseek-v4.1-flash": { displayName: "DeepSeek V4.1 Flash", contextWindow: 1_000_000 },
  "gpt-6-luna": { displayName: "GPT-6 Luna", contextWindow: 1_050_000 },
  "grok-4.7": { displayName: "Grok 4.7", contextWindow: 500_000 },
  "gpt-5.6-luna": { displayName: "GPT-5.6 Luna", contextWindow: 1_050_000 },
  "kimi-k3": { displayName: "Kimi K3", contextWindow: 1_048_576 },
  "glm-5.3": { displayName: "GLM-5.3", contextWindow: 1_000_000 },
  "glm-5.3-flash": { displayName: "GLM-5.3 Flash", contextWindow: 1_000_000 },
  "minimax-m3.1-flash": { displayName: "MiniMax M3.1 Flash", contextWindow: 1_000_000 },
  "mimo-v2.6-pro": { displayName: "MiMo-V2.6 Pro", contextWindow: 1_048_576 },
  "mimo-v2.6-flash": { displayName: "MiMo-V2.6 Flash", contextWindow: 1_048_576 },
  "hy4": { displayName: "Hy4", contextWindow: 1_048_576 },
  "hy4-flash": { displayName: "Hy4 Flash", contextWindow: 1_048_576 },
  "longcat-2.5": { displayName: "LongCat-2.5", contextWindow: 1_000_000 },
  "step-5": { displayName: "Step 5", contextWindow: 1_000_000 },
  "beam-contributor": { displayName: "Beam Contributor", contextWindow: 1_048_576 },
  "subq-savant-1.4-free": { displayName: "SubQ Savant 1.4 (Free)", contextWindow: 4_194_304 },
  "subq-savant-1.5": { displayName: "SubQ Savant 1.5", contextWindow: 4_194_304 },
  "subq-savant-1.4": { displayName: "SubQ Savant 1.4", contextWindow: 4_194_304 },
  "iceman-contributor-free": { displayName: "Iceman (Free)", contextWindow: 262_144 },
  "claude-haiku-5-5": { displayName: "Claude Haiku 5.5", contextWindow: 1_000_000 },
  "qwen4-max": { displayName: "Qwen4 Max", contextWindow: 1_000_000 },
  "qwen3.8-max": { displayName: "Qwen3.8 Max", contextWindow: 1_000_000 },
  "qwen3.8-flash": { displayName: "Qwen3.8 Flash", contextWindow: 1_000_000 },
  "qwen3.7-plus": { displayName: "Qwen3.7 Plus", contextWindow: 1_000_000 },
  "minimax-m3": { displayName: "MiniMax-M3", contextWindow: 1_000_000 },
};
