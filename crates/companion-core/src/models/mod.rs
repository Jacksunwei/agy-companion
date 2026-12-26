use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::config::CoreError;

mod ollama_local;
mod openrouter;
mod routing;

pub use ollama_local::{
    DEFAULT_OLLAMA_LOCAL_BASE_URL, LocalOllamaModelInfo, MAX_OLLAMA_LOCAL_ENABLED_MODELS,
    MAX_OLLAMA_LOCAL_MODEL_LEN, MAX_OLLAMA_LOCAL_NUM_CTX, MIN_OLLAMA_LOCAL_NUM_CTX,
    OLLAMA_LOCAL_BACKEND_LABEL, normalize_enabled_ollama_local_models, ollama_local_display_name,
    ollama_local_picker_display_name, validate_ollama_local_model_id,
    validate_ollama_local_num_ctx,
};

pub use openrouter::{
    CURATED_OPENROUTER_MODELS, CuratedOpenRouterModel, FALLBACK_OPENROUTER_CONTEXT_WINDOW,
    FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS, MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS,
    MAX_OPENROUTER_ENABLED_MODELS, MAX_OPENROUTER_MODEL_LEN, MAX_OPENROUTER_SLUG_LEN,
    OPENROUTER_BACKEND_LABEL, OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID,
    OPENROUTER_PROXY_SLUG_PREFIX, OpenRouterReasoningEffort, curated_openrouter_model_presets,
    default_enabled_openrouter_models, find_curated_openrouter_model, is_openrouter_proxy_slug,
    normalize_enabled_openrouter_models, normalize_openrouter_config_model_id,
    openrouter_display_name, openrouter_family_hint, openrouter_to_proxy_slug,
    parse_openrouter_proxy_slug, resolve_openrouter_upstream_model,
    validate_openrouter_config_model_id, validate_openrouter_model_id,
};
pub use routing::{
    CanonicalModelRef, MAX_ROUTING_SLUG_LEN, ProviderId, RoutedModel, RoutingEffort,
    RoutingSlugError, encode_routing_slug, parse_legacy_slug, parse_routing_slug,
    try_encode_routing_slug,
};

pub const DEFAULT_GEMINI_MODEL: &str = "gemini-helium";
pub const MAX_GEMINI_MODEL_LEN: usize = 128;

/// Percentage of available input context (`context_window - max_output_tokens`) allocated to the
/// compaction window, leaving headroom for turn overflow, the compaction prompt, and tokenizer variance.
pub const COMPACTION_WINDOW_PERCENT: u64 = 85;
pub const DEFAULT_GEMINI_CONTEXT_WINDOW: u64 = 1_048_576;
pub const DEFAULT_GEMINI_MAX_OUTPUT_TOKENS: u64 = 65_536;
pub const FALLBACK_CODEX_CONTEXT_WINDOW: u64 = 272_000;
pub const FALLBACK_CODEX_MAX_OUTPUT_TOKENS: u64 = 128_000;

/// Derives a model's compaction window from `context_window` and `max_output_tokens`.
///
/// Reserves `max_output_tokens` for the response (`max_input = context_window - max_output_tokens`)
/// and takes 85% of `max_input`, leaving ~15% headroom for turn overflow, the compaction prompt,
/// and tokenizer variance (`compaction_window + overflow + compact_prompt <= max_input`).
pub const fn compute_compaction_window(context_window: u64, max_output_tokens: u64) -> u64 {
    let max_input = context_window.saturating_sub(max_output_tokens);
    ((max_input as u128) * (COMPACTION_WINDOW_PERCENT as u128) / 100) as u64
}

/// Default enabled Gemini models injected into Antigravity's model picker (8 slots: 4 Neon slots
/// in `M334..=M399` + 4 Helium slots in the disjoint `M1000..=M1099` band).
pub const DEFAULT_ENABLED_GEMINI_MODELS: &[&str] = &["gemini-4-neon", "gemini-helium"];

pub fn default_enabled_gemini_models() -> Vec<String> {
    DEFAULT_ENABLED_GEMINI_MODELS
        .iter()
        .map(|id| (*id).to_string())
        .collect()
}

/// Validates every model ID in `models` via [`validate_gemini_model`] and deduplicates entries
/// while preserving first-seen order. An empty list is valid (non-destructive pause).
pub fn normalize_enabled_gemini_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        validate_gemini_model(&model)?;
        if seen.insert(model.clone()) {
            normalized.push(model);
        }
    }
    Ok(normalized)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedGeminiModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub short_label: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub compaction_window: u64,
}

/// Canonical capability-ordered curated Gemini catalog (matches native Antigravity picker & UI pills).
pub const CURATED_GEMINI_MODELS: &[CuratedGeminiModel] = &[
    CuratedGeminiModel {
        id: "gemini-4-carbon",
        display_name: "Gemini 4 Carbon",
        short_label: "4 Carbon",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
    CuratedGeminiModel {
        id: "gemini-4-neon",
        display_name: "Gemini 4 Neon",
        short_label: "4 Neon",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
    CuratedGeminiModel {
        id: "gemini-helium",
        display_name: "Gemini Helium",
        short_label: "Helium",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
    CuratedGeminiModel {
        id: "gemini-4-hydrogen",
        display_name: "Gemini 4 Hydrogen",
        short_label: "4 Hydrogen",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
    CuratedGeminiModel {
        id: "gemini-4-argon",
        display_name: "Gemini 4 Argon",
        short_label: "4 Argon",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
    CuratedGeminiModel {
        id: "gemini-3.8-flash",
        display_name: "Gemini 3.8 Flash",
        short_label: "3.8 Flash",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
        ),
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPreset {
    pub id: String,
    pub display_name: String,
    pub short_label: String,
}

pub fn curated_model_presets() -> Vec<ModelPreset> {
    CURATED_GEMINI_MODELS
        .iter()
        .map(|m| ModelPreset {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            short_label: m.short_label.to_string(),
        })
        .collect()
}

/// Returns `true` if `model` is Gemini 3.8+ or Gemini 4+ (including `gemini-helium`, Gemini 3.9,
/// 3.10+, 4+, 5+):
/// - `gemini-helium` and `gemini-helium-<non-empty>` are supported.
/// - `major >= 4`: requires `-<non-empty>` or `.<non-empty>` suffix (rejects bare `gemini-4`, `gemini-5`, `gemini-5-`, `gemini-5.`, `gemini-5pro`).
/// - `major == 3`: requires `.<minor>` with `minor >= 8`, followed by end-of-string or `-<non-empty>` / `.<non-empty>`.
pub fn is_supported_gemini_model(model: &str) -> bool {
    if model.len() > MAX_GEMINI_MODEL_LEN {
        return false;
    }
    let Some(rest) = model.strip_prefix("gemini-") else {
        return false;
    };
    if rest == "helium" {
        return true;
    }
    if let Some(suffix) = rest.strip_prefix("helium-") {
        return !suffix.is_empty();
    }
    let major_end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if major_end == 0 {
        return false;
    }
    let Ok(major) = rest[..major_end].parse::<u32>() else {
        return false;
    };
    let after_major = &rest[major_end..];
    if major >= 4 {
        return after_major
            .strip_prefix('-')
            .or_else(|| after_major.strip_prefix('.'))
            .is_some_and(|suffix| !suffix.is_empty());
    }
    if major == 3 {
        let Some(after_dot) = after_major.strip_prefix('.') else {
            return false;
        };
        let minor_end = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if minor_end == 0 {
            return false;
        }
        let Ok(minor) = after_dot[..minor_end].parse::<u32>() else {
            return false;
        };
        if minor < 8 {
            return false;
        }
        let after_minor = &after_dot[minor_end..];
        return after_minor.is_empty()
            || after_minor
                .strip_prefix('-')
                .or_else(|| after_minor.strip_prefix('.'))
                .is_some_and(|suffix| !suffix.is_empty());
    }
    false
}

/// Validates a Gemini model identifier for syntax safety and Gemini 3.8+ / Gemini 4+ /
/// `gemini-helium` membership.
pub fn validate_gemini_model(model: &str) -> Result<(), CoreError> {
    if model.len() > MAX_GEMINI_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!("model ID exceeds maximum length of {MAX_GEMINI_MODEL_LEN} characters"),
        });
    }
    if model.is_empty()
        || !model.bytes().all(|b| (0x21..=0x7E).contains(&b))
        || model == "."
        || model.contains("..")
        || model.contains(['?', '#', '/', '\\', '%', ';'])
    {
        return Err(CoreError::InvalidModel {
            reason:
                "default_model must be non-empty printable ASCII free of whitespace, control, or path/query characters"
                    .to_string(),
        });
    }
    if !is_supported_gemini_model(model) {
        return Err(CoreError::InvalidModel {
            reason:
                "only Gemini 3.8+ and Gemini 4+ models are supported (e.g. gemini-4-hydrogen, gemini-helium, gemini-4-argon, gemini-3.8-flash)"
                    .to_string(),
        });
    }
    Ok(())
}

/// Parses the `(major, minor)` numeric version pair from `gemini-<major>[.<minor>]...`
/// (stripping optional `"models/"` prefix if present). Returns `(0, 0)` on non-matching input.
pub fn parse_gemini_version_pair(model_id: &str) -> (u32, u32) {
    let clean = model_id.strip_prefix("models/").unwrap_or(model_id);
    let Some(rest) = clean.strip_prefix("gemini-") else {
        return (0, 0);
    };
    let major_end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    let major = rest[..major_end].parse::<u32>().unwrap_or(0);
    let minor = rest[major_end..]
        .strip_prefix('.')
        .map(|after_dot| {
            let minor_end = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
            after_dot[..minor_end].parse::<u32>().unwrap_or(0)
        })
        .unwrap_or(0);
    (major, minor)
}

/// Orders Gemini models from most capable to least capable, matching Antigravity's native picker:
/// Carbon (0) -> Neon (1) -> Helium (2) -> Hydrogen (3) -> Argon (4) -> other Gemini 4+ (5, newest
/// version first) -> Gemini 3.9+ (6) -> Gemini 3.8 Flash (7) -> other Gemini 3.8 (8) -> fallback (9).
pub fn model_capability_sort_key(model_id: &str) -> (u8, Reverse<(u32, u32)>, &str) {
    let clean = model_id.strip_prefix("models/").unwrap_or(model_id);
    let version = parse_gemini_version_pair(clean);
    let tier = match clean {
        "gemini-4-carbon" => 0,
        "gemini-4-neon" => 1,
        "gemini-helium" => 2,
        "gemini-4-hydrogen" => 3,
        "gemini-4-argon" => 4,
        "gemini-3.8-flash" => 7,
        clean if clean.starts_with("gemini-helium-") => 5,
        _ => {
            let (major, minor) = version;
            if major >= 4 {
                5
            } else if major == 3 && minor >= 9 {
                6
            } else if major == 3 && minor == 8 {
                8
            } else {
                9
            }
        }
    };
    (tier, Reverse(version), clean)
}

/// Returns `true` when `model_id` (without `models/` prefix) is a supported chat-capable model,
/// filtering out syntax-invalid IDs and specialized non-chat endpoints
/// (TTS, transcription, image, live, translate, embedding).
pub fn is_discoverable_chat_model(model_id: &str) -> bool {
    if validate_gemini_model(model_id).is_err() {
        return false;
    }
    let lower = model_id.to_ascii_lowercase();
    const NON_CHAT_MARKERS: &[&str] = &[
        "-tts",
        "-transcribe",
        "-image",
        "-live",
        "-translate",
        "-embedding",
    ];
    !NON_CHAT_MARKERS.iter().any(|marker| lower.contains(marker))
}

pub const DEFAULT_CODEX_MODEL: &str = "gpt-6.2-sol";
pub const MAX_CODEX_MODEL_LEN: usize = 128;

/// Default enabled OpenAI Codex models injected into Antigravity's model picker (8/32 placeholder slots).
pub const DEFAULT_ENABLED_CODEX_MODELS: &[&str] = &["gpt-6.3-astra", "gpt-6.2-sol"];

pub fn default_enabled_codex_models() -> Vec<String> {
    DEFAULT_ENABLED_CODEX_MODELS
        .iter()
        .map(|id| (*id).to_string())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedCodexModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub short_label: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub compaction_window: u64,
    pub reasoning_efforts: &'static [&'static str],
    pub default_enabled: bool,
}

/// Canonical capability-ordered curated GPT-6.x Codex catalog (matches native Antigravity picker & UI pills).
pub const CURATED_CODEX_MODELS: &[CuratedCodexModel] = &[
    CuratedCodexModel {
        id: "gpt-6.3-astra",
        display_name: "GPT-6.3 Astra",
        short_label: "6.3 Astra",
        context_window: 1_050_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_050_000, 128_000),
        reasoning_efforts: &["low", "medium", "high", "xhigh"],
        default_enabled: true,
    },
    CuratedCodexModel {
        id: "gpt-6.2-sol",
        display_name: "GPT-6.2 Sol",
        short_label: "6.2 Sol",
        context_window: 1_050_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_050_000, 128_000),
        reasoning_efforts: &["low", "medium", "high", "xhigh"],
        default_enabled: true,
    },
    CuratedCodexModel {
        id: "gpt-6.1-terra",
        display_name: "GPT-6.1 Terra",
        short_label: "6.1 Terra",
        context_window: 1_050_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_050_000, 128_000),
        reasoning_efforts: &["low", "medium", "high"],
        default_enabled: false,
    },
    CuratedCodexModel {
        id: "gpt-6-luna",
        display_name: "GPT-6 Luna",
        short_label: "6 Luna",
        context_window: 1_050_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_050_000, 128_000),
        reasoning_efforts: &["low", "medium", "high"],
        default_enabled: false,
    },
];

pub fn curated_codex_model_presets() -> Vec<ModelPreset> {
    CURATED_CODEX_MODELS
        .iter()
        .map(|m| ModelPreset {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            short_label: m.short_label.to_string(),
        })
        .collect()
}

pub fn find_curated_codex_model(id: &str) -> Option<&'static CuratedCodexModel> {
    CURATED_CODEX_MODELS.iter().find(|m| m.id == id)
}

/// Validates an OpenAI Codex model identifier for strict ASCII slug safety without
/// cross-provider collision checks.
pub fn validate_codex_model_syntax(model: &str) -> Result<(), CoreError> {
    if model.len() > MAX_CODEX_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "codex model ID exceeds maximum length of {MAX_CODEX_MODEL_LEN} characters"
            ),
        });
    }
    let bytes = model.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
        || model.contains("..")
    {
        return Err(CoreError::InvalidModel {
            reason:
                "codex model ID must be non-empty ASCII matching [a-zA-Z0-9._-] starting with an alphanumeric character and free of '..'"
                    .to_string(),
        });
    }
    Ok(())
}

/// Validates an OpenAI Codex model identifier for strict ASCII slug safety and non-collision
/// with Gemini model IDs.
pub fn validate_codex_model(model: &str) -> Result<(), CoreError> {
    validate_codex_model_syntax(model)?;
    let lower = model.to_ascii_lowercase();
    if lower == "gemini" || lower.starts_with("gemini-") || lower.starts_with("gemini.") {
        return Err(CoreError::InvalidModel {
            reason: "codex model ID must not collide with Gemini model prefixes".to_string(),
        });
    }
    Ok(())
}

/// Returns `true` when `model` is a valid Codex model ID suitable for proxy dispatch to OpenAI
/// Codex (curated GPT-6.x model or `gpt-*` / `codex-*` slug, excluding `gpt-oss*`).
pub fn is_codex_model(model: &str) -> bool {
    if validate_codex_model(model).is_err() {
        return false;
    }
    if find_curated_codex_model(model).is_some() {
        return true;
    }
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("gpt-oss") {
        return false;
    }
    lower
        .strip_prefix("gpt-")
        .or_else(|| lower.strip_prefix("codex-"))
        .is_some_and(|rest| {
            rest.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
        })
}

/// Normalizes legacy superseded Codex config model IDs (`gpt-6.2-astra` -> `gpt-6.3-astra`).
/// Historical slug parsing (`is_codex_model`, `parse_routing_slug`) intentionally keeps old IDs.
pub fn normalize_codex_config_model_id(model: &str) -> Cow<'_, str> {
    match model {
        "gpt-6.2-astra" => Cow::Borrowed("gpt-6.3-astra"),
        _ => Cow::Borrowed(model),
    }
}

/// Validates every model ID in `models` via [`validate_codex_model`], migrates superseded legacy
/// config IDs via [`normalize_codex_config_model_id`], and deduplicates entries while preserving
/// first-seen order. An empty list is valid (non-destructive pause).
pub fn normalize_enabled_codex_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        validate_codex_model(&model)?;
        let canonical = normalize_codex_config_model_id(&model).into_owned();
        if seen.insert(canonical.clone()) {
            normalized.push(canonical);
        }
    }
    Ok(normalized)
}

pub const DEFAULT_OLLAMA_MODEL: &str = "kimi-k3.1-pro";
pub const MAX_OLLAMA_MODEL_LEN: usize = 128;
pub const OLLAMA_BACKEND_LABEL: &str = "Ollama";
pub const FALLBACK_OLLAMA_CONTEXT_WINDOW: u64 = 131_072;
pub const DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS: u64 = 65_536;
pub const FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS: u64 = 32_768;
pub const DEEPSEEK_V4_1_FLASH_CANONICAL_ID: &str = "deepseek-v4.1-flash";
pub const OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID: &str = "deepseek-v4.1-flash:1214";

/// Default enabled Ollama Cloud models injected into Antigravity's model picker.
pub const DEFAULT_ENABLED_OLLAMA_MODELS: &[&str] = &[
    DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
    "gemma4:31b",
    "glm-5.3",
    "kimi-k3.1-pro",
];

pub fn default_enabled_ollama_models() -> Vec<String> {
    DEFAULT_ENABLED_OLLAMA_MODELS
        .iter()
        .map(|id| (*id).to_string())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OllamaThinkingSupport {
    None,
    Bool {
        default: bool,
    },
    Levels {
        values: &'static [&'static str],
        default: &'static str,
        allow_disable: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedOllamaModel {
    pub id: &'static str,
    pub upstream_id: Option<&'static str>,
    pub display_name: &'static str,
    pub short_label: &'static str,
    pub backend_label: &'static str,
    pub publisher: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub compaction_window: u64,
    pub supports_vision: bool,
    pub thinking: OllamaThinkingSupport,
    pub default_enabled: bool,
}

impl CuratedOllamaModel {
    pub const fn effective_upstream_id(&self) -> &'static str {
        match self.upstream_id {
            Some(id) => id,
            None => self.id,
        }
    }
}

/// Canonical alphabetical (A-Z by `short_label`) curated Ollama Cloud catalog (verified against
/// `/api/show` and `/v1/models`).
pub const CURATED_OLLAMA_MODELS: &[CuratedOllamaModel] = &[
    CuratedOllamaModel {
        id: "deepseek-v4-pro:0813",
        upstream_id: None,
        display_name: "DeepSeek V4 Pro",
        short_label: "DeepSeek V4 Pro",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "DeepSeek",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: false,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "high", "max"],
            default: "low",
            allow_disable: true,
        },
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: DEEPSEEK_V4_1_FLASH_CANONICAL_ID,
        upstream_id: Some(OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID),
        display_name: "DeepSeek V4.1 Flash",
        short_label: "DeepSeek V4.1 Flash",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "DeepSeek",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "high", "max"],
            default: "high",
            allow_disable: true,
        },
        default_enabled: true,
    },
    CuratedOllamaModel {
        id: "gemma4:31b",
        upstream_id: None,
        display_name: "Gemma 4 31B",
        short_label: "Gemma 4 31B",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Google",
        context_window: 262_144,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(262_144, DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Bool { default: false },
        default_enabled: true,
    },
    CuratedOllamaModel {
        id: "glm-5.3",
        upstream_id: None,
        display_name: "GLM-5.3",
        short_label: "GLM-5.3",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Z.ai",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: false,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "high", "max"],
            default: "max",
            allow_disable: false,
        },
        default_enabled: true,
    },
    CuratedOllamaModel {
        id: "glm-5.3-flash",
        upstream_id: None,
        display_name: "GLM-5.3 Flash",
        short_label: "GLM-5.3 Flash",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Z.ai",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "high", "max"],
            default: "max",
            allow_disable: false,
        },
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "gpt-oss:120b",
        upstream_id: None,
        display_name: "GPT-OSS 120B",
        short_label: "GPT-OSS 120B",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "OpenAI",
        context_window: FALLBACK_OLLAMA_CONTEXT_WINDOW,
        max_output_tokens: FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            FALLBACK_OLLAMA_CONTEXT_WINDOW,
            FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: false,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "medium", "high"],
            default: "medium",
            allow_disable: false,
        },
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "hy4",
        upstream_id: None,
        display_name: "Hy4",
        short_label: "Hy4",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Tencent",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Bool { default: true },
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "kimi-k3.1-pro",
        upstream_id: None,
        display_name: "Kimi K3.1 Pro",
        short_label: "Kimi K3.1 Pro",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Moonshot AI",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "medium", "high", "max"],
            default: "max",
            allow_disable: true,
        },
        default_enabled: true,
    },
    CuratedOllamaModel {
        id: "mimo-v2.6-pro",
        upstream_id: None,
        display_name: "MiMo V2.6 Pro",
        short_label: "MiMo V2.6 Pro",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Xiaomi",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Bool { default: true },
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "minimax-m3.1-flash",
        upstream_id: None,
        display_name: "MiniMax M3.1 Flash",
        short_label: "MiniMax M3.1 Flash",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "MiniMax",
        context_window: 1_000_000,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(1_000_000, DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS),
        supports_vision: true,
        thinking: OllamaThinkingSupport::None,
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "mistral-large-4",
        upstream_id: None,
        display_name: "Mistral Large 4",
        short_label: "Mistral Large 4",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Mistral AI",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::None,
        default_enabled: false,
    },
    CuratedOllamaModel {
        id: "muse-spark-open",
        upstream_id: None,
        display_name: "Muse Spark Open",
        short_label: "Muse Spark",
        backend_label: OLLAMA_BACKEND_LABEL,
        publisher: "Meta",
        context_window: DEFAULT_GEMINI_CONTEXT_WINDOW,
        max_output_tokens: DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        compaction_window: compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
        ),
        supports_vision: true,
        thinking: OllamaThinkingSupport::Levels {
            values: &["low", "medium", "high", "xhigh"],
            default: "xhigh",
            allow_disable: true,
        },
        default_enabled: false,
    },
];

pub fn curated_ollama_model_presets() -> Vec<ModelPreset> {
    CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| ModelPreset {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            short_label: m.short_label.to_string(),
        })
        .collect()
}

pub fn find_curated_ollama_model(id: &str) -> Option<&'static CuratedOllamaModel> {
    if id != id.trim() {
        return None;
    }
    let lookup = normalize_ollama_config_model_id(id);
    CURATED_OLLAMA_MODELS
        .iter()
        .find(|m| m.id == lookup.as_ref() || m.upstream_id == Some(lookup.as_ref()))
}

/// Normalizes legacy/concrete Ollama DeepSeek V4.1 Flash snapshot tags (`:1017`, `:1214`) to
/// the canonical rolling alias `"deepseek-v4.1-flash"`, leaving all other IDs trimmed as-is.
pub fn normalize_ollama_config_model_id(id: &str) -> Cow<'_, str> {
    let trimmed = id.trim();
    match trimmed {
        DEEPSEEK_V4_1_FLASH_CANONICAL_ID
        | "deepseek-v4.1-flash:1017"
        | OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID => Cow::Borrowed(DEEPSEEK_V4_1_FLASH_CANONICAL_ID),
        _ => Cow::Borrowed(trimmed),
    }
}

/// Resolves canonical or retired Ollama DeepSeek V4.1 Flash IDs to the latest concrete Ollama
/// upstream model ID (`"deepseek-v4.1-flash:1214"`) at request time.
pub fn resolve_ollama_upstream_model(model_id: &str) -> Cow<'_, str> {
    let normalized = normalize_ollama_config_model_id(model_id);
    if normalized == DEEPSEEK_V4_1_FLASH_CANONICAL_ID {
        Cow::Borrowed(OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID)
    } else {
        normalized
    }
}

/// Resolves a canonical config/picker model ID to the provider's concrete upstream model ID
/// at request time.
pub fn resolve_upstream_model<'a>(provider: ProviderId, model_id: &'a str) -> Cow<'a, str> {
    match provider {
        ProviderId::Ollama => resolve_ollama_upstream_model(model_id),
        ProviderId::OpenRouter => resolve_openrouter_upstream_model(model_id),
        ProviderId::Gemini
        | ProviderId::OpenAiCodex
        | ProviderId::OllamaLocal
        | ProviderId::OpenCodeGo => Cow::Borrowed(model_id),
    }
}

pub fn ollama_picker_display_name(display_name: &str) -> String {
    format!("{display_name} ({OLLAMA_BACKEND_LABEL})")
}

/// Validates an Ollama model identifier for strict ASCII `[a-zA-Z0-9._:-]` syntax with an
/// optional single `:<tag>` suffix without cross-provider collision checks.
pub fn validate_ollama_model_syntax(model: &str) -> Result<(), CoreError> {
    if model.len() > MAX_OLLAMA_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "ollama model ID exceeds maximum length of {MAX_OLLAMA_MODEL_LEN} characters"
            ),
        });
    }
    let bytes = model.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-' | b':'))
        || model.contains("..")
    {
        return Err(CoreError::InvalidModel {
            reason:
                "ollama model ID must be non-empty ASCII matching [a-zA-Z0-9._:-] starting with an alphanumeric character and free of '..'"
                    .to_string(),
        });
    }
    if let Some((_, tag)) = model.split_once(':')
        && (tag.is_empty() || tag.contains(':') || !tag.as_bytes()[0].is_ascii_alphanumeric())
    {
        return Err(CoreError::InvalidModel {
            reason:
                "ollama model tag after ':' must be non-empty, contain no additional ':', and start with an alphanumeric character"
                    .to_string(),
        });
    }
    Ok(())
}

/// Validates an Ollama model identifier for strict ASCII `[a-zA-Z0-9._:-]` syntax with an
/// optional single `:<tag>` suffix and non-collision with Gemini/Codex model IDs.
pub fn validate_ollama_model(model: &str) -> Result<(), CoreError> {
    validate_ollama_model_syntax(model)?;
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("gemini") {
        return Err(CoreError::InvalidModel {
            reason: "ollama model ID must not collide with Gemini model prefixes".to_string(),
        });
    }
    if is_codex_model(model) {
        return Err(CoreError::InvalidModel {
            reason: "ollama model ID must not collide with Codex model prefixes".to_string(),
        });
    }
    Ok(())
}

/// Returns `true` when `model` is a valid Ollama Cloud model ID (curated flagship or known
/// Ollama Cloud model family).
pub fn is_ollama_model(model: &str) -> bool {
    if validate_ollama_model(model).is_err() || is_codex_model(model) {
        return false;
    }
    if find_curated_ollama_model(model).is_some() {
        return true;
    }
    let base = model
        .split(':')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    base == "gpt-oss"
        || base.starts_with("gpt-oss-")
        || base.starts_with("gemma")
        || base.starts_with("kimi-k")
        || base.starts_with("glm-")
        || base.starts_with("deepseek-")
        || base == "hy4"
        || base.starts_with("hy4-")
        || base.starts_with("muse-spark")
        || base.starts_with("mimo-")
        || base.starts_with("mistral-")
        || base.starts_with("minimax-")
        || base.starts_with("nemotron-")
        || base == "beam"
        || base.starts_with("beam-")
        || base.starts_with("inkling-")
        || base.starts_with("qwen")
        || base.starts_with("llama")
}

/// Normalizes, validates via [`validate_ollama_model`], and deduplicates entries while preserving
/// first-seen order. An empty list is valid (non-destructive pause).
pub fn normalize_enabled_ollama_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        let canonical = normalize_ollama_config_model_id(&model);
        validate_ollama_model(&canonical)?;
        if seen.insert(canonical.as_ref().to_string()) {
            normalized.push(canonical.into_owned());
        }
    }
    Ok(normalized)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticPlaceholderMapping {
    pub provider: &'static str,
    pub model_id: &'static str,
    pub display_name: &'static str,
}

/// Normalizes a placeholder enum key:
/// - `"530"` -> `Some("MODEL_PLACEHOLDER_M530")`
/// - `"MODEL_PLACEHOLDER_M530"` -> `Some("MODEL_PLACEHOLDER_M530")`
/// - anything else -> `None`
pub fn normalize_placeholder_enum_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Some(format!("MODEL_PLACEHOLDER_M{trimmed}"));
    }
    if let Some(rest) = trimmed.strip_prefix("MODEL_PLACEHOLDER_M")
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(trimmed.to_string());
    }
    None
}

/// Returns the bare numeric alias for a placeholder enum key (e.g. `"MODEL_PLACEHOLDER_M530"` -> `Some("530")`).
pub fn placeholder_numeric_alias(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("MODEL_PLACEHOLDER_M")
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(rest.to_string());
    }
    None
}

/// Static fallback mapping for Antigravity `language_server` `MODEL_PLACEHOLDER_M*` enum slots
/// when dynamic sources (`GetCascadeModelConfigData`, `fetchAvailableModels`,
/// `GetCascadeTrajectoryGeneratorMetadata`, `meta.model_info`) did not resolve the slot.
pub fn lookup_static_placeholder(raw: &str) -> Option<StaticPlaceholderMapping> {
    let canonical = normalize_placeholder_enum_key(raw)?;
    let num: u32 = canonical
        .strip_prefix("MODEL_PLACEHOLDER_M")?
        .parse()
        .ok()?;
    match num {
        561 | 567 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-helium",
            display_name: "Gemini Helium",
        }),
        525..=531 | 432..=434 | 669 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-4-hydrogen",
            display_name: "Gemini 4 Hydrogen",
        }),
        532..=536 | 465..=468 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-4-neon",
            display_name: "Gemini 4 Neon",
        }),
        427 | 437 | 438 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-4-carbon",
            display_name: "Gemini 4 Carbon",
        }),
        417..=421 | 670 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-4-argon",
            display_name: "Gemini 4 Argon",
        }),
        318..=320 | 322 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-3.8-flash",
            display_name: "Gemini 3.8 Flash",
        }),
        400..=402 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "claude-opus-5-5",
            display_name: "Claude Opus 5.5",
        }),
        403..=405 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "claude-sonnet-5-5",
            display_name: "Claude Sonnet 5.5",
        }),
        50 | 198 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-2.5-flash",
            display_name: "Gemini 2.5 Flash",
        }),
        537 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-pro-orchestrator-neon",
            display_name: "Orchestrator (Neon)",
        }),
        667 | 668 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-pro-orchestrator",
            display_name: "Orchestrator (Carbon)",
        }),
        681 => Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-pro-orchestrator-argon",
            display_name: "Orchestrator (Argon)",
        }),
        _ => None,
    }
}

fn deserialize_opt_string_or_i64<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptStringOrI64Visitor;

    impl<'de> Visitor<'de> for OptStringOrI64Visitor {
        type Value = Option<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string, integer enum value, or null")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            self.visit_str(&v)
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
    }

    deserializer.deserialize_any(OptStringOrI64Visitor)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamModelEntry {
    pub model_id: Option<String>,
    pub display_name: Option<String>,
    pub model_provider: Option<String>,
    pub api_provider: Option<String>,
    pub model_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchAvailableModelItemDto {
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    model: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    model_provider: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    api_provider: Option<String>,
    #[serde(default)]
    model_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchAvailableModelsDto {
    #[serde(default)]
    models: HashMap<String, FetchAvailableModelItemDto>,
}

/// Shared in-process cache of `fetchAvailableModels` entries keyed by normalized placeholder enum
/// (e.g. `MODEL_PLACEHOLDER_M530`), bridging `companion-proxy` and `LsCollector`.
#[derive(Debug, Default)]
pub struct UpstreamModelCatalog {
    entries: Mutex<HashMap<String, UpstreamModelEntry>>,
    version: AtomicU64,
}

impl UpstreamModelCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> HashMap<String, UpstreamModelEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn update_from_fetch_available_models(&self, body: &[u8]) {
        let Ok(parsed) = serde_json::from_slice::<FetchAvailableModelsDto>(body) else {
            return;
        };
        if parsed.models.is_empty() {
            return;
        }
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut changed = false;
        for (slug, item) in parsed.models {
            let Some(raw_model) = item
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let key =
                normalize_placeholder_enum_key(raw_model).unwrap_or_else(|| raw_model.to_string());
            let model_id = item
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let s = slug.trim();
                    (!s.is_empty()).then(|| s.to_string())
                });
            let entry = UpstreamModelEntry {
                model_id,
                display_name: item
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                model_provider: item.model_provider,
                api_provider: item.api_provider,
                model_url: item
                    .model_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            };
            if guard.get(&key) != Some(&entry) {
                guard.insert(key, entry);
                changed = true;
            }
        }
        if changed {
            self.version.fetch_add(1, Ordering::Release);
        }
    }
}

pub const MAX_MODEL_ID_LEN: usize = 128;

fn truncate_model_id(s: &str) -> String {
    s.chars().take(MAX_MODEL_ID_LEN).collect()
}

/// Sanitizes a raw model identifier into printable ASCII graphic characters (excluding `"` and `\`),
/// capped at [`MAX_MODEL_ID_LEN`], falling back to `"unknown"` when empty.
pub fn sanitize_model_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
        .take(MAX_MODEL_ID_LEN)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn is_gemini_api_version_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix('v') else {
        return false;
    };
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits_len > 0
        && rest[digits_len..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn is_vertex_or_gemini_models_prefix(prefix_lower: &str) -> bool {
    let p = prefix_lower.trim_start_matches('/');
    p.is_empty()
        || is_gemini_api_version_segment(p)
        || p.starts_with("projects/")
        || p == "projects"
        || p.starts_with("locations/")
        || p == "locations"
        || p.starts_with("publishers/")
        || p == "publishers"
        || p.starts_with("endpoints/")
        || p == "endpoints"
        || p.starts_with("http://")
        || p.starts_with("https://")
        || p.contains("/projects/")
        || p.contains("/locations/")
        || p.contains("/publishers/")
}

fn canonicalize_model_id_step(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    let mut had_companion_prefix = false;
    loop {
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("gemini-api://") {
            s = s["gemini-api://".len()..].trim_start_matches('/');
            continue;
        }
        if lower.starts_with("companion/") {
            had_companion_prefix = true;
            s = s["companion/".len()..].trim_start_matches('/');
            continue;
        }
        if lower.starts_with("models/") {
            s = s["models/".len()..].trim_start_matches('/');
            continue;
        }
        if let Some(idx) = lower.find("/models/")
            && is_vertex_or_gemini_models_prefix(&lower[..idx])
        {
            s = s[idx + "/models/".len()..].trim_start_matches('/');
            continue;
        }
        break;
    }
    let s = s.trim_matches('/').trim();
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
        .collect();
    if cleaned.is_empty() {
        return None;
    }

    if let Some((prefix, _)) = cleaned.split_once("--")
        && ProviderId::from_wire_prefix(prefix).is_some()
    {
        if prefix == "or"
            && had_companion_prefix
            && let Some(canonical) =
                openrouter::canonicalize_companion_openrouter_effort_slug(&cleaned)
        {
            return Some(truncate_model_id(&canonical));
        }
        if let Ok(routed) = parse_routing_slug(&cleaned) {
            return match routed.target.provider {
                ProviderId::Gemini => {
                    let upstream = &routed.target.upstream_model;
                    if upstream
                        .split_once("--")
                        .is_some_and(|(p, _)| ProviderId::from_wire_prefix(p).is_some())
                    {
                        Some(truncate_model_id(upstream))
                    } else {
                        canonicalize_model_id_step(upstream)
                    }
                }
                ProviderId::OpenAiCodex
                | ProviderId::Ollama
                | ProviderId::OllamaLocal
                | ProviderId::OpenRouter
                | ProviderId::OpenCodeGo => Some(truncate_model_id(&routed.target.upstream_model)),
            };
        }
        return Some(truncate_model_id(&cleaned));
    }

    if cleaned.contains('/') && validate_openrouter_model_id(&cleaned).is_ok() {
        return Some(truncate_model_id(&cleaned));
    }

    // Namespaced OpenCode Go IDs: strip real picker effort suffixes (e.g.
    // `ocgo-deepseek-v4.1-flash-max` -> `ocgo-deepseek-v4.1-flash`) while keeping literal
    // catalog IDs that end with an effort-like word (e.g. `ocgo-qwen4-max`) intact.
    if let Some(upstream) = crate::opencode_go::opencode_go_upstream_model(&cleaned) {
        let (base, _) = crate::opencode_go::split_opencode_go_effort_suffix(upstream);
        return Some(truncate_model_id(
            &crate::opencode_go::opencode_go_picker_model_id(base),
        ));
    }

    let lower = cleaned.to_ascii_lowercase();
    if let Some(suffix_len) = if lower.ends_with("-on") {
        Some(3)
    } else if lower.ends_with("-off") {
        Some(4)
    } else {
        None
    } {
        let base_lower = &lower[..lower.len() - suffix_len];
        if let Some(curated) = find_curated_ollama_model(base_lower)
            && matches!(curated.thinking, OllamaThinkingSupport::Bool { .. })
        {
            return Some(truncate_model_id(curated.id));
        }
    }

    let without_effort = if lower.ends_with("-medium") {
        &cleaned[..cleaned.len() - 7]
    } else if lower.ends_with("-xhigh") {
        &cleaned[..cleaned.len() - 6]
    } else if lower.ends_with("-high") {
        &cleaned[..cleaned.len() - 5]
    } else if lower.ends_with("-low") || lower.ends_with("-max") {
        &cleaned[..cleaned.len() - 4]
    } else {
        cleaned.as_str()
    };
    let without_effort = if without_effort.is_empty() {
        cleaned.as_str()
    } else {
        without_effort
    };

    if without_effort != cleaned.as_str()
        && let Some(curated) = find_curated_ollama_model(&without_effort.to_ascii_lowercase())
        && matches!(curated.thinking, OllamaThinkingSupport::Levels { .. })
    {
        let lowered = without_effort.to_ascii_lowercase();
        let canonical = if curated.id.eq_ignore_ascii_case(&lowered) {
            curated.id
        } else {
            &lowered
        };
        return Some(truncate_model_id(canonical));
    }

    let model_segment = cleaned.rsplit('/').next().unwrap_or(cleaned.as_str());
    if is_ollama_model(model_segment)
        || lower.starts_with("hf.co/")
        || lower.starts_with("huggingface.co/")
    {
        return Some(truncate_model_id(&cleaned));
    }

    let lower_effort = without_effort.to_ascii_lowercase();
    let stripped = if lower_effort.ends_with("-tiered") {
        let base = &without_effort[..without_effort.len() - 7];
        if base.is_empty() {
            without_effort
        } else {
            base
        }
    } else {
        without_effort
    };

    Some(truncate_model_id(stripped))
}

/// Canonicalizes a raw model identifier into its base model ID while stripping scheme/resource
/// prefixes (`gemini-api://`, `companion/`, `models/`, Vertex/Gemini `.../models/`), curated
/// Ollama `-on`/`-off` and thinking-effort suffixes, and `-tiered` / `-tiered-<effort>` suffixes.
///
/// Iterates to a fixed point so canonicalization is strictly idempotent (`f(f(x)) == f(x)`) across
/// chained suffixes and [`MAX_MODEL_ID_LEN`] truncation boundaries.
/// Returns `None` when the sanitized identifier is empty.
pub fn try_canonicalize_model_id(raw: &str) -> Option<String> {
    let mut current = canonicalize_model_id_step(raw)?;
    loop {
        let next = canonicalize_model_id_step(&current)?;
        if next == current {
            return Some(current);
        }
        current = next;
    }
}

/// Canonicalizes a raw model identifier into its base model ID, falling back to `"unknown"`.
pub fn canonicalize_model_id(raw: &str) -> String {
    try_canonicalize_model_id(raw).unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests;
