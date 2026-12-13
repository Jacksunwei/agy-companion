/** Static placeholder-model table and display-name fallbacks.
 * Extracted from pricing.ts to keep every ui/src file under 1,100 prod LOC. */

export const STATIC_PLACEHOLDER_MAP: Readonly<
  Record<number, { id: string; displayName: string }>
> = {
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
  "claude-opus-5-5": "Claude Opus 5.5",
  "claude-sonnet-5-5": "Claude Sonnet 5.5",
  "gpt-6.2-astra": "GPT-6.2 Astra",
  "gemini-2.5-flash": "Gemini 2.5 Flash",
  "gemini-pro-orchestrator": "Orchestrator (Carbon)",
  "gemini-pro-orchestrator-neon": "Orchestrator (Neon)",
  "gemini-pro-orchestrator-argon": "Orchestrator (Argon)",
};

export function lookupStaticPlaceholder(norm: string): { id: string; displayName: string } | null {
  const m = /^(?:model_placeholder_m)?(\d+)$/i.exec(norm.trim());
  if (!m) return null;
  const num = Number.parseInt(m[1], 10);
  return STATIC_PLACEHOLDER_MAP[num] ?? null;
}
