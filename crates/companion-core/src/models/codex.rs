use std::borrow::Cow;
use std::collections::HashSet;

use crate::config::CoreError;

use super::{ModelPreset, compute_compaction_window};

pub const FALLBACK_CODEX_CONTEXT_WINDOW: u64 = 272_000;
pub const FALLBACK_CODEX_MAX_OUTPUT_TOKENS: u64 = 128_000;

pub const DEFAULT_CODEX_COMPACTION_WINDOW: u64 = 258_000;
pub const CODEX_COMPACTION_WINDOW_MEDIUM: u64 = 500_000;
pub const CODEX_COMPACTION_WINDOW_MAX: u64 = compute_compaction_window(1_050_000, 128_000);
pub const MIN_CODEX_COMPACTION_WINDOW: u64 = 64_000;
pub const MAX_CODEX_COMPACTION_WINDOW: u64 = CODEX_COMPACTION_WINDOW_MAX;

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

/// Validates an optional Codex compaction window override (`64_000..=783_700` tokens).
pub fn validate_codex_compaction_window(tokens: u64) -> Result<(), CoreError> {
    if !(MIN_CODEX_COMPACTION_WINDOW..=MAX_CODEX_COMPACTION_WINDOW).contains(&tokens) {
        return Err(CoreError::InvalidField {
            field: "codex.compaction_window".to_string(),
            reason: format!(
                "must be between {MIN_CODEX_COMPACTION_WINDOW} and {MAX_CODEX_COMPACTION_WINDOW} tokens"
            ),
        });
    }
    Ok(())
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
