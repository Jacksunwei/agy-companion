use super::{CuratedOpenCodeGoModel, OpenCodeGoReasoningField};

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
        responses_api: false,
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
        responses_api: true,
    }
}

/// Durable curated OpenCode Go models served over OpenAI chat-completions or Responses API.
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
        "subq-savant-1.4-free",
        "SubQ Savant 1.4 (Free)",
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
    "glm-5.3",
    "kimi-k3",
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
        "subq-savant-1.4-free" => (
            Some("Subquadratic"),
            Some("Ultra-long-context multimodal reasoning model (free tier)."),
        ),
        "iceman-contributor-free" => (
            None,
            Some("Free contributor-tier chat model requiring training-data opt-in."),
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
        | "subq-savant-1.4-free" => &["low", "high", "max"],
        "deepseek-v4-pro" => &["high", "max"],
        "minimax-m4" | "minimax-m3.1-flash" | "step-5" | "beam-contributor" => {
            &["low", "medium", "high", "xhigh", "max"]
        }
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
        "subq-savant-1.4-free" => Some("high"),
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
        | "beam-contributor" => Some(&["auto", "none", "required", "tool"]),
        "kimi-k3.1-pro" | "kimi-k3" => Some(&["auto", "none", "required"]),
        "subq-savant-1.4-free" => Some(&["auto", "none"]),
        "glm-5.4" | "glm-5.3" | "glm-5.3-flash" | "minimax-m4" | "minimax-m3.1-flash"
        | "mimo-v2.6-pro" | "mimo-v2.6-flash" => Some(&["auto"]),
        _ => None,
    }
}
