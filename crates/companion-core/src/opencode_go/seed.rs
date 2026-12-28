use super::{
    CuratedOpenCodeGoModel, MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS, OpenCodeGoApi,
    OpenCodeGoReasoningField,
};

const fn m(
    id: &'static str,
    display_name: &'static str,
    context_window: u64,
    max_output_tokens: u64,
    supports_vision: bool,
    reasoning_field: OpenCodeGoReasoningField,
) -> CuratedOpenCodeGoModel {
    CuratedOpenCodeGoModel {
        id,
        display_name,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_field,
        reasoning_supported: true,
        api: OpenCodeGoApi::ChatCompletions,
    }
}

/// A curated model that OpenCode Go serves only through the Responses API.
const fn r(
    id: &'static str,
    display_name: &'static str,
    context_window: u64,
    max_output_tokens: u64,
    supports_vision: bool,
) -> CuratedOpenCodeGoModel {
    CuratedOpenCodeGoModel {
        id,
        display_name,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_field: OpenCodeGoReasoningField::None,
        reasoning_supported: true,
        api: OpenCodeGoApi::Responses,
    }
}

/// A curated model that OpenCode Go serves through the Anthropic Messages API.
const fn msg(
    id: &'static str,
    display_name: &'static str,
    context_window: u64,
    max_output_tokens: u64,
    supports_vision: bool,
) -> CuratedOpenCodeGoModel {
    CuratedOpenCodeGoModel {
        id,
        display_name,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_field: OpenCodeGoReasoningField::None,
        reasoning_supported: true,
        api: OpenCodeGoApi::Messages,
    }
}

/// Durable curated OpenCode Go models served over chat-completions, Responses, or Messages APIs.
pub const CURATED_OPENCODE_GO_MODELS: &[CuratedOpenCodeGoModel] = &[
    m(
        "glm-5.4",
        "GLM-5.4",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "kimi-k3.1-pro",
        "Kimi K3.1 Pro",
        1_048_576,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "deepseek-v4-pro",
        "DeepSeek V4 Pro",
        1_000_000,
        131_072,
        false,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "minimax-m4",
        "MiniMax M4",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "deepseek-v4.1-flash",
        "DeepSeek V4.1 Flash",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    r("gpt-6-luna", "GPT-6 Luna", 1_050_000, 128_000, true),
    r("grok-4.7", "Grok 4.7", 500_000, 131_072, true),
    r("gpt-5.6-luna", "GPT-5.6 Luna", 1_050_000, 128_000, true),
    m(
        "kimi-k3",
        "Kimi K3",
        1_048_576,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "glm-5.3",
        "GLM-5.3",
        1_000_000,
        131_072,
        false,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "glm-5.3-flash",
        "GLM-5.3 Flash",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "minimax-m3.1-flash",
        "MiniMax M3.1 Flash",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "mimo-v2.6-pro",
        "MiMo-V2.6 Pro",
        1_048_576,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "mimo-v2.6-flash",
        "MiMo-V2.6 Flash",
        1_048_576,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "hy4",
        "Hy4",
        1_048_576,
        65_536,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "hy4-flash",
        "Hy4 Flash",
        1_048_576,
        65_536,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "longcat-2.5",
        "LongCat-2.5",
        1_000_000,
        131_072,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "step-5",
        "Step 5",
        1_000_000,
        65_536,
        true,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    m(
        "beam-contributor",
        "Beam Contributor",
        1_048_576,
        131_072,
        false,
        OpenCodeGoReasoningField::ReasoningContent,
    ),
    r(
        "subq-savant-1.5",
        "SubQ Savant 1.5",
        4_194_304,
        131_072,
        true,
    ),
    r(
        "subq-savant-1.4",
        "SubQ Savant 1.4",
        4_194_304,
        131_072,
        true,
    ),
    m(
        "iceman-contributor-free",
        "Iceman (Free)",
        262_144,
        131_072,
        false,
        OpenCodeGoReasoningField::ReasoningDetails,
    ),
    msg(
        "claude-haiku-5-5",
        "Claude Haiku 5.5",
        1_000_000,
        128_000,
        true,
    ),
    msg("qwen4-max", "Qwen4 Max", 1_000_000, 131_072, true),
    msg("qwen3.8-max", "Qwen3.8 Max", 1_000_000, 131_072, true),
    msg("qwen3.8-flash", "Qwen3.8 Flash", 1_000_000, 131_072, true),
    msg("qwen3.7-plus", "Qwen3.7 Plus", 1_000_000, 65_536, true),
    msg("minimax-m3", "MiniMax-M3", 1_000_000, 131_072, true),
];

/// Popularity/capability priority order for OpenCode Go coding models (most-used flagships first).
pub(super) const OPENCODE_GO_POPULARITY_ORDER: &[&str] = &[
    "glm-5.4",
    "kimi-k3.1-pro",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "minimax-m4",
    "gpt-6-luna",
    "grok-4.7",
    "claude-haiku-5-5",
    "qwen4-max",
    "glm-5.3",
    "kimi-k3",
    "qwen3.8-max",
    "qwen3.8-flash",
    "qwen3.7-plus",
    "minimax-m3",
    "glm-5.3-flash",
    "minimax-m3.1-flash",
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
    "hy4",
    "hy4-flash",
    "step-5",
    "longcat-2.5",
    "gpt-5.6-luna",
];

/// Built-in `(publisher, description)` fallback metadata for curated models so tooltips remain
/// complete before the live `/v1/models` catalog finishes refreshing.
pub(super) fn seed_model_metadata(
    upstream_id: &str,
) -> (Option<&'static str>, Option<&'static str>) {
    match upstream_id.to_ascii_lowercase().as_str() {
        "glm-5.4" => (
            Some("Z.ai"),
            Some("Flagship multimodal coding and structured reasoning model."),
        ),
        "kimi-k3.1-pro" => (
            Some("Moonshot AI"),
            Some("Flagship agentic coding and long-horizon reasoning model."),
        ),
        "deepseek-v4-pro" => (
            Some("DeepSeek"),
            Some("Deep reasoning and multi-file engineering model."),
        ),
        "minimax-m4" => (
            Some("MiniMax"),
            Some("Flagship multimodal reasoning and agentic coding model."),
        ),
        "deepseek-v4.1-flash" => (
            Some("DeepSeek"),
            Some("Fast multimodal reasoning and iterative coding model."),
        ),
        "kimi-k3" => (
            Some("Moonshot AI"),
            Some("Multimodal reasoning model for coding and long-context workflows."),
        ),
        "glm-5.3" => (
            Some("Z.ai"),
            Some("High-capability coding and structured reasoning flagship model."),
        ),
        "glm-5.3-flash" => (
            Some("Z.ai"),
            Some("Fast multimodal reasoning model for interactive editing."),
        ),
        "minimax-m3.1-flash" => (
            Some("MiniMax"),
            Some("Low-latency multimodal model for quick edits and tool runs."),
        ),
        "mimo-v2.6-pro" => (
            Some("Xiaomi"),
            Some("High-throughput multimodal reasoning and coding model."),
        ),
        "mimo-v2.6-flash" => (
            Some("Xiaomi"),
            Some("Fast multimodal model for responsive coding and tool use."),
        ),
        "hy4" => (
            Some("Tencent"),
            Some("Multimodal coding and general reasoning flagship."),
        ),
        "hy4-flash" => (
            Some("Tencent"),
            Some("Fast multimodal reasoning model for everyday coding tasks."),
        ),
        "longcat-2.5" => (
            Some("Meituan"),
            Some("Long-context multimodal model for coding and analysis."),
        ),
        "step-5" => (
            Some("StepFun"),
            Some("Multimodal long-context model for coding and reasoning."),
        ),
        "beam-contributor" => (
            Some("Reflection"),
            Some("Contributor-tier reasoning model requiring training-data opt-in."),
        ),
        "grok-4.7" => (
            Some("xAI"),
            Some("Frontier multimodal model for long-running agents, coding, and visual work."),
        ),
        "gpt-6-luna" => (
            Some("OpenAI"),
            Some("Efficient high-volume OpenAI reasoning and coding model."),
        ),
        "gpt-5.6-luna" => (
            Some("OpenAI"),
            Some("Cost-efficient GPT-5.6 reasoning model for fast, high-volume workloads."),
        ),
        "subq-savant-1.5" | "subq-savant-1.4" => (
            Some("Subquadratic"),
            Some("Long-context multimodal reasoning model supporting up to 4M tokens."),
        ),
        "iceman-contributor-free" => (
            None,
            Some("Free contributor-tier chat model requiring training-data opt-in."),
        ),
        "claude-haiku-5-5" => (
            Some("Anthropic"),
            Some(
                "Fast Anthropic coding and reasoning model with adaptive thinking and PDF support.",
            ),
        ),
        "qwen4-max" => (
            Some("Alibaba"),
            Some("Flagship Alibaba coding and reasoning model with extended thinking budget."),
        ),
        "qwen3.8-max" => (
            Some("Alibaba"),
            Some(
                "High-capability Alibaba coding and reasoning model with explicit thinking budget.",
            ),
        ),
        "qwen3.8-flash" => (
            Some("Alibaba"),
            Some("Fast Alibaba coding and reasoning model for responsive tool use."),
        ),
        "qwen3.7-plus" => (
            Some("Alibaba"),
            Some("Balanced Alibaba coding model with configurable thinking budget."),
        ),
        "minimax-m3" => (
            Some("MiniMax"),
            Some("General-purpose MiniMax coding model with toggleable reasoning."),
        ),
        _ => (None, None),
    }
}

/// Built-in `reasoning_effort` values (OpenCode Go `/v1/models` `capabilities.reasoning.effort`)
/// for the fallback catalog.
pub(super) fn seed_reasoning_efforts(upstream_id: &str) -> &'static [&'static str] {
    match upstream_id.to_ascii_lowercase().as_str() {
        "glm-5.4"
        | "kimi-k3.1-pro"
        | "deepseek-v4.1-flash"
        | "glm-5.3"
        | "glm-5.3-flash"
        | "subq-savant-1.5"
        | "subq-savant-1.4" => &["low", "high", "max"],
        "deepseek-v4-pro" => &["high", "max"],
        "minimax-m4" | "minimax-m3.1-flash" | "step-5" | "beam-contributor"
        | "claude-haiku-5-5" => &["low", "medium", "high", "xhigh", "max"],
        "qwen4-max" => &["low", "high", "xhigh"],
        "qwen3.8-max" | "qwen3.8-flash" => &["low", "medium", "xhigh"],
        "kimi-k3" => &["max"],
        "hy4" | "hy4-flash" => &["none", "high"],
        "grok-4.7" => &["low", "medium", "high", "xhigh"],
        "gpt-6-luna" | "gpt-5.6-luna" => &["none", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    }
}

/// Built-in upstream default reasoning effort for the fallback catalog.
pub(super) fn seed_default_effort(upstream_id: &str) -> Option<&'static str> {
    match upstream_id.to_ascii_lowercase().as_str() {
        "kimi-k3.1-pro" | "minimax-m4" => Some("max"),
        "subq-savant-1.5" | "subq-savant-1.4" => Some("high"),
        _ => None,
    }
}

/// Built-in `capabilities.tools.choice` values for the fallback catalog (`None` = pass-through).
pub(super) fn seed_tool_choices(upstream_id: &str) -> Option<&'static [&'static str]> {
    match upstream_id.to_ascii_lowercase().as_str() {
        "grok-4.7"
        | "gpt-6-luna"
        | "gpt-5.6-luna"
        | "deepseek-v4.1-flash"
        | "deepseek-v4-pro"
        | "beam-contributor"
        | "claude-haiku-5-5" => Some(&["auto", "none", "required", "tool"]),
        "qwen4-max" | "qwen3.8-max" | "qwen3.8-flash" | "qwen3.7-plus" => {
            Some(&["auto", "none", "tool"])
        }
        "kimi-k3.1-pro" | "kimi-k3" => Some(&["auto", "none", "required"]),
        "subq-savant-1.5" | "subq-savant-1.4" => Some(&["auto", "none"]),
        "glm-5.4" | "glm-5.3" | "glm-5.3-flash" | "minimax-m4" | "minimax-m3.1-flash"
        | "minimax-m3" | "mimo-v2.6-pro" | "mimo-v2.6-flash" => Some(&["auto"]),
        _ => None,
    }
}

pub(super) struct SeedCapabilities {
    pub reasoning_toggle: bool,
    pub reasoning_budget_supported: bool,
    pub reasoning_budget_max: Option<u64>,
    pub supports_temperature: bool,
    pub supports_top_p: bool,
    pub supports_top_k: bool,
    pub supports_pdf: bool,
    pub supports_explicit_cache: bool,
}

pub(super) fn seed_capabilities(upstream_id: &str) -> SeedCapabilities {
    let default = SeedCapabilities {
        reasoning_toggle: false,
        reasoning_budget_supported: false,
        reasoning_budget_max: None,
        supports_temperature: true,
        supports_top_p: true,
        supports_top_k: true,
        supports_pdf: false,
        supports_explicit_cache: false,
    };
    match upstream_id.to_ascii_lowercase().as_str() {
        "claude-haiku-5-5" => SeedCapabilities {
            reasoning_toggle: true,
            supports_temperature: false,
            supports_top_p: false,
            supports_top_k: false,
            supports_pdf: true,
            supports_explicit_cache: true,
            ..default
        },
        "qwen4-max" | "qwen3.8-max" | "qwen3.7-plus" => SeedCapabilities {
            reasoning_toggle: true,
            reasoning_budget_supported: true,
            reasoning_budget_max: Some(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS),
            supports_explicit_cache: true,
            ..default
        },
        "qwen3.8-flash" => SeedCapabilities {
            reasoning_toggle: true,
            reasoning_budget_supported: true,
            reasoning_budget_max: None,
            supports_explicit_cache: true,
            ..default
        },
        "subq-savant-1.5" | "subq-savant-1.4" => SeedCapabilities {
            supports_temperature: false,
            supports_top_k: false,
            supports_pdf: true,
            ..default
        },
        "minimax-m3" => SeedCapabilities {
            reasoning_toggle: true,
            supports_top_k: false,
            ..default
        },
        _ => default,
    }
}
