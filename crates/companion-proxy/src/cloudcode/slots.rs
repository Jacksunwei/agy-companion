use std::collections::{HashMap, HashSet};

use companion_core::{
    CURATED_CODEX_MODELS, CURATED_OLLAMA_MODELS, CURATED_OPENROUTER_MODELS, CustomEndpointConfig,
    LocalOllamaModelInfo, OllamaThinkingSupport, OpenRouterReasoningEffort, RoutingEffort,
    find_curated_ollama_model, find_curated_openrouter_model, is_codex_model, is_ollama_model,
    is_opencode_go_model, is_supported_gemini_model, model_capability_sort_key,
    normalize_ollama_config_model_id, normalize_openrouter_config_model_id,
    opencode_go_picker_efforts, opencode_go_upstream_model, validate_custom_endpoint_id,
    validate_custom_endpoint_model_slug, validate_custom_model_id, validate_ollama_local_model_id,
    validate_openrouter_config_model_id,
};
use serde_json::{Map, Value};

// Dedicated custom placeholder enum range in Antigravity (MODEL_PLACEHOLDER_M334..=M399).
const PLACEHOLDER_ENUM_START: u32 = 334;
const PLACEHOLDER_ENUM_END: u32 = 399;
const PLACEHOLDER_ENUM_COUNT: u32 = PLACEHOLDER_ENUM_END - PLACEHOLDER_ENUM_START + 1;

// Disjoint OpenRouter placeholder enum band (MODEL_PLACEHOLDER_M700..=M799, 100 slots):
// - M700..=M759 (60 slots): pinned curated OpenRouter models & effort variants.
// - M760..=M799 (40 slots): deterministic FNV-1a hashed dynamic/user-added OpenRouter models.
// Leaves M334..=M399 completely untouched (zero shift to Gemini/Codex/Ollama) and preserves an
// 18-slot safety buffer (M682..=M699) above known Antigravity built-ins.
pub(super) const OPENROUTER_ENUM_START: u32 = 700;
pub(super) const OPENROUTER_CURATED_END: u32 = 759;
pub(super) const OPENROUTER_DYNAMIC_START: u32 = 760;
pub(super) const OPENROUTER_ENUM_END: u32 = 799;
const OPENROUTER_CURATED_SPAN: u32 = OPENROUTER_CURATED_END - OPENROUTER_ENUM_START + 1;
const OPENROUTER_DYNAMIC_SPAN: u32 = OPENROUTER_ENUM_END - OPENROUTER_DYNAMIC_START + 1;

// Disjoint OpenCode Go placeholder enum band (MODEL_PLACEHOLDER_M800..=M899, 100 slots), right
// after the OpenRouter band. OpenCode Go mirrors a live upstream catalog (dozens of models, each
// effort variant taking one slot), so it gets its own band instead of competing with the
// curated Gemini/Codex/Ollama slots in M334..=M399. Slots are FNV-1a hashed per variant key with
// linear probing, so a model keeps its enum across catalog refreshes.
pub(super) const OPENCODE_GO_ENUM_START: u32 = 800;
pub(super) const OPENCODE_GO_ENUM_END: u32 = 899;
const OPENCODE_GO_ENUM_SPAN: u32 = OPENCODE_GO_ENUM_END - OPENCODE_GO_ENUM_START + 1;

// Disjoint Local Ollama placeholder enum band (MODEL_PLACEHOLDER_M900..=M999, 100 slots),
// immediately above OpenCode Go (`M800..=M899`). Keeps existing Gemini/Codex/Ollama Cloud
// (`M334..=M399`), OpenRouter (`M700..=M799`), and OpenCode Go (`M800..=M899`) bindings immutable.
pub(super) const OLLAMA_LOCAL_ENUM_START: u32 = 900;
pub(super) const OLLAMA_LOCAL_ENUM_END: u32 = 999;
const OLLAMA_LOCAL_ENUM_SPAN: u32 = OLLAMA_LOCAL_ENUM_END - OLLAMA_LOCAL_ENUM_START + 1;

// Disjoint Gemini Helium placeholder enum band (MODEL_PLACEHOLDER_M1000..=M1099, 100 slots),
// immediately above Local Ollama (`M900..=M999`). Pinned preferred offsets 0..=3 place curated
// Helium variants at M1000..=M1003 when free while staying clear of built-ins (`M400..=M681`),
// the safety buffer (`M682..=M699`), and the unchanged `M334..=M399` budget.
const GEMINI_HELIUM_ENUM_START: u32 = 1000;
const GEMINI_HELIUM_ENUM_END: u32 = 1099;
const GEMINI_HELIUM_ENUM_SPAN: u32 = GEMINI_HELIUM_ENUM_END - GEMINI_HELIUM_ENUM_START + 1;
const GEMINI_HELIUM_SLOT_TABLE: &[(&str, u32)] = &[
    ("gemini-helium-low", 0),
    ("gemini-helium-medium", 1),
    ("gemini-helium-high", 2),
    ("gemini-helium-xhigh", 3),
];

// Disjoint Ollama Cloud `Levels { allow_disable: true }` Off placeholder band
// (`MODEL_PLACEHOLDER_M1100..=M1199`, 100 slots), immediately above Gemini Helium
// (`M1000..=M1099`). Keeps every existing `M334..=M395` curated slot and all 4 `M396..=M399`
// dynamic Ollama Cloud slots completely unshifted.
const OLLAMA_OFF_ENUM_START: u32 = 1100;
const OLLAMA_OFF_ENUM_END: u32 = 1199;
const OLLAMA_OFF_ENUM_SPAN: u32 = OLLAMA_OFF_ENUM_END - OLLAMA_OFF_ENUM_START + 1;
const OLLAMA_OFF_SLOT_TABLE: &[(&str, u32)] = &[
    ("kimi-k3.1-pro-off", 0),
    ("deepseek-v4.1-flash-off", 1),
    ("deepseek-v4-pro:0813-off", 2),
    ("muse-spark-open-off", 3),
];

// Disjoint Custom OpenAI-compatible placeholder enum band (`MODEL_PLACEHOLDER_M1200..=M1299`,
// 100 slots), immediately above Ollama Off (`M1100..=M1199`). Keeps every existing band
// `M334..=M1199` 100% immutable.
pub(super) const CUSTOM_OPENAI_ENUM_START: u32 = 1200;
pub(super) const CUSTOM_OPENAI_ENUM_END: u32 = 1299;
const CUSTOM_OPENAI_ENUM_SPAN: u32 = CUSTOM_OPENAI_ENUM_END - CUSTOM_OPENAI_ENUM_START + 1;

fn is_ollama_off_band_key(variant_key: &str) -> bool {
    OLLAMA_OFF_SLOT_TABLE
        .iter()
        .any(|(key, _)| *key == variant_key)
}

fn ollama_main_band_slot_count(model_id: &str) -> usize {
    let variants = ollama_variants_for_model(model_id);
    if variants.is_empty() {
        1
    } else {
        variants
            .iter()
            .filter(|v| !is_ollama_off_band_key(&format!("{model_id}-{}", v.suffix)))
            .count()
            .max(1)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ThinkingVariant {
    pub(super) suffix: &'static str,
    // Must match Antigravity UI EFFORT_LABEL_RE: low|medium|high|xhigh|max (case-insensitive)
    // so variants collapse into a single row with the native "Thinking effort" secondary menu.
    pub(super) label_effort: &'static str,
    // Matches Antigravity EFFORT_LABELS for groupedModels metadata.
    pub(super) grouped_display_name: &'static str,
    pub(super) supports_thinking: bool,
    pub(super) thinking_level: Option<i32>,
}

// Values match Antigravity defaultmodels/gemini_models.go & genaisdk.toGenaiThinkingLevel:
// Low = 1, Medium = 2, High = 3, Max = 6, XHigh = 7.
const MINIMAL_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "minimal",
    label_effort: "Minimal",
    grouped_display_name: "Minimal",
    supports_thinking: true,
    thinking_level: Some(1),
};

const LOW_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "low",
    label_effort: "Low",
    grouped_display_name: "Low",
    supports_thinking: true,
    thinking_level: Some(1),
};

const MEDIUM_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "medium",
    label_effort: "Medium",
    grouped_display_name: "Medium",
    supports_thinking: true,
    thinking_level: Some(2),
};

const HIGH_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "high",
    label_effort: "High",
    grouped_display_name: "High",
    supports_thinking: true,
    thinking_level: Some(3),
};

const MAX_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "max",
    label_effort: "Max",
    grouped_display_name: "Max",
    supports_thinking: true,
    thinking_level: Some(6),
};

const XHIGH_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "xhigh",
    label_effort: "XHigh",
    grouped_display_name: "Extra",
    supports_thinking: true,
    thinking_level: Some(7),
};

const OFF_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "off",
    label_effort: "Off",
    grouped_display_name: "Off",
    supports_thinking: false,
    thinking_level: None,
};

const ON_VARIANT: ThinkingVariant = ThinkingVariant {
    suffix: "on",
    label_effort: "On",
    grouped_display_name: "On",
    supports_thinking: true,
    thinking_level: None,
};

const STANDARD_GEMINI_LEVELS: &[ThinkingVariant] = &[LOW_VARIANT, MEDIUM_VARIANT, HIGH_VARIANT];

const XHIGH_GEMINI_LEVELS: &[ThinkingVariant] =
    &[LOW_VARIANT, MEDIUM_VARIANT, HIGH_VARIANT, XHIGH_VARIANT];

const OLLAMA_LOW_MED_HIGH_MAX_LEVELS: &[ThinkingVariant] =
    &[LOW_VARIANT, MEDIUM_VARIANT, HIGH_VARIANT, MAX_VARIANT];

const OLLAMA_OFF_LOW_MED_HIGH_MAX_LEVELS: &[ThinkingVariant] = &[
    OFF_VARIANT,
    LOW_VARIANT,
    MEDIUM_VARIANT,
    HIGH_VARIANT,
    MAX_VARIANT,
];

const OLLAMA_LOW_HIGH_MAX_LEVELS: &[ThinkingVariant] = &[LOW_VARIANT, HIGH_VARIANT, MAX_VARIANT];

const OLLAMA_OFF_LOW_HIGH_MAX_LEVELS: &[ThinkingVariant] =
    &[OFF_VARIANT, LOW_VARIANT, HIGH_VARIANT, MAX_VARIANT];

const OLLAMA_OFF_XHIGH_GEMINI_LEVELS: &[ThinkingVariant] = &[
    OFF_VARIANT,
    LOW_VARIANT,
    MEDIUM_VARIANT,
    HIGH_VARIANT,
    XHIGH_VARIANT,
];

const OLLAMA_OFF_STANDARD_GEMINI_LEVELS: &[ThinkingVariant] =
    &[OFF_VARIANT, LOW_VARIANT, MEDIUM_VARIANT, HIGH_VARIANT];

const OLLAMA_OFF_ON_LEVELS: &[ThinkingVariant] = &[OFF_VARIANT, ON_VARIANT];

const OPENROUTER_MED_HIGH_LEVELS: &[ThinkingVariant] = &[MEDIUM_VARIANT, HIGH_VARIANT];

// Canonical collision-free preferred offsets inside M700..=M759 for curated OpenRouter models.
// Offsets are relative to OPENROUTER_ENUM_START (700) so persisted bindings never shift:
// - 0..=18  (M700..=M718): reserved legacy curated OpenRouter slots (kept untouched).
// - 19..=46 (M719..=M746): current 8 curated OpenRouter models (plus reserved legacy gpt-6.2-astra at M726..=M729 and deepseek/deepseek-v4.1-flash at M735..=M736).
const OPENROUTER_CURATED_SLOT_TABLE: &[(&str, u32)] = &[
    // Legacy anthropic/claude-opus-4.6 (M700..=M703, reserved)
    ("anthropic/claude-opus-4.6-low", 0),
    ("anthropic/claude-opus-4.6-medium", 1),
    ("anthropic/claude-opus-4.6-high", 2),
    ("anthropic/claude-opus-4.6-xhigh", 3),
    // Legacy anthropic/claude-sonnet-4.6 (M704..=M706, reserved)
    ("anthropic/claude-sonnet-4.6-low", 4),
    ("anthropic/claude-sonnet-4.6-medium", 5),
    ("anthropic/claude-sonnet-4.6-high", 6),
    // Legacy openai/gpt-5.4 (M707..=M710, reserved)
    ("openai/gpt-5.4-low", 7),
    ("openai/gpt-5.4-medium", 8),
    ("openai/gpt-5.4-high", 9),
    ("openai/gpt-5.4-xhigh", 10),
    // Legacy google/gemini-3.1-pro-preview (M711..=M713, reserved)
    ("google/gemini-3.1-pro-preview-low", 11),
    ("google/gemini-3.1-pro-preview-medium", 12),
    ("google/gemini-3.1-pro-preview-high", 13),
    // Legacy deepseek/deepseek-r1 (M714..=M715, reserved)
    ("deepseek/deepseek-r1-medium", 14),
    ("deepseek/deepseek-r1-high", 15),
    // Legacy single-variant curated OpenRouter models (M716..=M718, reserved)
    ("deepseek/deepseek-v3.2", 16),
    ("qwen/qwen3-coder", 17),
    ("meta-llama/llama-4-maverick", 18),
    // anthropic/claude-opus-5.5 (M719..=M722)
    ("anthropic/claude-opus-5.5-low", 19),
    ("anthropic/claude-opus-5.5-medium", 20),
    ("anthropic/claude-opus-5.5-high", 21),
    ("anthropic/claude-opus-5.5-xhigh", 22),
    // anthropic/claude-sonnet-5.5 (M723..=M725)
    ("anthropic/claude-sonnet-5.5-low", 23),
    ("anthropic/claude-sonnet-5.5-medium", 24),
    ("anthropic/claude-sonnet-5.5-high", 25),
    // Legacy openai/gpt-6.2-astra (M726..=M729, reserved)
    ("openai/gpt-6.2-astra-low", 26),
    ("openai/gpt-6.2-astra-medium", 27),
    ("openai/gpt-6.2-astra-high", 28),
    ("openai/gpt-6.2-astra-xhigh", 29),
    // google/gemini-4-neon (M730..=M732)
    ("google/gemini-4-neon-low", 30),
    ("google/gemini-4-neon-medium", 31),
    ("google/gemini-4-neon-high", 32),
    // moonshotai/kimi-k3.1-pro (M733..=M734)
    ("moonshotai/kimi-k3.1-pro-medium", 33),
    ("moonshotai/kimi-k3.1-pro-high", 34),
    // Legacy deepseek/deepseek-v4.1-flash (M735..=M736, reserved)
    ("deepseek/deepseek-v4.1-flash-medium", 35),
    ("deepseek/deepseek-v4.1-flash-high", 36),
    // z-ai/glm-5.4 (M737..=M738)
    ("z-ai/glm-5.4-medium", 37),
    ("z-ai/glm-5.4-high", 38),
    // qwen/qwen4-max (M739..=M740)
    ("qwen/qwen4-max-medium", 39),
    ("qwen/qwen4-max-high", 40),
    // openai/gpt-6.3-astra (M741..=M744)
    ("openai/gpt-6.3-astra-low", 41),
    ("openai/gpt-6.3-astra-medium", 42),
    ("openai/gpt-6.3-astra-high", 43),
    ("openai/gpt-6.3-astra-xhigh", 44),
    // deepseek/deepseek-v4.1-flash-1214 (M745..=M746, reserved)
    ("deepseek/deepseek-v4.1-flash-1214-medium", 45),
    ("deepseek/deepseek-v4.1-flash-1214-high", 46),
    // Canonical deepseek-v4.1-flash (M747..=M748)
    ("deepseek-v4.1-flash-medium", 47),
    ("deepseek-v4.1-flash-high", 48),
];

// Canonical collision-free preferred offsets for all 62 curated slots:
// - Gemini (0..=16 -> M334..=M350, 17 slots): unchanged so persisted Gemini enum bindings never shift.
// - Codex  (17..=30 -> M351..=M364, 14 slots): unchanged so persisted Codex enum bindings never shift.
// - Ollama base/default (31..=42 -> M365..=M376, 12 slots): unchanged so existing M365..=M376
//   bindings stay pinned to each curated Ollama model's default effort (On for Bool, base for None).
// - Ollama extra effort (43..=58 -> M377..=M392, 16 slots): non-default effort variants for
//   Levels-capable curated Ollama models.
// - Ollama Bool Off (59..=61 -> M393..=M395, 3 slots): Off variants for Bool-capable curated
//   Ollama models, leaving M396..=M399 (4 slots) for dynamic Ollama models.
// Allocated in fixed canonical order independent of `default_model` so changing the default
// model never shifts persisted chat model enum bindings.
const CURATED_SLOT_TABLE: &[(&str, u32)] = &[
    // Gemini curated range (0..=16 -> M334..=M350)
    ("gemini-4-hydrogen-low", 0),
    ("gemini-4-hydrogen-medium", 1),
    ("gemini-4-hydrogen-high", 2),
    ("gemini-4-hydrogen-xhigh", 3),
    ("gemini-4-argon-low", 4),
    ("gemini-4-argon-medium", 5),
    ("gemini-4-argon-high", 6),
    ("gemini-4-neon-low", 7),
    ("gemini-4-neon-medium", 8),
    ("gemini-4-neon-high", 9),
    ("gemini-4-neon-xhigh", 10),
    ("gemini-4-carbon-low", 11),
    ("gemini-4-carbon-medium", 12),
    ("gemini-4-carbon-high", 13),
    ("gemini-3.8-flash-low", 14),
    ("gemini-3.8-flash-medium", 15),
    ("gemini-3.8-flash-high", 16),
    // OpenAI Codex curated range (17..=30 -> M351..=M364)
    ("gpt-6.3-astra-low", 17),
    ("gpt-6.3-astra-medium", 18),
    ("gpt-6.3-astra-high", 19),
    ("gpt-6.3-astra-xhigh", 20),
    ("gpt-6.2-sol-low", 21),
    ("gpt-6.2-sol-medium", 22),
    ("gpt-6.2-sol-high", 23),
    ("gpt-6.2-sol-xhigh", 24),
    ("gpt-6.1-terra-low", 25),
    ("gpt-6.1-terra-medium", 26),
    ("gpt-6.1-terra-high", 27),
    ("gpt-6-luna-low", 28),
    ("gpt-6-luna-medium", 29),
    ("gpt-6-luna-high", 30),
    // Ollama Cloud curated default/base range (31..=42 -> M365..=M376)
    ("kimi-k3.1-pro-max", 31),
    ("glm-5.3-max", 32),
    ("deepseek-v4-pro:0813-low", 33),
    ("hy4-on", 34),
    ("muse-spark-open-xhigh", 35),
    ("mimo-v2.6-pro-on", 36),
    ("mistral-large-4", 37),
    ("deepseek-v4.1-flash-high", 38),
    ("glm-5.3-flash-max", 39),
    ("minimax-m3.1-flash", 40),
    ("gemma4:31b-on", 41),
    ("gpt-oss:120b-medium", 42),
    // Ollama Cloud curated non-default effort range (43..=58 -> M377..=M392)
    ("kimi-k3.1-pro-low", 43),
    ("kimi-k3.1-pro-medium", 44),
    ("kimi-k3.1-pro-high", 45),
    ("glm-5.3-low", 46),
    ("glm-5.3-high", 47),
    ("deepseek-v4-pro:0813-high", 48),
    ("deepseek-v4-pro:0813-max", 49),
    ("muse-spark-open-low", 50),
    ("muse-spark-open-medium", 51),
    ("muse-spark-open-high", 52),
    ("deepseek-v4.1-flash-low", 53),
    ("deepseek-v4.1-flash-max", 54),
    ("glm-5.3-flash-low", 55),
    ("glm-5.3-flash-high", 56),
    ("gpt-oss:120b-low", 57),
    ("gpt-oss:120b-high", 58),
    // Ollama Cloud curated Bool Off range (59..=61 -> M393..=M395)
    ("hy4-off", 59),
    ("mimo-v2.6-pro-off", 60),
    ("gemma4:31b-off", 61),
];

pub(super) fn variants_for_model(model_id: &str) -> &'static [ThinkingVariant] {
    match model_id {
        "gemini-helium" | "gemini-4-hydrogen" | "gemini-4-neon" | "gpt-6.3-astra"
        | "gpt-6.2-astra" | "gpt-6.2-sol" => XHIGH_GEMINI_LEVELS,
        _ => STANDARD_GEMINI_LEVELS,
    }
}

pub(super) fn is_gemini_helium_model(model_id: &str) -> bool {
    model_id == "gemini-helium"
}

pub(super) fn ollama_variants_for_model(model_id: &str) -> &'static [ThinkingVariant] {
    let Some(curated) = find_curated_ollama_model(model_id) else {
        return &[];
    };
    ollama_variants_for_thinking_support(curated.thinking)
}

pub(super) fn ollama_default_thinking_suffix(model_id: &str) -> Option<&'static str> {
    let curated = find_curated_ollama_model(model_id)?;
    ollama_default_thinking_suffix_for_support(curated.thinking)
}

fn ollama_variants_for_thinking_support(
    support: OllamaThinkingSupport,
) -> &'static [ThinkingVariant] {
    match support {
        OllamaThinkingSupport::Levels {
            values,
            allow_disable,
            ..
        } => match (values, allow_disable) {
            (["low", "medium", "high", "max"], true) => OLLAMA_OFF_LOW_MED_HIGH_MAX_LEVELS,
            (["low", "medium", "high", "max"], false) => OLLAMA_LOW_MED_HIGH_MAX_LEVELS,
            (["low", "high", "max"], true) => OLLAMA_OFF_LOW_HIGH_MAX_LEVELS,
            (["low", "high", "max"], false) => OLLAMA_LOW_HIGH_MAX_LEVELS,
            (["low", "medium", "high", "xhigh"], true) => OLLAMA_OFF_XHIGH_GEMINI_LEVELS,
            (["low", "medium", "high", "xhigh"], false) => XHIGH_GEMINI_LEVELS,
            (["low", "medium", "high"], true) => OLLAMA_OFF_STANDARD_GEMINI_LEVELS,
            (["low", "medium", "high"], false) => STANDARD_GEMINI_LEVELS,
            _ => &[],
        },
        OllamaThinkingSupport::Bool { .. } => OLLAMA_OFF_ON_LEVELS,
        OllamaThinkingSupport::None => &[],
    }
}

fn ollama_default_thinking_suffix_for_support(
    support: OllamaThinkingSupport,
) -> Option<&'static str> {
    match support {
        OllamaThinkingSupport::Levels {
            values, default, ..
        } => {
            if values.contains(&default) {
                Some(default)
            } else if values.contains(&"medium") {
                Some("medium")
            } else if values.contains(&"high") {
                Some("high")
            } else {
                values.first().copied()
            }
        }
        OllamaThinkingSupport::Bool { default } => Some(if default { "on" } else { "off" }),
        OllamaThinkingSupport::None => None,
    }
}

pub(super) fn ollama_local_variants_for_model(
    meta: Option<&LocalOllamaModelInfo>,
) -> &'static [ThinkingVariant] {
    let Some(info) = meta else {
        return &[];
    };
    ollama_variants_for_thinking_support(info.thinking_support())
}

pub(super) fn ollama_local_default_thinking_suffix(
    meta: Option<&LocalOllamaModelInfo>,
) -> Option<&'static str> {
    let info = meta?;
    ollama_default_thinking_suffix_for_support(info.thinking_support())
}

pub(super) fn select_ollama_local_models(ollama_local_models: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut selected: Vec<String> = Vec::new();
    for raw in ollama_local_models {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && validate_ollama_local_model_id(trimmed).is_ok()
            && seen.insert(trimmed.to_string())
        {
            selected.push(trimmed.to_string());
        }
    }
    selected
}

fn ollama_local_slot_keys(
    model_id: &str,
    local_metadata: &HashMap<String, LocalOllamaModelInfo>,
) -> Vec<String> {
    let variants = ollama_local_variants_for_model(local_metadata.get(model_id));
    if variants.is_empty() {
        vec![model_id.to_string()]
    } else {
        variants
            .iter()
            .map(|variant| format!("{model_id}-{}", variant.suffix))
            .collect()
    }
}

/// Assigns deterministic placeholder enums for Local Ollama models inside `M900..=M999`:
/// - Models are admitted atomically in configured order (all effort variants or none).
/// - Each slot key hashes via FNV-1a with linear probing over `M900..=M999`, never colliding
///   with any enum already present in `used_enums`.
pub(super) fn assign_ollama_local_placeholder_enums(
    selected_models: &[String],
    local_metadata: &HashMap<String, LocalOllamaModelInfo>,
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut remaining_slots = (OLLAMA_LOCAL_ENUM_START..=OLLAMA_LOCAL_ENUM_END)
        .filter(|n| !used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();
    let mut admitted_keys: Vec<String> = Vec::new();
    for model_id in selected_models {
        let keys = ollama_local_slot_keys(model_id, local_metadata);
        if keys.len() <= remaining_slots {
            remaining_slots -= keys.len();
            admitted_keys.extend(keys);
        } else {
            tracing::warn!(
                model = %model_id,
                needed_slots = keys.len(),
                free_slots = remaining_slots,
                "Local Ollama picker slot band is full; model not shown"
            );
        }
    }
    admitted_keys.sort();
    admitted_keys.dedup();

    let mut used = used_enums.clone();
    let mut assigned = HashMap::with_capacity(admitted_keys.len());
    for key in admitted_keys {
        let preferred = (fnv1a_64(key.as_bytes()) % u64::from(OLLAMA_LOCAL_ENUM_SPAN)) as u32;
        if let Some(slot) = claim_range_slot(
            OLLAMA_LOCAL_ENUM_START,
            OLLAMA_LOCAL_ENUM_SPAN,
            preferred,
            &mut used,
        ) {
            assigned.insert(key, slot);
        }
    }
    assigned
}

pub(super) struct SelectedCustomModel<'a> {
    pub(super) endpoint: &'a CustomEndpointConfig,
    pub(super) model_id: String,
    pub(super) slot_key: String,
}

pub(super) fn select_custom_openai_models<'a>(
    custom_endpoints: &'a [CustomEndpointConfig],
) -> Vec<SelectedCustomModel<'a>> {
    let mut selected = Vec::new();
    let mut seen_endpoints: HashSet<&str> = HashSet::new();
    for endpoint in custom_endpoints {
        if !endpoint.enabled || validate_custom_endpoint_id(&endpoint.id).is_err() {
            continue;
        }
        if !seen_endpoints.insert(endpoint.id.as_str()) {
            continue;
        }
        let mut seen_models: HashSet<String> =
            HashSet::with_capacity(endpoint.enabled_models.len());
        for raw in &endpoint.enabled_models {
            let Ok(clean_id) = validate_custom_model_id(raw) else {
                continue;
            };
            if validate_custom_endpoint_model_slug(&endpoint.id, &clean_id).is_err() {
                continue;
            }
            if !seen_models.insert(clean_id.clone()) {
                continue;
            }
            let slot_key = format!("custom--{}--{clean_id}", endpoint.id);
            selected.push(SelectedCustomModel {
                endpoint,
                model_id: clean_id,
                slot_key,
            });
        }
    }
    selected
}

pub(super) fn custom_openai_variants_for_model(
    endpoint: &CustomEndpointConfig,
    model_id: &str,
) -> Vec<&'static ThinkingVariant> {
    let Some(meta) = endpoint.model_metadata.get(model_id) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(meta.effort_levels.len());
    for effort in &meta.effort_levels {
        let variant = match effort {
            RoutingEffort::Off => &OFF_VARIANT,
            RoutingEffort::On => &ON_VARIANT,
            RoutingEffort::Minimal => &MINIMAL_VARIANT,
            RoutingEffort::Low => &LOW_VARIANT,
            RoutingEffort::Medium => &MEDIUM_VARIANT,
            RoutingEffort::High => &HIGH_VARIANT,
            RoutingEffort::XHigh => &XHIGH_VARIANT,
            RoutingEffort::Max => &MAX_VARIANT,
        };
        out.push(variant);
    }
    out
}

pub(super) fn custom_openai_slot_keys(
    endpoint: &CustomEndpointConfig,
    model_id: &str,
    slot_key: &str,
) -> Vec<String> {
    let variants = custom_openai_variants_for_model(endpoint, model_id);
    if variants.is_empty() {
        vec![slot_key.to_string()]
    } else {
        variants
            .iter()
            .map(|variant| format!("{slot_key}-{}", variant.suffix))
            .collect()
    }
}

/// Assigns deterministic placeholder enums for Custom OpenAI-compatible models inside
/// `M1200..=M1299`:
/// - Models are admitted atomically (all effort variants or none) in configured order up to the
///   remaining free slots in `M1200..=M1299`.
/// - Each slot key hashes via FNV-1a with linear probing over `M1200..=M1299`, never colliding
///   with any enum already present in `used_enums`.
pub(super) fn assign_custom_openai_placeholder_enums(
    selected_models: &[SelectedCustomModel<'_>],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut remaining_slots = (CUSTOM_OPENAI_ENUM_START..=CUSTOM_OPENAI_ENUM_END)
        .filter(|n| !used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();
    let mut admitted_keys: Vec<String> = Vec::with_capacity(selected_models.len());
    for item in selected_models {
        let keys = custom_openai_slot_keys(item.endpoint, &item.model_id, &item.slot_key);
        if keys.len() <= remaining_slots {
            remaining_slots -= keys.len();
            admitted_keys.extend(keys);
        } else {
            tracing::warn!(
                endpoint_id = %item.endpoint.id,
                model = %item.model_id,
                needed_slots = keys.len(),
                free_slots = remaining_slots,
                "Custom OpenAI picker slot band M1200..=M1299 is full; model not shown"
            );
        }
    }
    admitted_keys.sort();
    admitted_keys.dedup();

    let mut used = used_enums.clone();
    let mut assigned = HashMap::with_capacity(admitted_keys.len());
    for key in admitted_keys {
        let preferred = (fnv1a_64(key.as_bytes()) % u64::from(CUSTOM_OPENAI_ENUM_SPAN)) as u32;
        if let Some(slot) = claim_range_slot(
            CUSTOM_OPENAI_ENUM_START,
            CUSTOM_OPENAI_ENUM_SPAN,
            preferred,
            &mut used,
        ) {
            assigned.insert(key, slot);
        }
    }
    assigned
}

pub(super) fn codex_model_sort_key(model_id: &str) -> (usize, &str) {
    let tier = CURATED_CODEX_MODELS
        .iter()
        .position(|m| m.id == model_id)
        .unwrap_or(CURATED_CODEX_MODELS.len());
    (tier, model_id)
}

pub(super) fn ollama_model_sort_key(model_id: &str) -> (usize, &str) {
    let tier = CURATED_OLLAMA_MODELS
        .iter()
        .position(|m| m.id == model_id)
        .unwrap_or(CURATED_OLLAMA_MODELS.len());
    (tier, model_id)
}

pub(super) fn openrouter_variants_for_model(canonical_id: &str) -> &'static [ThinkingVariant] {
    let Some(curated) = find_curated_openrouter_model(canonical_id) else {
        return &[];
    };
    match curated.effort_variants {
        [
            OpenRouterReasoningEffort::Low,
            OpenRouterReasoningEffort::Medium,
            OpenRouterReasoningEffort::High,
            OpenRouterReasoningEffort::XHigh,
        ] => XHIGH_GEMINI_LEVELS,
        [
            OpenRouterReasoningEffort::Low,
            OpenRouterReasoningEffort::Medium,
            OpenRouterReasoningEffort::High,
        ] => STANDARD_GEMINI_LEVELS,
        [
            OpenRouterReasoningEffort::Medium,
            OpenRouterReasoningEffort::High,
        ] => OPENROUTER_MED_HIGH_LEVELS,
        _ => &[],
    }
}

/// Picker effort variants for an `ocgo-<id>` model, from the OpenCode Go catalog in effect.
pub(super) fn opencode_go_variants_for_model(picker_id: &str) -> Vec<&'static ThinkingVariant> {
    let Some(upstream) = opencode_go_upstream_model(picker_id) else {
        return Vec::new();
    };
    opencode_go_picker_efforts(upstream)
        .into_iter()
        .filter_map(|effort| match effort {
            "off" => Some(&OFF_VARIANT),
            "on" => Some(&ON_VARIANT),
            "low" => Some(&LOW_VARIANT),
            "medium" => Some(&MEDIUM_VARIANT),
            "high" => Some(&HIGH_VARIANT),
            "xhigh" => Some(&XHIGH_VARIANT),
            "max" => Some(&MAX_VARIANT),
            _ => None,
        })
        .collect()
}

/// Slot keys an `ocgo-<id>` model needs: one per effort variant, or the bare ID.
pub(super) fn opencode_go_slot_keys(picker_id: &str) -> Vec<String> {
    let variants = opencode_go_variants_for_model(picker_id);
    if variants.is_empty() {
        vec![picker_id.to_string()]
    } else {
        variants
            .iter()
            .map(|variant| format!("{picker_id}-{}", variant.suffix))
            .collect()
    }
}

/// Valid, de-duplicated `ocgo-*` picker IDs in configured order.
pub(super) fn select_opencode_go_models(opencode_go_models: &[String]) -> Vec<String> {
    let mut selected: Vec<String> = Vec::new();
    for raw in opencode_go_models {
        let id = raw.trim();
        if is_opencode_go_model(id) && !selected.iter().any(|m| m == id) {
            selected.push(id.to_string());
        }
    }
    selected
}

/// Assigns placeholder enums for OpenCode Go models inside `M800..=M899`:
/// - Models are admitted in configured order, each with its whole variant set or not at all,
///   so the picker never shows a partial effort menu; skipped models are logged.
/// - Each slot key hashes to a preferred offset (FNV-1a) with linear probing, never reusing an
///   enum already present upstream.
pub(super) fn assign_opencode_go_placeholder_enums(
    selected_models: &[String],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut remaining_slots = (OPENCODE_GO_ENUM_START..=OPENCODE_GO_ENUM_END)
        .filter(|n| !used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();
    let mut admitted_keys: Vec<String> = Vec::new();
    for picker_id in selected_models {
        let keys = opencode_go_slot_keys(picker_id);
        if keys.len() <= remaining_slots {
            remaining_slots -= keys.len();
            admitted_keys.extend(keys);
        } else {
            tracing::warn!(
                model = %picker_id,
                needed_slots = keys.len(),
                free_slots = remaining_slots,
                "OpenCode Go picker slot band is full; model not shown"
            );
        }
    }
    // Canonical order keeps probing collisions independent of the configured order.
    admitted_keys.sort();
    admitted_keys.dedup();

    let mut used = used_enums.clone();
    let mut assigned = HashMap::with_capacity(admitted_keys.len());
    for key in admitted_keys {
        let preferred = (fnv1a_64(key.as_bytes()) % u64::from(OPENCODE_GO_ENUM_SPAN)) as u32;
        if let Some(slot) = claim_range_slot(
            OPENCODE_GO_ENUM_START,
            OPENCODE_GO_ENUM_SPAN,
            preferred,
            &mut used,
        ) {
            assigned.insert(key, slot);
        }
    }
    assigned
}

pub(super) fn openrouter_default_thinking_suffix(canonical_id: &str) -> Option<&'static str> {
    find_curated_openrouter_model(canonical_id)?
        .default_effort
        .map(OpenRouterReasoningEffort::as_str)
}

pub(super) fn openrouter_effort_for_suffix(suffix: &str) -> Option<OpenRouterReasoningEffort> {
    suffix.parse::<OpenRouterReasoningEffort>().ok()
}

pub(super) fn openrouter_model_sort_key(model_id: &str) -> (usize, &str) {
    let tier = CURATED_OPENROUTER_MODELS
        .iter()
        .position(|m| m.id == model_id)
        .unwrap_or(CURATED_OPENROUTER_MODELS.len());
    (tier, model_id)
}

pub(super) fn select_openrouter_models(openrouter_models: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut selected: Vec<String> = Vec::new();
    for raw in openrouter_models {
        let norm = normalize_openrouter_config_model_id(raw);
        if !norm.is_empty()
            && validate_openrouter_config_model_id(&norm).is_ok()
            && seen.insert(norm.as_ref().to_string())
        {
            selected.push(norm.into_owned());
        }
    }
    selected.sort_by(|a, b| openrouter_model_sort_key(a).cmp(&openrouter_model_sort_key(b)));
    selected
}

pub(super) fn normalize_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("models/")
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

pub(super) fn collect_used_model_enums(models_obj: &Map<String, Value>) -> HashSet<String> {
    let mut used = HashSet::new();
    for details in models_obj.values() {
        if let Some(model_val) = details.get("model") {
            if let Some(s) = model_val.as_str() {
                used.insert(s.to_string());
            } else if let Some(n) = model_val.as_u64() {
                used.insert(n.to_string());
            }
        }
    }
    used
}

pub(super) fn available_placeholder_slots(used_enums: &HashSet<String>) -> usize {
    let used_in_range = (PLACEHOLDER_ENUM_START..=PLACEHOLDER_ENUM_END)
        .filter(|n| used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();
    (PLACEHOLDER_ENUM_COUNT as usize).saturating_sub(used_in_range)
}

/// Selects Gemini, OpenAI Codex, and Ollama models that fit within `available_slots`.
///
/// Under slot pressure, each active provider's `default_model` (if present in its enabled list)
/// is reserved first, followed by remaining Gemini, Codex, and Ollama models in capability order.
/// Selected models are returned in deterministic picker order.
pub(super) fn select_all_provider_models_for_available_slots(
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    available_slots: usize,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut seen_gemini: HashSet<String> = HashSet::new();
    let mut gemini_candidates: Vec<String> = Vec::new();
    let mut helium_candidates: Vec<String> = Vec::new();
    for raw in gemini_models {
        let norm = normalize_model_id(raw);
        if !norm.is_empty() && is_supported_gemini_model(&norm) && seen_gemini.insert(norm.clone())
        {
            if is_gemini_helium_model(&norm) {
                helium_candidates.push(norm);
            } else {
                gemini_candidates.push(norm);
            }
        }
    }

    let mut seen_codex: HashSet<String> = HashSet::new();
    let mut codex_candidates: Vec<String> = Vec::new();
    for raw in codex_models {
        let norm = normalize_model_id(raw);
        if !norm.is_empty()
            && !is_supported_gemini_model(&norm)
            && is_codex_model(&norm)
            && seen_codex.insert(norm.clone())
        {
            codex_candidates.push(norm);
        }
    }

    let mut seen_ollama: HashSet<String> = HashSet::new();
    let mut ollama_candidates: Vec<String> = Vec::new();
    for raw in ollama_models {
        let stripped = normalize_model_id(raw);
        let norm = normalize_ollama_config_model_id(&stripped);
        if !norm.is_empty()
            && !is_supported_gemini_model(&norm)
            && !is_codex_model(&norm)
            && is_ollama_model(&norm)
            && seen_ollama.insert(norm.as_ref().to_string())
        {
            ollama_candidates.push(norm.into_owned());
        }
    }

    if gemini_candidates.is_empty()
        && helium_candidates.is_empty()
        && codex_candidates.is_empty()
        && ollama_candidates.is_empty()
    {
        return (Vec::new(), Vec::new(), Vec::new());
    }

    let gemini_default_norm = normalize_model_id(gemini_default_model);
    let valid_gemini_default = gemini_candidates
        .iter()
        .position(|m| m == &gemini_default_norm)
        .map(|pos| gemini_candidates.remove(pos));

    let codex_default_norm = normalize_model_id(codex_default_model);
    let valid_codex_default = codex_candidates
        .iter()
        .position(|m| m == &codex_default_norm)
        .map(|pos| codex_candidates.remove(pos));

    let ollama_default_norm =
        normalize_ollama_config_model_id(&normalize_model_id(ollama_default_model)).into_owned();
    let valid_ollama_default = ollama_candidates
        .iter()
        .position(|m| m == &ollama_default_norm)
        .map(|pos| ollama_candidates.remove(pos));

    gemini_candidates
        .sort_by(|a, b| model_capability_sort_key(a).cmp(&model_capability_sort_key(b)));
    codex_candidates.sort_by(|a, b| codex_model_sort_key(a).cmp(&codex_model_sort_key(b)));
    ollama_candidates.sort_by(|a, b| ollama_model_sort_key(a).cmp(&ollama_model_sort_key(b)));

    let mut remaining_slots = available_slots;
    let mut selected_gemini: Vec<String> = Vec::new();
    let mut selected_codex: Vec<String> = Vec::new();
    let mut selected_ollama: Vec<String> = Vec::new();

    if let Some(def) = valid_gemini_default {
        let needed = variants_for_model(&def).len();
        if remaining_slots >= needed {
            remaining_slots -= needed;
            selected_gemini.push(def);
        }
    }

    if let Some(def) = valid_codex_default {
        let needed = variants_for_model(&def).len();
        if remaining_slots >= needed {
            remaining_slots -= needed;
            selected_codex.push(def);
        }
    }

    if let Some(def) = valid_ollama_default {
        let needed = ollama_main_band_slot_count(&def);
        if remaining_slots >= needed {
            remaining_slots -= needed;
            selected_ollama.push(def);
        }
    }

    for raw_id in gemini_candidates {
        if remaining_slots == 0 {
            break;
        }
        let needed = variants_for_model(&raw_id).len();
        if remaining_slots < needed {
            continue;
        }
        remaining_slots -= needed;
        selected_gemini.push(raw_id);
    }

    for raw_id in codex_candidates {
        if remaining_slots == 0 {
            break;
        }
        let needed = variants_for_model(&raw_id).len();
        if remaining_slots < needed {
            continue;
        }
        remaining_slots -= needed;
        selected_codex.push(raw_id);
    }

    for raw_id in ollama_candidates {
        if remaining_slots == 0 {
            break;
        }
        let needed = ollama_main_band_slot_count(&raw_id);
        if remaining_slots < needed {
            continue;
        }
        remaining_slots -= needed;
        selected_ollama.push(raw_id);
    }

    // Gemini Helium lives in its own M1000..=M1099 band, so it is admitted independently
    // of the M334..=M399 slot budget.
    selected_gemini.extend(helium_candidates);

    selected_gemini.sort_by(|a, b| model_capability_sort_key(a).cmp(&model_capability_sort_key(b)));
    selected_codex.sort_by(|a, b| codex_model_sort_key(a).cmp(&codex_model_sort_key(b)));
    selected_ollama.sort_by(|a, b| ollama_model_sort_key(a).cmp(&ollama_model_sort_key(b)));
    (selected_gemini, selected_codex, selected_ollama)
}

#[allow(dead_code)]
pub(super) fn select_multi_provider_models_for_available_slots(
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    available_slots: usize,
) -> (Vec<String>, Vec<String>) {
    let (gemini, codex, _) = select_all_provider_models_for_available_slots(
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        &[],
        "",
        available_slots,
    );
    (gemini, codex)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn claim_placeholder_slot(preferred_offset: u32, used: &mut HashSet<String>) -> Option<String> {
    let start = preferred_offset % PLACEHOLDER_ENUM_COUNT;
    for delta in 0..PLACEHOLDER_ENUM_COUNT {
        let offset = (start + delta) % PLACEHOLDER_ENUM_COUNT;
        let name = format!("MODEL_PLACEHOLDER_M{}", PLACEHOLDER_ENUM_START + offset);
        if used.insert(name.clone()) {
            return Some(name);
        }
    }
    None
}

pub(super) fn assign_deterministic_placeholder_enums(
    selected_models: &[String],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut used = used_enums.clone();
    let mut needed: HashSet<String> = HashSet::new();
    for raw_id in selected_models {
        if is_gemini_helium_model(raw_id) {
            continue;
        }
        if is_ollama_model(raw_id) {
            let variants = ollama_variants_for_model(raw_id);
            if variants.is_empty() {
                needed.insert(raw_id.clone());
            } else {
                for variant in variants {
                    let key = format!("{raw_id}-{}", variant.suffix);
                    if !is_ollama_off_band_key(&key) {
                        needed.insert(key);
                    }
                }
            }
        } else {
            for variant in variants_for_model(raw_id) {
                needed.insert(format!("{raw_id}-{}", variant.suffix));
            }
        }
    }

    let mut assigned = HashMap::with_capacity(needed.len());

    // Pass 1: Curated variants in fixed canonical order (independent of `default_model`).
    for &(variant_key, preferred_offset) in CURATED_SLOT_TABLE {
        if needed.remove(variant_key)
            && let Some(slot) = claim_placeholder_slot(preferred_offset, &mut used)
        {
            assigned.insert(variant_key.to_string(), slot);
        }
    }

    // Pass 2: Discovered non-curated models in canonical lexicographical order.
    let mut remaining_models: Vec<&String> = selected_models
        .iter()
        .filter(|raw_id| !is_gemini_helium_model(raw_id))
        .collect();
    remaining_models.sort();
    for raw_id in remaining_models {
        let keys: Vec<String> = if is_ollama_model(raw_id) {
            let variants = ollama_variants_for_model(raw_id);
            if variants.is_empty() {
                vec![raw_id.clone()]
            } else {
                variants
                    .iter()
                    .map(|variant| format!("{raw_id}-{}", variant.suffix))
                    .collect()
            }
        } else {
            variants_for_model(raw_id)
                .iter()
                .map(|variant| format!("{raw_id}-{}", variant.suffix))
                .collect()
        };
        for variant_key in keys {
            if needed.remove(&variant_key) {
                let curated_count = CURATED_SLOT_TABLE.len() as u32;
                let dynamic_span = PLACEHOLDER_ENUM_COUNT - curated_count;
                let preferred = curated_count
                    + (fnv1a_64(variant_key.as_bytes()) % u64::from(dynamic_span)) as u32;
                if let Some(slot) = claim_placeholder_slot(preferred, &mut used) {
                    assigned.insert(variant_key, slot);
                }
            }
        }
    }

    assigned
}

/// Assigns deterministic placeholder enums for curated Ollama Cloud `Levels` Off variants in
/// the disjoint `M1100..=M1199` band (`M1100..=M1103`). Leaves `M334..=M395` curated bindings
/// and `M396..=M399` dynamic Ollama Cloud slots completely unshifted.
pub(super) fn assign_ollama_off_placeholder_enums(
    selected_ollama: &[String],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut used = used_enums.clone();
    let mut assigned = HashMap::new();
    for raw_id in selected_ollama {
        let variants = ollama_variants_for_model(raw_id);
        for variant in variants {
            let key = format!("{raw_id}-{}", variant.suffix);
            if let Some((_, preferred_offset)) =
                OLLAMA_OFF_SLOT_TABLE.iter().find(|(k, _)| *k == key)
                && let Some(slot) = claim_range_slot(
                    OLLAMA_OFF_ENUM_START,
                    OLLAMA_OFF_ENUM_SPAN,
                    *preferred_offset,
                    &mut used,
                )
            {
                assigned.insert(key, slot);
            }
        }
    }
    assigned
}

/// Assigns deterministic placeholder enums for curated Gemini Helium variants in the disjoint
/// `M1000..=M1099` band. Admission is atomic: if the band lacks free slots or the variant set
/// does not match the pinned table, no Helium variants are assigned (avoiding partial groups).
pub(super) fn assign_gemini_helium_placeholder_enums(
    selected_models: &[String],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    if !selected_models.iter().any(|m| is_gemini_helium_model(m)) {
        return HashMap::new();
    }

    let mut needed: HashSet<String> = HashSet::new();
    for variant in variants_for_model("gemini-helium") {
        needed.insert(format!("gemini-helium-{}", variant.suffix));
    }

    let available_in_band = (GEMINI_HELIUM_ENUM_START..=GEMINI_HELIUM_ENUM_END)
        .filter(|n| !used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();
    if available_in_band < needed.len() {
        tracing::warn!(
            needed_slots = needed.len(),
            free_slots = available_in_band,
            "Gemini Helium placeholder band M1000..=M1099 lacks free slots; Helium not shown"
        );
        return HashMap::new();
    }

    let mut used = used_enums.clone();
    let mut assigned = HashMap::with_capacity(needed.len());
    for &(slot_key, preferred_offset) in GEMINI_HELIUM_SLOT_TABLE {
        if needed.remove(slot_key) {
            let Some(slot) = claim_range_slot(
                GEMINI_HELIUM_ENUM_START,
                GEMINI_HELIUM_ENUM_SPAN,
                preferred_offset,
                &mut used,
            ) else {
                return HashMap::new();
            };
            assigned.insert(slot_key.to_string(), slot);
        }
    }
    if !needed.is_empty() {
        return HashMap::new();
    }
    assigned
}

fn claim_range_slot(
    range_start: u32,
    range_span: u32,
    preferred_offset: u32,
    used: &mut HashSet<String>,
) -> Option<String> {
    let start = preferred_offset % range_span;
    for delta in 0..range_span {
        let offset = (start + delta) % range_span;
        let name = format!("MODEL_PLACEHOLDER_M{}", range_start + offset);
        if used.insert(name.clone()) {
            return Some(name);
        }
    }
    None
}

/// Assigns deterministic placeholder enums inside the disjoint `M700..=M799` OpenRouter band:
/// - Atomically admits models whose full variant set fits in the remaining free slots of
///   `M700..=M799` (never partially allocating a subset of a multi-variant model's efforts).
/// - Pass 1: curated OpenRouter models/variants in `M700..=M759` (spilling to `M760..=M799` only
///   if an upstream built-in occupies all curated slots).
/// - Pass 2: dynamic/user-added OpenRouter models via `760 + (fnv1a_64(key) % 40)` with linear
///   probing over `M760..=M799`, spilling over into free `M700..=M759` if `M760..=M799` is full.
/// - Never overwrites any enum already present in `used_enums`; logs a single warning and skips
///   excess models gracefully if `M700..=M799` lacks enough free slots.
pub(super) fn assign_openrouter_placeholder_enums(
    selected_models: &[String],
    used_enums: &HashSet<String>,
) -> HashMap<String, String> {
    let mut remaining_slots = (OPENROUTER_ENUM_START..=OPENROUTER_ENUM_END)
        .filter(|n| !used_enums.contains(&format!("MODEL_PLACEHOLDER_M{n}")))
        .count();

    let mut admitted_models: Vec<&String> = Vec::with_capacity(selected_models.len());
    let mut skipped_count: usize = 0;
    for canonical_id in selected_models {
        let needed_for_model = openrouter_variants_for_model(canonical_id).len().max(1);
        if remaining_slots >= needed_for_model {
            remaining_slots -= needed_for_model;
            admitted_models.push(canonical_id);
        } else {
            skipped_count += 1;
        }
    }

    let mut used = used_enums.clone();
    let mut needed: HashSet<String> = HashSet::new();
    for canonical_id in &admitted_models {
        let variants = openrouter_variants_for_model(canonical_id);
        if variants.is_empty() {
            needed.insert((*canonical_id).clone());
        } else {
            for variant in variants {
                needed.insert(format!("{canonical_id}-{}", variant.suffix));
            }
        }
    }

    let mut assigned = HashMap::with_capacity(needed.len());

    // Pass 1: Curated variants in fixed canonical order inside M700..=M759.
    for &(slot_key, preferred_offset) in OPENROUTER_CURATED_SLOT_TABLE {
        if needed.remove(slot_key) {
            let slot = claim_range_slot(
                OPENROUTER_ENUM_START,
                OPENROUTER_CURATED_SPAN,
                preferred_offset,
                &mut used,
            )
            .or_else(|| {
                claim_range_slot(
                    OPENROUTER_DYNAMIC_START,
                    OPENROUTER_DYNAMIC_SPAN,
                    0,
                    &mut used,
                )
            });
            if let Some(enum_name) = slot {
                assigned.insert(slot_key.to_string(), enum_name);
            } else {
                skipped_count += 1;
            }
        }
    }

    // Pass 2: Remaining (dynamic/user-added) models in canonical lexicographical order inside M760..=M799.
    let mut remaining_models: Vec<&String> = admitted_models;
    remaining_models.sort();
    for canonical_id in remaining_models {
        let variants = openrouter_variants_for_model(canonical_id);
        let keys: Vec<String> = if variants.is_empty() {
            vec![canonical_id.clone()]
        } else {
            variants
                .iter()
                .map(|v| format!("{canonical_id}-{}", v.suffix))
                .collect()
        };
        for slot_key in keys {
            if needed.remove(&slot_key) {
                let preferred_offset =
                    (fnv1a_64(slot_key.as_bytes()) as u32) % OPENROUTER_DYNAMIC_SPAN;
                let slot = claim_range_slot(
                    OPENROUTER_DYNAMIC_START,
                    OPENROUTER_DYNAMIC_SPAN,
                    preferred_offset,
                    &mut used,
                )
                .or_else(|| {
                    claim_range_slot(OPENROUTER_ENUM_START, OPENROUTER_CURATED_SPAN, 0, &mut used)
                });
                if let Some(enum_name) = slot {
                    assigned.insert(slot_key, enum_name);
                } else {
                    skipped_count += 1;
                }
            }
        }
    }

    if skipped_count > 0 {
        tracing::warn!(
            skipped = skipped_count,
            "OpenRouter placeholder band M700..=M799 lacks free slots; skipped excess OpenRouter models"
        );
    }

    assigned
}
