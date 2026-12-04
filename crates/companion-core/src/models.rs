use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::config::CoreError;

pub const DEFAULT_GEMINI_MODEL: &str = "gemini-4-hydrogen";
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

/// Default enabled Gemini models injected into Antigravity's model picker (11/32 placeholder slots).
pub const DEFAULT_ENABLED_GEMINI_MODELS: &[&str] =
    &["gemini-4-carbon", "gemini-4-neon", "gemini-4-hydrogen"];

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

/// Returns `true` if `model` is Gemini 3.8+ or Gemini 4+ (including Gemini 3.9, 3.10+, 4+, 5+):
/// - `major >= 4`: requires `-<non-empty>` or `.<non-empty>` suffix (rejects bare `gemini-4`, `gemini-5`, `gemini-5-`, `gemini-5.`, `gemini-5pro`).
/// - `major == 3`: requires `.<minor>` with `minor >= 8`, followed by end-of-string or `-<non-empty>` / `.<non-empty>`.
pub fn is_supported_gemini_model(model: &str) -> bool {
    if model.len() > MAX_GEMINI_MODEL_LEN {
        return false;
    }
    let Some(rest) = model.strip_prefix("gemini-") else {
        return false;
    };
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

/// Validates a Gemini model identifier for syntax safety and Gemini 3.8+ / Gemini 4+ membership.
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
                "only Gemini 3.8+ and Gemini 4+ models are supported (e.g. gemini-4-hydrogen, gemini-4-argon, gemini-3.8-flash)"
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
/// Carbon (0) -> Neon (1) -> Hydrogen (2) -> Argon (3) -> other Gemini 4+ (4, newest version first)
/// -> Gemini 3.9+ (5) -> Gemini 3.8 Flash (6) -> other Gemini 3.8 (7) -> fallback (8).
pub fn model_capability_sort_key(model_id: &str) -> (u8, Reverse<(u32, u32)>, &str) {
    let clean = model_id.strip_prefix("models/").unwrap_or(model_id);
    let version = parse_gemini_version_pair(clean);
    let tier = match clean {
        "gemini-4-carbon" => 0,
        "gemini-4-neon" => 1,
        "gemini-4-hydrogen" => 2,
        "gemini-4-argon" => 3,
        "gemini-3.8-flash" => 6,
        _ => {
            let (major, minor) = version;
            if major >= 4 {
                4
            } else if major == 3 && minor >= 9 {
                5
            } else if major == 3 && minor == 8 {
                7
            } else {
                8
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
pub const DEFAULT_ENABLED_CODEX_MODELS: &[&str] = &["gpt-6.2-astra", "gpt-6.2-sol"];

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
        id: "gpt-6.2-astra",
        display_name: "GPT-6.2 Astra",
        short_label: "6.2 Astra",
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

/// Validates an OpenAI Codex model identifier for strict ASCII slug safety and non-collision
/// with Gemini model IDs.
pub fn validate_codex_model(model: &str) -> Result<(), CoreError> {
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

/// Validates every model ID in `models` via [`validate_codex_model`] and deduplicates entries
/// while preserving first-seen order. An empty list is valid (non-destructive pause).
pub fn normalize_enabled_codex_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        validate_codex_model(&model)?;
        if seen.insert(model.clone()) {
            normalized.push(model);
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

/// Default enabled Ollama Cloud models injected into Antigravity's model picker.
pub const DEFAULT_ENABLED_OLLAMA_MODELS: &[&str] = &[
    "deepseek-v4.1-flash:1017",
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

/// Canonical alphabetical (A-Z by `short_label`) curated Ollama Cloud catalog (verified against
/// `/api/show` and `/v1/models`).
pub const CURATED_OLLAMA_MODELS: &[CuratedOllamaModel] = &[
    CuratedOllamaModel {
        id: "deepseek-v4-pro:0813",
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
        id: "deepseek-v4.1-flash:1017",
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
        display_name: "Hunyuan 4",
        short_label: "HY4",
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
    CURATED_OLLAMA_MODELS.iter().find(|m| m.id == id)
}

pub fn ollama_picker_display_name(display_name: &str) -> String {
    format!("{display_name} ({OLLAMA_BACKEND_LABEL})")
}

/// Validates an Ollama model identifier for strict ASCII `[a-zA-Z0-9._:-]` syntax with an
/// optional single `:<tag>` suffix and non-collision with Gemini/Codex model IDs.
pub fn validate_ollama_model(model: &str) -> Result<(), CoreError> {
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

/// Validates every model ID in `models` via [`validate_ollama_model`] and deduplicates entries
/// while preserving first-seen order. An empty list is valid (non-destructive pause).
pub fn normalize_enabled_ollama_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        validate_ollama_model(&model)?;
        if seen.insert(model.clone()) {
            normalized.push(model);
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
    loop {
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("gemini-api://") {
            s = s["gemini-api://".len()..].trim_start_matches('/');
            continue;
        }
        if lower.starts_with("companion/") {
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
        return Some(truncate_model_id(curated.id));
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
mod tests {
    use super::*;

    #[test]
    fn curated_catalog_order_labels_and_presets_roundtrip() {
        assert_eq!(CURATED_GEMINI_MODELS.len(), 5);
        let ids: Vec<&str> = CURATED_GEMINI_MODELS.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-4-hydrogen",
                "gemini-4-argon",
                "gemini-3.8-flash",
            ]
        );
        let labels: Vec<&str> = CURATED_GEMINI_MODELS
            .iter()
            .map(|m| m.short_label)
            .collect();
        assert_eq!(
            labels,
            vec!["4 Carbon", "4 Neon", "4 Hydrogen", "4 Argon", "3.8 Flash"]
        );
        assert!(ids.contains(&DEFAULT_GEMINI_MODEL));
        assert!(validate_gemini_model(DEFAULT_GEMINI_MODEL).is_ok());

        for model in CURATED_GEMINI_MODELS {
            assert_eq!(model.context_window, DEFAULT_GEMINI_CONTEXT_WINDOW);
            assert_eq!(model.max_output_tokens, DEFAULT_GEMINI_MAX_OUTPUT_TOKENS);
            assert_eq!(model.compaction_window, 835_584);
            assert!(model.compaction_window < model.context_window - model.max_output_tokens);
        }

        let presets = curated_model_presets();
        assert_eq!(presets.len(), 5);
        let json = serde_json::to_string(&presets).expect("serialize presets");
        let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
        assert_eq!(parsed, presets);
    }

    #[test]
    fn is_supported_gemini_model_accepts_3_8_plus_and_4_plus_and_rejects_legacy_or_malformed() {
        for ok in [
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-4.1-pro",
            "gemini-5-pro",
            "gemini-5.0-flash",
            "gemini-6-ultra",
            "gemini-3.8-flash",
            "gemini-3.8-flash-preview",
            "gemini-3.8",
            "gemini-3.9-pro",
            "gemini-3.10-flash",
        ] {
            assert!(is_supported_gemini_model(ok), "expected supported: '{ok}'");
        }

        for bad in [
            "gemini-3.7-flash",
            "gemini-3.0-pro",
            "gemini-3-pro",
            "gemini-2.5-pro",
            "gemini-2.0-flash",
            "gemini-1.5-pro",
            "gemini-3",
            "gemini-4",
            "gemini-5",
            "gemini-4-",
            "gemini-4.",
            "gemini-5-",
            "gemini-5.",
            "gemini-4hydrogen",
            "gemini-5pro",
            "gemini-3.8-",
            "gemini-3.8flash",
            "gemini-",
            "gemini-abc",
            "models/gemini-4-hydrogen",
            "gemma3:4b",
            "gpt-4o",
            "",
        ] {
            assert!(
                !is_supported_gemini_model(bad),
                "expected rejected: '{bad}'"
            );
        }
    }

    #[test]
    fn validate_gemini_model_rejects_syntax_and_unsupported_accepts_5_and_3_9() {
        for ok in ["gemini-5-pro", "gemini-5.0-flash", "gemini-3.9-pro"] {
            assert!(validate_gemini_model(ok).is_ok(), "expected ok for '{ok}'");
        }

        for bad in [
            "../evil",
            "gemini-4-hydrogen?key=x",
            "gemini-4-hydrogen#f",
            "gemini-4-hydrogen/foo",
            "gemini-4-hydrogen%2f",
            "gemini-4-hydrogen;x",
            "gemini-4-hydrogen\n",
            "  gemini-4-hydrogen",
            "gemini-3.7-flash",
            "gemini-5",
            "gemini-5-",
            "gemini-5.",
            "gemini-5pro",
        ] {
            assert!(
                matches!(
                    validate_gemini_model(bad),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected InvalidModel for '{bad}'"
            );
        }
    }

    #[test]
    fn parse_gemini_version_pair_handles_major_minor_and_models_prefix() {
        assert_eq!(parse_gemini_version_pair("gemini-4-hydrogen"), (4, 0));
        assert_eq!(parse_gemini_version_pair("gemini-4.1-pro"), (4, 1));
        assert_eq!(parse_gemini_version_pair("gemini-5-pro"), (5, 0));
        assert_eq!(parse_gemini_version_pair("models/gemini-5.2-flash"), (5, 2));
        assert_eq!(parse_gemini_version_pair("gemini-3.8-flash"), (3, 8));
        assert_eq!(parse_gemini_version_pair("gemini-3.10-flash"), (3, 10));
        assert_eq!(parse_gemini_version_pair("gpt-4o"), (0, 0));
        assert_eq!(parse_gemini_version_pair("gemini-pro"), (0, 0));
    }

    #[test]
    fn model_capability_sort_key_orders_by_capability_and_prefix_invariance() {
        let mut models = vec![
            "gpt-4o",
            "gemini-3.8-pro",
            "gemini-3.8-flash",
            "gemini-3.9-pro",
            "gemini-3.10-pro",
            "gemini-4-alpha",
            "gemini-4.1-pro",
            "gemini-5-pro",
            "gemini-4-argon",
            "gemini-4-hydrogen",
            "gemini-4-neon",
            "gemini-4-carbon",
        ];
        models.sort_by_key(|m| model_capability_sort_key(m));
        assert_eq!(
            models,
            vec![
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-4-hydrogen",
                "gemini-4-argon",
                "gemini-5-pro",
                "gemini-4.1-pro",
                "gemini-4-alpha",
                "gemini-3.10-pro",
                "gemini-3.9-pro",
                "gemini-3.8-flash",
                "gemini-3.8-pro",
                "gpt-4o",
            ]
        );

        assert_eq!(
            model_capability_sort_key("models/gemini-4-hydrogen"),
            model_capability_sort_key("gemini-4-hydrogen")
        );
    }

    #[test]
    fn is_discoverable_chat_model_filters_non_chat_and_legacy() {
        for ok in [
            "gemini-4-hydrogen",
            "gemini-5-pro",
            "gemini-3.9-pro",
            "gemini-3.8-flash",
        ] {
            assert!(
                is_discoverable_chat_model(ok),
                "expected chat model: '{ok}'"
            );
        }
        for bad in [
            "gemini-4-flash-tts",
            "gemini-4-flash-TTS",
            "gemini-4-transcribe",
            "gemini-4-image",
            "gemini-4-live",
            "gemini-4-translate",
            "gemini-4-embedding",
            "gemini-2.5-pro",
            "gemini-5-pro/../x",
            "gemini-5-pro?k=v",
            "gemini-5-pro#frag",
            "gemini-5-pro%2f",
            "gemini-5-pro;param",
        ] {
            assert!(
                !is_discoverable_chat_model(bad),
                "expected filtered out: '{bad}'"
            );
        }
    }

    #[test]
    fn rejects_unicode_control_whitespace_and_smuggling_in_default_model() {
        use crate::config::Config;

        let bad_models = [
            // Unicode C1 control & Unicode whitespace
            "gemini-4-hydrogen\u{0085}",
            "gemini-4-hydrogen\u{0090}",
            "gemini-4-hydrogen\u{009b}",
            "gemini-4-hydrogen\u{00a0}",
            "gemini-4-hydrogen\u{2003}",
            "gemini-4-hydrogen\u{3000}",
            // Invisible, zero-width & bidi format chars
            "gemini-4-hydrogen\u{200b}",
            "gemini-4-hydrogen\u{200c}",
            "gemini-4-hydrogen\u{200d}",
            "gemini-4-hydrogen\u{feff}",
            "gemini-4-hydrogen\u{2060}",
            "gemini-4-hydrogen\u{00ad}",
            "gemini-4-hydrogen\u{202e}",
            // ASCII control & whitespace
            "gemini-4-hydrogen\0",
            "gemini-4-hydrogen\r",
            "gemini-4-hydrogen\x7f",
            "gemini-4-hydrogen\t",
            " gemini-4-hydrogen",
            "gemini-4-hydrogen ",
            // Bare dot & percent-encoded / matrix smuggling in model segment
            ".",
            "gemini-4-hydrogen%2f..%2fevil",
            "gemini-4-hydrogen%3fkey=secret",
            "gemini-4-hydrogen%23frag",
            "gemini-4-hydrogen;param",
        ];

        for bad_model in bad_models {
            assert!(
                matches!(
                    validate_gemini_model(bad_model),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected InvalidModel from validate_gemini_model for '{bad_model:?}'"
            );
            let mut cfg = Config::default();
            cfg.providers.gemini.default_model = bad_model.to_string();
            assert!(
                matches!(cfg.validate(), Err(CoreError::InvalidModel { .. })),
                "expected InvalidModel from Config::validate for '{bad_model:?}'"
            );
        }
    }

    #[test]
    fn accepts_valid_default_models_and_rejects_pre_38_models_without_false_positives() {
        use crate::config::Config;

        let valid_models = [
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4.1-pro",
            "gemini-5-pro",
            "gemini-5.0-flash",
            "gemini-30-pro",
            "gemini-40-flash",
            "gemini-3.8-flash",
            "gemini-3.8-flash-preview",
            "gemini-3.9-pro",
            "gemini-3.10-flash",
        ];

        for good_model in valid_models {
            assert!(
                validate_gemini_model(good_model).is_ok(),
                "false positive rejection for valid model '{good_model}'"
            );
            let mut cfg = Config::default();
            cfg.providers.gemini.default_model = good_model.to_string();
            assert!(
                cfg.validate().is_ok(),
                "false positive rejection for valid default_model '{good_model}'"
            );
        }

        let pre_38_models = [
            "gemini-3.7-flash",
            "gemini-3.6-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro-preview",
            "gemini-3.1-flash-lite-preview",
            "gemini-3.0-pro",
            "gemini-3-flash-preview",
            "gemini-2.5-pro",
            "gemini-3.8-",
            "gemini-3.8flash",
        ];

        for old_model in pre_38_models {
            assert!(
                matches!(
                    validate_gemini_model(old_model),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected pre-3.8 or malformed model '{old_model}' to be rejected"
            );
            let mut cfg = Config::default();
            cfg.providers.gemini.default_model = old_model.to_string();
            assert!(
                matches!(cfg.validate(), Err(CoreError::InvalidModel { .. })),
                "expected Config::validate to reject '{old_model}'"
            );
        }
    }

    #[test]
    fn default_enabled_gemini_models_and_normalization_preserve_order_and_reject_invalid() {
        assert_eq!(
            DEFAULT_ENABLED_GEMINI_MODELS,
            &["gemini-4-carbon", "gemini-4-neon", "gemini-4-hydrogen"]
        );
        let defaults = default_enabled_gemini_models();
        assert_eq!(defaults.len(), 3);
        for model in &defaults {
            assert!(validate_gemini_model(model).is_ok());
        }

        // Empty list is valid (non-destructive pause).
        assert_eq!(
            normalize_enabled_gemini_models(Vec::new()).unwrap(),
            Vec::<String>::new()
        );

        // Duplicates are deduplicated preserving first-seen order.
        let deduped = normalize_enabled_gemini_models(vec![
            "gemini-4-neon".to_string(),
            "gemini-4-carbon".to_string(),
            "gemini-4-neon".to_string(),
            "gemini-3.8-flash".to_string(),
            "gemini-4-carbon".to_string(),
        ])
        .unwrap();
        assert_eq!(
            deduped,
            vec![
                "gemini-4-neon".to_string(),
                "gemini-4-carbon".to_string(),
                "gemini-3.8-flash".to_string(),
            ]
        );

        // Invalid model IDs fail closed with InvalidModel.
        for bad in [
            "gemini-2.5-pro",
            "../evil",
            "",
            "gemini-5",
            " gemini-4-carbon",
        ] {
            assert!(
                matches!(
                    normalize_enabled_gemini_models(vec![
                        "gemini-4-carbon".to_string(),
                        bad.to_string(),
                    ]),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected InvalidModel for '{bad}'"
            );
        }
    }

    #[test]
    fn gemini_model_id_enforces_128_char_length_cap() {
        let prefix = "gemini-4-";
        let at_limit = format!("{prefix}{}", "a".repeat(128 - prefix.len()));
        assert_eq!(at_limit.len(), 128);
        assert!(is_supported_gemini_model(&at_limit));
        assert!(validate_gemini_model(&at_limit).is_ok());

        let over_limit = format!("{prefix}{}", "a".repeat(129 - prefix.len()));
        assert_eq!(over_limit.len(), 129);
        assert!(!is_supported_gemini_model(&over_limit));
        assert!(matches!(
            validate_gemini_model(&over_limit),
            Err(CoreError::InvalidModel { .. })
        ));

        let huge = format!("{prefix}{}", "a".repeat(1200));
        assert!(!is_supported_gemini_model(&huge));
        assert!(matches!(
            validate_gemini_model(&huge),
            Err(CoreError::InvalidModel { .. })
        ));
    }

    #[test]
    fn curated_codex_catalog_order_labels_metadata_and_presets_roundtrip() {
        assert_eq!(CURATED_CODEX_MODELS.len(), 4);
        let ids: Vec<&str> = CURATED_CODEX_MODELS.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                "gpt-6.2-astra",
                "gpt-6.2-sol",
                "gpt-6.1-terra",
                "gpt-6-luna",
            ]
        );
        let labels: Vec<&str> = CURATED_CODEX_MODELS.iter().map(|m| m.short_label).collect();
        assert_eq!(labels, vec!["6.2 Astra", "6.2 Sol", "6.1 Terra", "6 Luna"]);
        assert_eq!(DEFAULT_CODEX_MODEL, "gpt-6.2-sol");
        assert_eq!(
            DEFAULT_ENABLED_CODEX_MODELS,
            &["gpt-6.2-astra", "gpt-6.2-sol"]
        );
        assert_eq!(
            default_enabled_codex_models(),
            vec!["gpt-6.2-astra".to_string(), "gpt-6.2-sol".to_string()]
        );

        let astra = find_curated_codex_model("gpt-6.2-astra").expect("astra");
        assert_eq!(astra.context_window, 1_050_000);
        assert_eq!(astra.max_output_tokens, 128_000);
        assert_eq!(astra.compaction_window, 783_700);
        assert_eq!(astra.reasoning_efforts, &["low", "medium", "high", "xhigh"]);
        assert!(astra.default_enabled);

        let sol = find_curated_codex_model("gpt-6.2-sol").expect("sol");
        assert_eq!(sol.context_window, 1_050_000);
        assert_eq!(sol.compaction_window, 783_700);
        assert!(sol.default_enabled);

        let terra = find_curated_codex_model("gpt-6.1-terra").expect("terra");
        assert_eq!(terra.context_window, 1_050_000);
        assert_eq!(terra.compaction_window, 783_700);
        assert_eq!(terra.reasoning_efforts, &["low", "medium", "high"]);
        assert!(!terra.default_enabled);

        let luna = find_curated_codex_model("gpt-6-luna").expect("luna");
        assert_eq!(luna.context_window, 1_050_000);
        assert_eq!(luna.compaction_window, 783_700);
        assert!(!luna.default_enabled);
        assert!(find_curated_codex_model("gpt-5.4").is_none());

        for model in CURATED_CODEX_MODELS {
            assert_eq!(
                model.compaction_window,
                compute_compaction_window(model.context_window, model.max_output_tokens)
            );
            assert!(model.compaction_window < model.context_window - model.max_output_tokens);
        }

        let presets = curated_codex_model_presets();
        assert_eq!(presets.len(), 4);
        let json = serde_json::to_string(&presets).expect("serialize presets");
        let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
        assert_eq!(parsed, presets);
    }

    #[test]
    fn compute_compaction_window_handles_curated_fallback_underflow_zero_and_u64_max() {
        assert_eq!(COMPACTION_WINDOW_PERCENT, 85);
        // Curated Codex: (1_050_000 - 128_000) * 85 / 100 = 922_000 * 85 / 100 = 783_700
        assert_eq!(compute_compaction_window(1_050_000, 128_000), 783_700);
        // Fallback Codex: (272_000 - 128_000) * 85 / 100 = 144_000 * 85 / 100 = 122_400
        assert_eq!(
            compute_compaction_window(
                FALLBACK_CODEX_CONTEXT_WINDOW,
                FALLBACK_CODEX_MAX_OUTPUT_TOKENS
            ),
            122_400
        );
        // Curated Gemini: (1_048_576 - 65_536) * 85 / 100 = 983_040 * 85 / 100 = 835_584
        assert_eq!(
            compute_compaction_window(
                DEFAULT_GEMINI_CONTEXT_WINDOW,
                DEFAULT_GEMINI_MAX_OUTPUT_TOKENS
            ),
            835_584
        );
        // Underflow / equal bounds saturate at 0
        assert_eq!(compute_compaction_window(128_000, 128_000), 0);
        assert_eq!(compute_compaction_window(64_000, 128_000), 0);
        // Zero inputs
        assert_eq!(compute_compaction_window(0, 0), 0);
        assert_eq!(compute_compaction_window(0, 65_536), 0);
        // Overflow safety on u64::MAX (uses u128 intermediate)
        let expected_max = ((u64::MAX as u128) * 85 / 100) as u64;
        assert_eq!(compute_compaction_window(u64::MAX, 0), expected_max);
    }

    #[test]
    fn validate_and_classify_codex_models_enforce_slug_bounds_and_reject_gemini_collision() {
        for ok in [
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6-luna",
            "gpt-7.0-nova_1",
            "codex-mini-latest",
            "custom_model.v2",
        ] {
            assert!(validate_codex_model(ok).is_ok(), "expected valid: '{ok}'");
        }

        // Exact 128-char boundary accepted; 129+ rejected.
        let at_limit = format!("gpt-6-{}", "a".repeat(MAX_CODEX_MODEL_LEN - "gpt-6-".len()));
        assert_eq!(at_limit.len(), MAX_CODEX_MODEL_LEN);
        assert!(validate_codex_model(&at_limit).is_ok());
        assert!(is_codex_model(&at_limit));

        let over_limit = format!(
            "gpt-6-{}",
            "a".repeat(MAX_CODEX_MODEL_LEN + 1 - "gpt-6-".len())
        );
        assert!(matches!(
            validate_codex_model(&over_limit),
            Err(CoreError::InvalidModel { .. })
        ));
        assert!(!is_codex_model(&over_limit));

        // Invalid syntax and Gemini prefix collisions rejected.
        for bad in [
            "",
            " ",
            ".hidden",
            "-leading-dash",
            "_leading_underscore",
            "gpt-6..astra",
            "../evil",
            "gpt-6.2-sol/foo",
            "gpt-6.2-sol?k=v",
            "gpt-6.2-sol#frag",
            "gpt-6.2-sol%2f",
            "gpt-6.2-sol;x",
            "gpt-6.2-sol\n",
            "gpt-6.2-sol\0",
            " gpt-6.2-sol",
            "gpt-6.2-sol ",
            "gemini",
            "GEMINI",
            "gemini-4-hydrogen",
            "Gemini-4-Carbon",
            "gemini.custom",
        ] {
            assert!(
                matches!(
                    validate_codex_model(bad),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected InvalidModel for '{bad:?}'"
            );
            assert!(
                !is_codex_model(bad),
                "expected !is_codex_model for '{bad:?}'"
            );
        }

        // Non-Gemini arbitrary slugs validate in config but are not auto-dispatched as Codex.
        assert!(validate_codex_model("claude-4-opus").is_ok());
        assert!(!is_codex_model("claude-4-opus"));
        assert!(!is_codex_model("gpt-"));
        assert!(!is_codex_model("codex-"));
        assert!(!is_codex_model("GPT-"));
        assert!(!is_codex_model("CODEX-"));
        assert!(!is_codex_model("gpt--"));
        assert!(!is_codex_model("gpt-."));
        assert!(!is_codex_model("gpt-_"));
        assert!(!is_codex_model("codex--"));
        assert!(is_codex_model("gpt-6.2-astra"));
        assert!(is_codex_model("GPT-6.3-Preview"));
        assert!(is_codex_model("codex-next"));
    }

    #[test]
    fn normalize_enabled_codex_models_supports_empty_pause_dedup_and_fail_closed() {
        assert_eq!(
            normalize_enabled_codex_models(Vec::new()).unwrap(),
            Vec::<String>::new()
        );

        let deduped = normalize_enabled_codex_models(vec![
            "gpt-6.2-sol".to_string(),
            "gpt-6.2-astra".to_string(),
            "gpt-6.2-sol".to_string(),
            "gpt-6-luna".to_string(),
        ])
        .unwrap();
        assert_eq!(
            deduped,
            vec![
                "gpt-6.2-sol".to_string(),
                "gpt-6.2-astra".to_string(),
                "gpt-6-luna".to_string(),
            ]
        );

        for bad in ["gemini-4-hydrogen", "../evil", "", "gpt-6..bad"] {
            assert!(matches!(
                normalize_enabled_codex_models(vec!["gpt-6.2-sol".to_string(), bad.to_string()]),
                Err(CoreError::InvalidModel { .. })
            ));
        }
    }

    #[test]
    fn static_placeholder_lookup_maps_known_enums_and_numeric_aliases() {
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M530"),
            Some(StaticPlaceholderMapping {
                provider: "antigravity",
                model_id: "gemini-4-hydrogen",
                display_name: "Gemini 4 Hydrogen",
            })
        );
        assert_eq!(
            lookup_static_placeholder("530"),
            lookup_static_placeholder("MODEL_PLACEHOLDER_M530")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M432").map(|m| m.model_id),
            Some("gemini-4-hydrogen")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M669").map(|m| m.model_id),
            Some("gemini-4-hydrogen")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M535").map(|m| m.model_id),
            Some("gemini-4-neon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M468").map(|m| m.model_id),
            Some("gemini-4-neon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M427").map(|m| m.model_id),
            Some("gemini-4-carbon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M438").map(|m| m.model_id),
            Some("gemini-4-carbon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M417").map(|m| m.model_id),
            Some("gemini-4-argon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M670").map(|m| m.model_id),
            Some("gemini-4-argon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M318").map(|m| m.model_id),
            Some("gemini-3.8-flash")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M322").map(|m| m.model_id),
            Some("gemini-3.8-flash")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M400"),
            Some(StaticPlaceholderMapping {
                provider: "antigravity",
                model_id: "claude-opus-5-5",
                display_name: "Claude Opus 5.5",
            })
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M405"),
            Some(StaticPlaceholderMapping {
                provider: "antigravity",
                model_id: "claude-sonnet-5-5",
                display_name: "Claude Sonnet 5.5",
            })
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M50").map(|m| m.model_id),
            Some("gemini-2.5-flash")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M198").map(|m| m.model_id),
            Some("gemini-2.5-flash")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M537").map(|m| m.model_id),
            Some("gemini-pro-orchestrator-neon")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M667").map(|m| m.model_id),
            Some("gemini-pro-orchestrator")
        );
        assert_eq!(
            lookup_static_placeholder("MODEL_PLACEHOLDER_M681").map(|m| m.model_id),
            Some("gemini-pro-orchestrator-argon")
        );
        assert_eq!(lookup_static_placeholder("MODEL_PLACEHOLDER_M9999"), None);
        assert_eq!(
            normalize_placeholder_enum_key("530").as_deref(),
            Some("MODEL_PLACEHOLDER_M530")
        );
        assert_eq!(
            placeholder_numeric_alias("MODEL_PLACEHOLDER_M530").as_deref(),
            Some("530")
        );
    }

    #[test]
    fn upstream_model_catalog_tracks_placeholder_entries_and_versions() {
        let catalog = UpstreamModelCatalog::new();
        assert_eq!(catalog.version(), 0);
        let payload = br#"{
            "models": {
                "gemini-4-hydrogen-tiered-high": {
                    "model": "MODEL_PLACEHOLDER_M530",
                    "displayName": "Gemini 4 Hydrogen (High)",
                    "modelProvider": "MODEL_PROVIDER_GOOGLE",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI"
                },
                "companion/gpt-6.2-sol-medium": {
                    "model": 356,
                    "displayName": "GPT-6.2 Sol (Codex) (Medium)",
                    "modelUrl": "gemini-api://gpt-6.2-sol",
                    "modelProvider": "MODEL_PROVIDER_GOOGLE",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI"
                }
            }
        }"#;
        catalog.update_from_fetch_available_models(payload);
        assert!(catalog.version() > 0);
        let snap = catalog.snapshot();
        let m530 = snap.get("MODEL_PLACEHOLDER_M530").expect("M530 entry");
        assert_eq!(
            m530.model_id.as_deref(),
            Some("gemini-4-hydrogen-tiered-high")
        );
        assert_eq!(
            m530.display_name.as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );
        let m356 = snap
            .get("MODEL_PLACEHOLDER_M356")
            .expect("M356 numeric normalized");
        assert_eq!(
            m356.model_id.as_deref(),
            Some("companion/gpt-6.2-sol-medium")
        );
        assert_eq!(m356.model_url.as_deref(), Some("gemini-api://gpt-6.2-sol"));
    }

    #[test]
    fn curated_ollama_catalog_order_metadata_and_presets_roundtrip() {
        assert!(CURATED_OLLAMA_MODELS.len() <= 12);
        assert_eq!(CURATED_OLLAMA_MODELS.len(), 12);
        let ids: Vec<&str> = CURATED_OLLAMA_MODELS.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                "deepseek-v4-pro:0813",
                "deepseek-v4.1-flash:1017",
                "gemma4:31b",
                "glm-5.3",
                "glm-5.3-flash",
                "gpt-oss:120b",
                "hy4",
                "kimi-k3.1-pro",
                "mimo-v2.6-pro",
                "minimax-m3.1-flash",
                "mistral-large-4",
                "muse-spark-open",
            ]
        );
        let labels: Vec<String> = CURATED_OLLAMA_MODELS
            .iter()
            .map(|m| m.short_label.to_ascii_lowercase())
            .collect();
        let mut sorted_labels = labels.clone();
        sorted_labels.sort();
        assert_eq!(
            labels, sorted_labels,
            "CURATED_OLLAMA_MODELS must be sorted A-Z by short_label"
        );
        assert!(!ids.contains(&"clef:27b"));
        assert_eq!(DEFAULT_OLLAMA_MODEL, "kimi-k3.1-pro");
        assert_eq!(OLLAMA_BACKEND_LABEL, "Ollama");
        assert_eq!(
            DEFAULT_ENABLED_OLLAMA_MODELS,
            &[
                "deepseek-v4.1-flash:1017",
                "gemma4:31b",
                "glm-5.3",
                "kimi-k3.1-pro",
            ]
        );
        assert!(DEFAULT_ENABLED_OLLAMA_MODELS.contains(&DEFAULT_OLLAMA_MODEL));
        let default_enabled = CURATED_OLLAMA_MODELS
            .iter()
            .filter(|m| m.default_enabled)
            .map(|m| m.id)
            .collect::<Vec<_>>();
        assert_eq!(default_enabled, DEFAULT_ENABLED_OLLAMA_MODELS);
        assert_eq!(
            default_enabled_ollama_models(),
            vec![
                "deepseek-v4.1-flash:1017".to_string(),
                "gemma4:31b".to_string(),
                "glm-5.3".to_string(),
                "kimi-k3.1-pro".to_string(),
            ]
        );

        let gemma = find_curated_ollama_model("gemma4:31b").expect("gemma4:31b");
        assert_eq!(gemma.context_window, 262_144);
        assert_eq!(gemma.max_output_tokens, DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS);
        assert_eq!(
            gemma.thinking,
            OllamaThinkingSupport::Bool { default: false }
        );
        assert!(gemma.supports_vision);
        assert!(gemma.default_enabled);

        let gpt_oss = find_curated_ollama_model("gpt-oss:120b").expect("gpt-oss:120b");
        assert_eq!(gpt_oss.context_window, FALLBACK_OLLAMA_CONTEXT_WINDOW);
        assert_eq!(gpt_oss.max_output_tokens, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS);
        assert_eq!(
            gpt_oss.thinking,
            OllamaThinkingSupport::Levels {
                values: &["low", "medium", "high"],
                default: "medium",
                allow_disable: false,
            }
        );
        assert!(!gpt_oss.supports_vision);
        assert!(!gpt_oss.default_enabled);

        let mistral = find_curated_ollama_model("mistral-large-4").expect("mistral-large-4");
        assert_eq!(mistral.thinking, OllamaThinkingSupport::None);

        let glm = find_curated_ollama_model("glm-5.3").expect("glm-5.3");
        assert_eq!(
            glm.thinking,
            OllamaThinkingSupport::Levels {
                values: &["low", "high", "max"],
                default: "max",
                allow_disable: false,
            }
        );

        let kimi = find_curated_ollama_model("kimi-k3.1-pro").expect("kimi-k3.1-pro");
        assert_eq!(
            kimi.thinking,
            OllamaThinkingSupport::Levels {
                values: &["low", "medium", "high", "max"],
                default: "max",
                allow_disable: true,
            }
        );

        for model in CURATED_OLLAMA_MODELS {
            assert_eq!(model.backend_label, OLLAMA_BACKEND_LABEL);
            assert!(
                !model.publisher.trim().is_empty(),
                "publisher must not be empty for {}",
                model.id
            );
            assert_eq!(
                model.compaction_window,
                compute_compaction_window(model.context_window, model.max_output_tokens)
            );
            assert!(model.compaction_window < model.context_window - model.max_output_tokens);
            assert!(
                ollama_picker_display_name(model.display_name).ends_with("(Ollama)"),
                "picker display name should end with (Ollama): {}",
                model.display_name
            );
        }
        let publishers: Vec<(&str, &str)> = CURATED_OLLAMA_MODELS
            .iter()
            .map(|m| (m.id, m.publisher))
            .collect();
        assert_eq!(
            publishers,
            vec![
                ("deepseek-v4-pro:0813", "DeepSeek"),
                ("deepseek-v4.1-flash:1017", "DeepSeek"),
                ("gemma4:31b", "Google"),
                ("glm-5.3", "Z.ai"),
                ("glm-5.3-flash", "Z.ai"),
                ("gpt-oss:120b", "OpenAI"),
                ("hy4", "Tencent"),
                ("kimi-k3.1-pro", "Moonshot AI"),
                ("mimo-v2.6-pro", "Xiaomi"),
                ("minimax-m3.1-flash", "MiniMax"),
                ("mistral-large-4", "Mistral AI"),
                ("muse-spark-open", "Meta"),
            ]
        );
        assert_eq!(
            ollama_picker_display_name("Gemma 4 31B"),
            "Gemma 4 31B (Ollama)"
        );

        let presets = curated_ollama_model_presets();
        assert_eq!(presets.len(), 12);
        let json = serde_json::to_string(&presets).expect("serialize presets");
        let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
        assert_eq!(parsed, presets);
    }

    #[test]
    fn validate_and_classify_ollama_models_enforce_colon_tags_bounds_and_reject_gemini_codex() {
        for ok in [
            "kimi-k3.1-pro",
            "gemma4:31b",
            "gpt-oss:120b",
            "deepseek-v4.1-flash:1017",
            "custom_model:v2",
            "qwen3:32b",
            "gpt-oss-120b",
        ] {
            assert!(validate_ollama_model(ok).is_ok(), "expected valid: '{ok}'");
        }

        let at_limit = format!(
            "gemma4:{}",
            "a".repeat(MAX_OLLAMA_MODEL_LEN - "gemma4:".len())
        );
        assert_eq!(at_limit.len(), MAX_OLLAMA_MODEL_LEN);
        assert!(validate_ollama_model(&at_limit).is_ok());

        let over_limit = format!(
            "gemma4:{}",
            "a".repeat(MAX_OLLAMA_MODEL_LEN + 1 - "gemma4:".len())
        );
        assert!(matches!(
            validate_ollama_model(&over_limit),
            Err(CoreError::InvalidModel { .. })
        ));

        for bad in [
            "",
            " ",
            ".hidden",
            "-leading-dash",
            "_leading_underscore",
            ":leading-colon",
            "gemma4:",
            "gemma4::31b",
            "gemma4:-31b",
            "a:b:c",
            "gemma4..31b",
            "../evil",
            "gemma4/31b",
            "gemma4\\31b",
            "gemma4?k=v",
            "gemma4#frag",
            "gemma4%2f",
            "gemma4;x",
            "gemma4\n",
            "gemma4\0",
            "gemma4\u{200b}",
            " gemma4:31b",
            "gemma4:31b ",
            "gemini",
            "GEMINI",
            "gemini-4-hydrogen",
            "Gemini-4-Carbon",
            "gemini.custom",
            "gemini:latest",
            "gpt-6.2-sol",
            "GPT-6.2-Astra",
            "codex-next",
        ] {
            assert!(
                matches!(
                    validate_ollama_model(bad),
                    Err(CoreError::InvalidModel { .. })
                ),
                "expected InvalidModel for '{bad:?}'"
            );
            assert!(
                !is_ollama_model(bad),
                "expected !is_ollama_model for '{bad:?}'"
            );
        }

        for expected_ollama in [
            "kimi-k3.1-pro",
            "gemma4:31b",
            "gpt-oss:120b",
            "gpt-oss:20b",
            "gpt-oss-120b",
            "gemma3:27b",
            "qwen3:32b",
            "llama4:scout",
        ] {
            assert!(
                is_ollama_model(expected_ollama),
                "expected is_ollama_model('{expected_ollama}')"
            );
        }
        for not_ollama in ["claude-4-opus", "gemini-4-hydrogen", "gpt-6.2-sol"] {
            assert!(
                !is_ollama_model(not_ollama),
                "expected !is_ollama_model('{not_ollama}')"
            );
        }
    }

    #[test]
    fn is_codex_model_excludes_gpt_oss_variants_across_delimiters() {
        for gpt_oss in [
            "gpt-oss:120b",
            "gpt-oss:20b",
            "gpt-oss-120b",
            "gpt-oss-20b",
            "GPT-OSS-120B",
            "gpt-oss",
        ] {
            assert!(
                !is_codex_model(gpt_oss),
                "expected !is_codex_model('{gpt_oss}')"
            );
        }
        assert!(is_codex_model("gpt-6.2-sol"));
        assert!(is_codex_model("gpt-5.4"));
    }

    #[test]
    fn normalize_enabled_ollama_models_supports_empty_pause_dedup_and_fail_closed() {
        assert_eq!(
            normalize_enabled_ollama_models(Vec::new()).unwrap(),
            Vec::<String>::new()
        );

        let deduped = normalize_enabled_ollama_models(vec![
            "gemma4:31b".to_string(),
            "kimi-k3.1-pro".to_string(),
            "gemma4:31b".to_string(),
            "gpt-oss:120b".to_string(),
        ])
        .unwrap();
        assert_eq!(
            deduped,
            vec![
                "gemma4:31b".to_string(),
                "kimi-k3.1-pro".to_string(),
                "gpt-oss:120b".to_string(),
            ]
        );

        for bad in [
            "gemini-4-hydrogen",
            "gpt-6.2-sol",
            "../evil",
            "",
            "gemma4:",
            "a:b:c",
        ] {
            assert!(matches!(
                normalize_enabled_ollama_models(
                    vec!["kimi-k3.1-pro".to_string(), bad.to_string(),]
                ),
                Err(CoreError::InvalidModel { .. })
            ));
        }
    }

    #[test]
    fn canonicalize_model_id_unifies_variants_prefixes_ollama_and_sanitizes() {
        assert_eq!(MAX_MODEL_ID_LEN, 128);

        let cases: &[(&str, Option<&str>)] = &[
            // Tiered & effort suffixes (including reversed/chained orders)
            ("gemini-4-hydrogen-tiered-high", Some("gemini-4-hydrogen")),
            ("gemini-4-hydrogen-tiered-xhigh", Some("gemini-4-hydrogen")),
            ("gemini-4-hydrogen-high-tiered", Some("gemini-4-hydrogen")),
            (
                "gemini-4-hydrogen-tiered-high-tiered",
                Some("gemini-4-hydrogen"),
            ),
            ("gemini-4-hydrogen-tiered", Some("gemini-4-hydrogen")),
            ("gemini-4-hydrogen-medium", Some("gemini-4-hydrogen")),
            ("gemini-4-neon-high", Some("gemini-4-neon")),
            ("gemini-4-carbon-low", Some("gemini-4-carbon")),
            ("claude-opus-5-5-medium", Some("claude-opus-5-5")),
            ("claude-sonnet-5-5-medium", Some("claude-sonnet-5-5")),
            ("gpt-6.2-sol-xhigh", Some("gpt-6.2-sol")),
            ("gpt-6.2-astra-high", Some("gpt-6.2-astra")),
            ("model-low-high", Some("model")),
            // Prefixes & Vertex/Gemini resource paths (case-insensitive)
            ("companion/gpt-6.2-sol-xhigh", Some("gpt-6.2-sol")),
            ("gemini-api://gpt-6.2-astra-medium", Some("gpt-6.2-astra")),
            ("models/gemini-3.8-pro", Some("gemini-3.8-pro")),
            ("MODELS/gemini-4-hydrogen-high", Some("gemini-4-hydrogen")),
            ("v1/models/gemini-4-neon-medium", Some("gemini-4-neon")),
            (
                "v1beta/models/gemini-4-hydrogen-high",
                Some("gemini-4-hydrogen"),
            ),
            (
                "v1internal/models/claude-opus-5-5-medium",
                Some("claude-opus-5-5"),
            ),
            (
                "publishers/google/models/gemini-4-carbon-high",
                Some("gemini-4-carbon"),
            ),
            (
                "projects/p/locations/l/models/gemini-4-carbon-high",
                Some("gemini-4-carbon"),
            ),
            (
                "gemini-api://companion/models/gemini-4-neon-medium",
                Some("gemini-4-neon"),
            ),
            // Case-insensitive curated Ollama lookup
            ("companion/Kimi-K3.1-Pro-High", Some("kimi-k3.1-pro")),
            ("COMPANION/kimi-k3.1-pro-max", Some("kimi-k3.1-pro")),
            ("companion/kimi-k3.1-pro-medium", Some("kimi-k3.1-pro")),
            ("companion/glm-5.3-low", Some("glm-5.3")),
            ("companion/glm-5.3-flash-low", Some("glm-5.3-flash")),
            ("companion/muse-spark-open-xhigh", Some("muse-spark-open")),
            (
                "companion/deepseek-v4-pro:0813-high",
                Some("deepseek-v4-pro:0813"),
            ),
            (
                "companion/deepseek-v4.1-flash:1017-max",
                Some("deepseek-v4.1-flash:1017"),
            ),
            ("companion/gpt-oss:120b-medium", Some("gpt-oss:120b")),
            // Curated Bool Ollama (-on / -off)
            ("companion/hy4-on", Some("hy4")),
            ("gemini-api://hy4-off", Some("hy4")),
            ("companion/mimo-v2.6-pro-on", Some("mimo-v2.6-pro")),
            ("gemini-api://mimo-v2.6-pro-off", Some("mimo-v2.6-pro")),
            ("companion/gemma4:31b-on", Some("gemma4:31b")),
            ("GEMINI-API://Gemma4:31B-OFF", Some("gemma4:31b")),
            // Preserved non-curated Ollama, HuggingFace refs, :tag, namespace/model:tag, and non-Bool *-on
            ("companion/qwen-max", Some("qwen-max")),
            ("qwen3-max", Some("qwen3-max")),
            ("gemini-api://qwen2.5-max", Some("qwen2.5-max")),
            (
                "hf.co/myuser/models/qwen-max",
                Some("hf.co/myuser/models/qwen-max"),
            ),
            (
                "hf.co/myuser/models/qwen3-max",
                Some("hf.co/myuser/models/qwen3-max"),
            ),
            (
                "v1beta/models/hf.co/myuser/models/qwen-max",
                Some("hf.co/myuser/models/qwen-max"),
            ),
            ("gemini-api://gemma4:31b", Some("gemma4:31b")),
            ("companion/gpt-oss:120b", Some("gpt-oss:120b")),
            ("library/gemma4:31b", Some("library/gemma4:31b")),
            ("companion/custom-model-on", Some("custom-model-on")),
            ("companion/custom-model-off", Some("custom-model-off")),
            ("companion/qwen-on", Some("qwen-on")),
            ("companion/mistral-large-4-on", Some("mistral-large-4-on")),
            ("companion/kimi-k3.1-pro-on", Some("kimi-k3.1-pro-on")),
            ("gemini-4-hydrogen-on", Some("gemini-4-hydrogen-on")),
            // Sanitization & empty fallbacks
            ("  mod\"el\\\n\r\t\x00🌍-ok  ", Some("model-ok")),
            ("gemini-4-hydrogen-high\n\x00", Some("gemini-4-hydrogen")),
            ("", None),
            ("   \n\t\"\\", None),
            ("gemini-api://", None),
            ("models/", None),
            ("companion/", None),
        ];

        for (raw, expected) in cases {
            let actual_opt = try_canonicalize_model_id(raw);
            assert_eq!(
                actual_opt.as_deref(),
                *expected,
                "try_canonicalize_model_id({raw:?})"
            );
            let actual = canonicalize_model_id(raw);
            assert_eq!(
                actual,
                expected.unwrap_or("unknown"),
                "canonicalize_model_id({raw:?})"
            );
            // Strict idempotency: f(f(x)) == f(x) for every input.
            if let Some(canon) = actual_opt {
                assert_eq!(
                    try_canonicalize_model_id(&canon).as_deref(),
                    Some(canon.as_str()),
                    "try_canonicalize_model_id must be idempotent for {raw:?} -> {canon:?}"
                );
            }
            assert_eq!(
                canonicalize_model_id(&actual),
                actual,
                "canonicalize_model_id must be idempotent for {raw:?} -> {actual:?}"
            );
        }

        // Length-cap boundary idempotency cases (128-char truncation must not expose unstripped suffixes).
        let boundary_base = "a".repeat(124);
        for raw_boundary in [
            format!("{boundary_base}-low-high"),
            format!("{boundary_base}-lowz"),
        ] {
            let canon = canonicalize_model_id(&raw_boundary);
            assert_eq!(canon, boundary_base, "boundary({raw_boundary:?})");
            assert_eq!(
                canonicalize_model_id(&canon),
                canon,
                "boundary idempotent({raw_boundary:?})"
            );
        }
        let slash_boundary = format!("{}/x", "a".repeat(127));
        let canon_slash = canonicalize_model_id(&slash_boundary);
        assert_eq!(canon_slash, "a".repeat(127));
        assert_eq!(canonicalize_model_id(&canon_slash), canon_slash);

        let long = format!("gemini-4-{}", "a".repeat(200));
        let canon_long = canonicalize_model_id(&long);
        assert_eq!(canon_long.len(), MAX_MODEL_ID_LEN);
        assert_eq!(canonicalize_model_id(&canon_long), canon_long);
        assert_eq!(sanitize_model_id("mod\"el\\\n\r\t\x00🌍-ok"), "model-ok");
        assert_eq!(sanitize_model_id(" \n\t\"\\"), "unknown");
    }
}
