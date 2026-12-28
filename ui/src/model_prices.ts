export interface ModelListPrice {
  inputPerM: number;
  cachedPerM: number;
  cacheWritePerM?: number;
  outputPerM: number;
  contextWindow: number;
}

/**
 * Official list prices (USD per 1M tokens) for Gemini Developer API, Vertex Gemini,
 * Vertex Claude, Vertex OpenAI, and Ollama Cloud (https://ollama.com/pricing) models.
 * Spend figures (a token count multiplied by these rates) are prefixed with
 * approximately and labeled "est. list price"; the model tooltip rate card shows the
 * published rates themselves and is labeled "list price".
 */
export const MODEL_LIST_PRICES: Readonly<Record<string, ModelListPrice>> = {
  // Gemini Developer API & Vertex Gemini (1M context window)
  "gemini-4-carbon": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "gemini-4-neon": {
    inputPerM: 3.0,
    cachedPerM: 0.15,
    outputPerM: 15.0,
    contextWindow: 1_000_000,
  },
  "gemini-helium": {
    inputPerM: 1.5,
    cachedPerM: 0.075,
    outputPerM: 7.5,
    contextWindow: 1_000_000,
  },
  // Gemini 4 Hydrogen (curated + historical rows)
  "gemini-4-hydrogen": {
    inputPerM: 1.5,
    cachedPerM: 0.075,
    outputPerM: 7.5,
    contextWindow: 1_000_000,
  },
  "gemini-4-argon": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.8-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 12.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.8-flash": {
    // Introductory rate through Dec 31, 2026 (standard $1.50 / $0.15 / $7.50 starting Jan 1, 2027)
    inputPerM: 0.75,
    cachedPerM: 0.075,
    outputPerM: 3.75,
    contextWindow: 1_000_000,
  },
  "gemini-3.1-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 12.0,
    contextWindow: 1_000_000,
  },
  "gemini-3.1-flash": {
    inputPerM: 0.5,
    cachedPerM: 0.05,
    outputPerM: 3.0,
    contextWindow: 1_000_000,
  },
  "gemini-2.5-pro": {
    inputPerM: 1.25,
    cachedPerM: 0.125,
    outputPerM: 10.0,
    contextWindow: 1_000_000,
  },
  "gemini-2.5-flash": {
    inputPerM: 0.3,
    cachedPerM: 0.03,
    outputPerM: 2.5,
    contextWindow: 1_000_000,
  },

  // Vertex Claude (200K context window)
  "claude-opus-5-5": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-5-5": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 200_000,
  },
  "claude-opus-4-6": {
    inputPerM: 5.0,
    cachedPerM: 0.5,
    outputPerM: 25.0,
    contextWindow: 200_000,
  },
  "claude-opus-4-5": {
    inputPerM: 5.0,
    cachedPerM: 0.5,
    outputPerM: 25.0,
    contextWindow: 200_000,
  },
  "claude-opus-4": {
    inputPerM: 15.0,
    cachedPerM: 1.5,
    outputPerM: 75.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4-6": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4-5": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-sonnet-4": {
    inputPerM: 3.0,
    cachedPerM: 0.3,
    outputPerM: 15.0,
    contextWindow: 200_000,
  },
  "claude-haiku-4-5": {
    inputPerM: 1.0,
    cachedPerM: 0.1,
    outputPerM: 5.0,
    contextWindow: 200_000,
  },
  "claude-3-5-haiku": {
    inputPerM: 0.8,
    cachedPerM: 0.08,
    outputPerM: 4.0,
    contextWindow: 200_000,
  },

  // OpenAI & Vertex OpenAI
  "gpt-6.3-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.2-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.2-sol": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 1_050_000,
  },
  "gpt-6.1-terra": {
    inputPerM: 1.0,
    cachedPerM: 0.05,
    outputPerM: 5.0,
    contextWindow: 1_050_000,
  },
  "gpt-6-luna": {
    inputPerM: 0.1,
    cachedPerM: 0.01,
    outputPerM: 0.5,
    contextWindow: 1_050_000,
  },
  "gpt-5.4": {
    inputPerM: 2.5,
    cachedPerM: 0.25,
    outputPerM: 15.0,
    contextWindow: 1_050_000,
  },
  "gpt-5.3-codex": {
    inputPerM: 1.75,
    cachedPerM: 0.175,
    outputPerM: 14.0,
    contextWindow: 400_000,
  },
  "gpt-5": {
    inputPerM: 1.25,
    cachedPerM: 0.125,
    outputPerM: 10.0,
    contextWindow: 400_000,
  },
  "gpt-4.1": {
    inputPerM: 2.0,
    cachedPerM: 0.5,
    outputPerM: 8.0,
    contextWindow: 1_000_000,
  },
  "gpt-4o": {
    inputPerM: 2.5,
    cachedPerM: 1.25,
    outputPerM: 10.0,
    contextWindow: 128_000,
  },
  o3: {
    inputPerM: 2.0,
    cachedPerM: 0.5,
    outputPerM: 8.0,
    contextWindow: 200_000,
  },
  "o4-mini": {
    inputPerM: 1.1,
    cachedPerM: 0.275,
    outputPerM: 4.4,
    contextWindow: 200_000,
  },

  // Ollama Cloud (https://ollama.com/pricing standard published list rates)
  "kimi-k3.1-pro": {
    inputPerM: 2.0,
    cachedPerM: 0.2,
    outputPerM: 10.0,
    contextWindow: 1_048_576,
  },
  "glm-5.3": {
    inputPerM: 1.4,
    cachedPerM: 0.26,
    outputPerM: 4.4,
    contextWindow: 1_048_576,
  },
  "deepseek-v4-pro:0813": {
    inputPerM: 1.32,
    cachedPerM: 0.044,
    outputPerM: 3.96,
    contextWindow: 1_048_576,
  },
  hy4: {
    inputPerM: 0.834,
    cachedPerM: 0.042,
    outputPerM: 2.501,
    contextWindow: 1_048_576,
  },
  "muse-spark-open": {
    inputPerM: 1.25,
    cachedPerM: 0.15,
    outputPerM: 4.25,
    contextWindow: 1_048_576,
  },
  "mimo-v2.6-pro": {
    inputPerM: 0.435,
    cachedPerM: 0.0036,
    outputPerM: 0.87,
    contextWindow: 1_048_576,
  },
  "mistral-large-4": {
    inputPerM: 0.7,
    cachedPerM: 0.07,
    outputPerM: 2.1,
    contextWindow: 1_048_576,
  },
  "deepseek-v4.1-flash:1214": {
    inputPerM: 0.3,
    cachedPerM: 0.006,
    outputPerM: 1.2,
    contextWindow: 1_048_576,
  },
  "deepseek-v4.1-flash:1017": {
    inputPerM: 0.3,
    cachedPerM: 0.006,
    outputPerM: 1.2,
    contextWindow: 1_048_576,
  },
  "glm-5.3-flash": {
    inputPerM: 0.15,
    cachedPerM: 0.03,
    outputPerM: 0.5,
    contextWindow: 1_048_576,
  },
  "minimax-m3.1-flash": {
    inputPerM: 0.15,
    cachedPerM: 0.015,
    outputPerM: 0.6,
    contextWindow: 1_000_000,
  },
  "gemma4:31b": {
    inputPerM: 0.14,
    cachedPerM: 0.05,
    outputPerM: 0.4,
    contextWindow: 262_144,
  },
  "gpt-oss:120b": {
    inputPerM: 0.15,
    cachedPerM: 0.014,
    outputPerM: 0.6,
    contextWindow: 131_072,
  },

  // OpenRouter curated models (overridden by live /api/v1/models rates when loaded)
  "anthropic/claude-opus-5.5": {
    inputPerM: 4.0,
    cachedPerM: 0.2,
    outputPerM: 20.0,
    contextWindow: 1_000_000,
  },
  "anthropic/claude-sonnet-5.5": {
    inputPerM: 2.0,
    cachedPerM: 0.1,
    outputPerM: 10.0,
    contextWindow: 1_000_000,
  },
  "openai/gpt-6.3-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "openai/gpt-6.2-astra": {
    inputPerM: 8.0,
    cachedPerM: 0.4,
    outputPerM: 40.0,
    contextWindow: 1_050_000,
  },
  "google/gemini-4-neon": {
    inputPerM: 3.0,
    cachedPerM: 0.15,
    outputPerM: 15.0,
    contextWindow: 1_048_576,
  },
  "moonshotai/kimi-k3.1-pro": {
    inputPerM: 0.25,
    cachedPerM: 0.025,
    outputPerM: 8.1,
    contextWindow: 1_048_576,
  },
  "deepseek/deepseek-v4.1-flash-1214": {
    inputPerM: 0.1,
    cachedPerM: 0.002,
    outputPerM: 0.4,
    contextWindow: 1_048_576,
  },
  "deepseek/deepseek-v4.1-flash-1017": {
    inputPerM: 0.1,
    cachedPerM: 0.002,
    outputPerM: 0.4,
    contextWindow: 1_048_576,
  },
  "deepseek/deepseek-v4.1-flash": {
    inputPerM: 0.05,
    cachedPerM: 0.005,
    outputPerM: 0.48,
    contextWindow: 1_048_576,
  },
  "z-ai/glm-5.4": {
    inputPerM: 1.4,
    cachedPerM: 0.26,
    outputPerM: 4.4,
    contextWindow: 1_048_576,
  },
  "qwen/qwen4-max": {
    inputPerM: 1.42,
    cachedPerM: 0.142,
    outputPerM: 4.27,
    contextWindow: 1_000_000,
  },
};

export const OPENCODE_GO_LIST_PRICES: Readonly<Record<string, ModelListPrice>> = {
  "claude-haiku-5-5": { inputPerM: 0.1, cachedPerM: 0.01, cacheWritePerM: 0.125, outputPerM: 0.5, contextWindow: 1_000_000 },
  "qwen4-max": { inputPerM: 1.5, cachedPerM: 0.075, cacheWritePerM: 1.875, outputPerM: 4.5, contextWindow: 1_000_000 },
  "qwen3.8-max": { inputPerM: 2.0, cachedPerM: 0.25, cacheWritePerM: 2.5, outputPerM: 6.0, contextWindow: 1_000_000 },
  "qwen3.8-flash": { inputPerM: 0.15, cachedPerM: 0.016, cacheWritePerM: 0.2, outputPerM: 0.47, contextWindow: 1_000_000 },
  "qwen3.7-plus": { inputPerM: 0.4, cachedPerM: 0.04, cacheWritePerM: 0.5, outputPerM: 1.6, contextWindow: 1_000_000 },
  "minimax-m3": { inputPerM: 0.3, cachedPerM: 0.06, outputPerM: 1.2, contextWindow: 1_000_000 },
  "deepseek-v4.1-flash": { inputPerM: 0.15, cachedPerM: 0.003, outputPerM: 0.6, contextWindow: 1_000_000 },
  "deepseek-v4-pro": { inputPerM: 0.66, cachedPerM: 0.022, outputPerM: 1.98, contextWindow: 1_000_000 },
  "glm-5.4": { inputPerM: 1.4, cachedPerM: 0.26, outputPerM: 4.4, contextWindow: 1_000_000 },
  "glm-5.3": { inputPerM: 1.4, cachedPerM: 0.26, outputPerM: 4.4, contextWindow: 1_000_000 },
  "glm-5.3-flash": { inputPerM: 0.15, cachedPerM: 0.03, outputPerM: 0.5, contextWindow: 1_000_000 },
  "grok-4.7": { inputPerM: 2.0, cachedPerM: 0.5, outputPerM: 6.0, contextWindow: 500_000 },
  "gpt-6-luna": { inputPerM: 0.1, cachedPerM: 0.01, outputPerM: 0.5, contextWindow: 1_050_000 },
  "gpt-5.6-luna": { inputPerM: 0.2, cachedPerM: 0.02, outputPerM: 1.2, contextWindow: 1_050_000 },
  "kimi-k3.1-pro": { inputPerM: 2.0, cachedPerM: 0.2, outputPerM: 10.0, contextWindow: 1_048_576 },
  "kimi-k3": { inputPerM: 3.0, cachedPerM: 0.3, outputPerM: 15.0, contextWindow: 1_048_576 },
  "mimo-v2.6-pro": { inputPerM: 0.435, cachedPerM: 0.003625, outputPerM: 0.87, contextWindow: 1_048_576 },
  "mimo-v2.6-flash": { inputPerM: 0.14, cachedPerM: 0.0028, outputPerM: 0.28, contextWindow: 1_048_576 },
  "minimax-m4": { inputPerM: 0.8, cachedPerM: 0.05, outputPerM: 3.1, contextWindow: 1_000_000 },
  "minimax-m3.1-flash": { inputPerM: 0.15, cachedPerM: 0.015, outputPerM: 0.6, contextWindow: 1_000_000 },
  "hy4": { inputPerM: 0.834, cachedPerM: 0.042, outputPerM: 2.501, contextWindow: 1_048_576 },
  "hy4-flash": { inputPerM: 0.07, cachedPerM: 0.003, outputPerM: 0.281, contextWindow: 1_048_576 },
  "longcat-2.5": { inputPerM: 0.3, cachedPerM: 0.006, outputPerM: 1.2, contextWindow: 1_000_000 },
  "step-5": { inputPerM: 1.0, cachedPerM: 0.1, outputPerM: 2.7, contextWindow: 1_000_000 },
  "muse-spark-1.3-contributor": { inputPerM: 0.1, cachedPerM: 0.002, outputPerM: 0.2, contextWindow: 1_048_576 },
  "muse-spark-1.2-contributor": { inputPerM: 0.1, cachedPerM: 0.002, outputPerM: 0.2, contextWindow: 1_048_576 },
  "muse-ember-1.1-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 1_048_576 },
  "subq-savant-1.4-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 4_194_304 },
  "subq-savant-1.5": { inputPerM: 0.1, cachedPerM: 0.01, outputPerM: 0.5, contextWindow: 4_194_304 },
  "subq-savant-1.4": { inputPerM: 0.1, cachedPerM: 0.01, outputPerM: 0.5, contextWindow: 4_194_304 },
  "iceman-contributor-free": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 262_144 },
  "beam-contributor": { inputPerM: 0, cachedPerM: 0, outputPerM: 0, contextWindow: 1_048_576 },
};
