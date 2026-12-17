use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::CoreError;

use super::OllamaThinkingSupport;
use super::routing::{CanonicalModelRef, MAX_ROUTING_SLUG_LEN, ProviderId, encode_routing_slug};

pub const OLLAMA_LOCAL_BACKEND_LABEL: &str = "Ollama Local";
pub const DEFAULT_OLLAMA_LOCAL_BASE_URL: &str = "http://127.0.0.1:11434";
pub const MAX_OLLAMA_LOCAL_MODEL_LEN: usize = 160;
pub const MAX_OLLAMA_LOCAL_ENABLED_MODELS: usize = 100;
pub const MIN_OLLAMA_LOCAL_NUM_CTX: u64 = 512;
pub const MAX_OLLAMA_LOCAL_NUM_CTX: u64 = 16_777_216;

const LEVELS_LOW_MED_HIGH: &[&str] = &["low", "medium", "high"];
const LEVELS_LOW_MED_HIGH_MAX: &[&str] = &["low", "medium", "high", "max"];
const LEVELS_LOW_HIGH_MAX: &[&str] = &["low", "high", "max"];
const LEVELS_LOW_MED_HIGH_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];

/// Live metadata discovered for a locally pulled Ollama model via `GET /api/tags` + `POST /api/show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalOllamaModelInfo {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantization_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_thinking: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_default: Option<String>,
    #[serde(default)]
    pub thinking_allow_disable: bool,
}

impl LocalOllamaModelInfo {
    /// Maps dynamic `/api/show` thinking metadata onto the shared `OllamaThinkingSupport` contract.
    pub fn thinking_support(&self) -> OllamaThinkingSupport {
        if !self.supports_thinking {
            return OllamaThinkingSupport::None;
        }
        let level_refs: Vec<&str> = self.thinking_levels.iter().map(String::as_str).collect();
        let matched: Option<(&'static [&'static str], &'static str)> = match level_refs.as_slice() {
            ["low", "medium", "high"] => Some((LEVELS_LOW_MED_HIGH, "medium")),
            ["low", "medium", "high", "max"] => Some((LEVELS_LOW_MED_HIGH_MAX, "medium")),
            ["low", "high", "max"] => Some((LEVELS_LOW_HIGH_MAX, "high")),
            ["low", "medium", "high", "xhigh"] => Some((LEVELS_LOW_MED_HIGH_XHIGH, "medium")),
            _ => None,
        };
        if let Some((values, fallback_default)) = matched {
            let default = self
                .thinking_default
                .as_deref()
                .and_then(|d| values.iter().copied().find(|v| v.eq_ignore_ascii_case(d)))
                .unwrap_or(fallback_default);
            return OllamaThinkingSupport::Levels {
                values,
                default,
                allow_disable: self.thinking_allow_disable,
            };
        }
        OllamaThinkingSupport::Bool { default: true }
    }
}

/// Formats a clean human-readable display name for a local Ollama model tag,
/// stripping a trailing `:latest` suffix while preserving explicit quantization/size tags.
pub fn ollama_local_display_name(model_id: &str) -> String {
    let trimmed = model_id.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() > ":latest".len()
        && bytes[bytes.len() - ":latest".len()..].eq_ignore_ascii_case(b":latest")
    {
        trimmed[..trimmed.len() - ":latest".len()].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Formats a Local Ollama display name with its picker backend suffix.
pub fn ollama_local_picker_display_name(model_id: &str) -> String {
    format!(
        "{} ({OLLAMA_LOCAL_BACKEND_LABEL})",
        ollama_local_display_name(model_id)
    )
}

/// Validates an optional `num_ctx` override for Local Ollama (`512..=16_777_216`).
pub fn validate_ollama_local_num_ctx(num_ctx: u64) -> Result<(), CoreError> {
    if !(MIN_OLLAMA_LOCAL_NUM_CTX..=MAX_OLLAMA_LOCAL_NUM_CTX).contains(&num_ctx) {
        return Err(CoreError::InvalidField {
            field: "ollama_local.num_ctx".to_string(),
            reason: format!(
                "must be between {MIN_OLLAMA_LOCAL_NUM_CTX} and {MAX_OLLAMA_LOCAL_NUM_CTX}"
            ),
        });
    }
    Ok(())
}

/// Validates a Local Ollama model identifier (including namespaced Hugging Face / OCI tags like
/// `qwen3:32b` or `hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M`).
///
/// Enforces ASCII `[a-zA-Z0-9._:/-]`, alphanumeric start, non-empty path segments free of `.`
/// and `..`, no empty/trailing `:`, and ensures the canonical `olocal--` wire slug fits within
/// [`MAX_ROUTING_SLUG_LEN`] (with room for an optional `~e<effort>` suffix).
pub fn validate_ollama_local_model_id(model: &str) -> Result<(), CoreError> {
    if model.len() > MAX_OLLAMA_LOCAL_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "ollama_local model ID exceeds maximum length of {MAX_OLLAMA_LOCAL_MODEL_LEN} characters"
            ),
        });
    }
    let bytes = model.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-' | b':' | b'/'))
        || model.contains("..")
    {
        return Err(CoreError::InvalidModel {
            reason: "ollama_local model ID must be non-empty ASCII matching [a-zA-Z0-9._:/-] starting with an alphanumeric character and free of '..'"
                .to_string(),
        });
    }
    if model.ends_with('/') || model.ends_with(':') {
        return Err(CoreError::InvalidModel {
            reason: "ollama_local model ID must not end with '/' or ':'".to_string(),
        });
    }
    for segment in model.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.starts_with(':')
            || segment.ends_with(':')
            || segment.contains("::")
        {
            return Err(CoreError::InvalidModel {
                reason: "ollama_local model ID contains an invalid path or tag segment".to_string(),
            });
        }
    }
    if let Some(last_segment) = model.rsplit('/').next()
        && let Some((_, tag)) = last_segment.split_once(':')
        && (tag.is_empty() || tag.contains(':') || !tag.as_bytes()[0].is_ascii_alphanumeric())
    {
        return Err(CoreError::InvalidModel {
            reason: "ollama_local model tag after ':' must be non-empty, contain no additional ':', and start with an alphanumeric character"
                .to_string(),
        });
    }
    let encoded_len = encode_routing_slug(
        &CanonicalModelRef {
            provider: ProviderId::OllamaLocal,
            upstream_model: model.to_string(),
        },
        None,
    )
    .len();
    // Reserve space for longest effort suffix (`~eminimal` = 9 bytes).
    if encoded_len + 9 > MAX_ROUTING_SLUG_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "ollama_local model ID encoded routing slug exceeds maximum length of {MAX_ROUTING_SLUG_LEN} bytes"
            ),
        });
    }
    Ok(())
}

/// Validates every model ID in `models` via [`validate_ollama_local_model_id`], enforces the
/// 100-model slot cap, and deduplicates entries while preserving first-seen order.
pub fn normalize_enabled_ollama_local_models(
    models: Vec<String>,
) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        validate_ollama_local_model_id(&model)?;
        if seen.insert(model.clone()) {
            normalized.push(model);
        }
    }
    if normalized.len() > MAX_OLLAMA_LOCAL_ENABLED_MODELS {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "ollama_local enabled_models exceeds maximum of {MAX_OLLAMA_LOCAL_ENABLED_MODELS} models"
            ),
        });
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_local_ollama_model_ids_including_hf_and_rejects_malformed() {
        for valid in [
            "llama3.3:latest",
            "qwen3:32b",
            "deepseek-r1:14b-qwen-distill-q4_K_M",
            "gemma4:31b",
            "gpt-oss:20b",
            "user/custom-model:v1",
            "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M",
            "registry.local:5000/team/coder:v2",
        ] {
            validate_ollama_local_model_id(valid)
                .unwrap_or_else(|e| panic!("expected valid '{valid}', got {e}"));
        }

        for invalid in [
            "",
            " qwen3:32b",
            "qwen3:32b ",
            "-leading-dash",
            ".hidden",
            "foo/../bar",
            "foo/./bar",
            "foo//bar",
            "/leading/slash",
            "trailing/slash/",
            "qwen3:",
            "qwen3::latest",
            "qwen3:a:b",
            "qwen3:-badtag",
            "qwen3?query=1",
            "qwen3#frag",
            "qwen3\\win",
            "qwen3%20space",
            "qwen3~tilde",
        ] {
            assert!(
                validate_ollama_local_model_id(invalid).is_err(),
                "expected invalid '{invalid}'"
            );
        }
    }

    #[test]
    fn display_name_strips_latest_only_and_formats_picker_suffix() {
        assert_eq!(ollama_local_display_name("llama3.3:latest"), "llama3.3");
        assert_eq!(ollama_local_display_name("llama3.3:LATEST"), "llama3.3");
        assert_eq!(ollama_local_display_name("qwen3:32b"), "qwen3:32b");
        assert_eq!(ollama_local_display_name("模型テスト"), "模型テスト");
        assert_eq!(ollama_local_display_name("模型テスト:latest"), "模型テスト");
        assert_eq!(
            ollama_local_picker_display_name("llama3.3:latest"),
            "llama3.3 (Ollama Local)"
        );
        assert_eq!(
            ollama_local_picker_display_name("qwen3:32b"),
            "qwen3:32b (Ollama Local)"
        );
    }

    #[test]
    fn thinking_support_maps_levels_bool_and_none() {
        let mut info = LocalOllamaModelInfo {
            id: "qwen3:32b".to_string(),
            display_name: "qwen3:32b".to_string(),
            context_window: Some(131_072),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: None,
            supports_tools: true,
            supports_vision: false,
            supports_thinking: false,
            thinking_levels: Vec::new(),
            thinking_default: None,
            thinking_allow_disable: true,
        };
        assert_eq!(info.thinking_support(), OllamaThinkingSupport::None);

        info.supports_thinking = true;
        assert_eq!(
            info.thinking_support(),
            OllamaThinkingSupport::Bool { default: true }
        );

        info.thinking_levels = vec!["low".into(), "medium".into(), "high".into()];
        info.thinking_default = Some("high".into());
        assert_eq!(
            info.thinking_support(),
            OllamaThinkingSupport::Levels {
                values: &["low", "medium", "high"],
                default: "high",
                allow_disable: true,
            }
        );
    }

    #[test]
    fn num_ctx_validation_enforces_bounds() {
        assert!(validate_ollama_local_num_ctx(511).is_err());
        assert!(validate_ollama_local_num_ctx(512).is_ok());
        assert!(validate_ollama_local_num_ctx(32_768).is_ok());
        assert!(validate_ollama_local_num_ctx(MAX_OLLAMA_LOCAL_NUM_CTX).is_ok());
        assert!(validate_ollama_local_num_ctx(MAX_OLLAMA_LOCAL_NUM_CTX + 1).is_err());
    }
}
