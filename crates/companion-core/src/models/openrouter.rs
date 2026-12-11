use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{ModelPreset, compute_compaction_window};
use crate::config::CoreError;

pub const MAX_OPENROUTER_MODEL_LEN: usize = 160;
/// Exact worst-case encoded slug length is `4 ("or--") + 160 + 1 ("/" -> "~s") + 78 (max colons -> "~c") + 9 ("~eminimal") = 252 <= 256`.
pub const MAX_OPENROUTER_SLUG_LEN: usize = 256;
pub const MAX_OPENROUTER_ENABLED_MODELS: usize = 64;
pub const OPENROUTER_PROXY_SLUG_PREFIX: &str = "or--";
pub const OPENROUTER_BACKEND_LABEL: &str = "OpenRouter";
pub const FALLBACK_OPENROUTER_CONTEXT_WINDOW: u64 = 128_000;
pub const FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS: u64 = 16_384;
/// Cap for injected OpenRouter `maxOutputTokens` in CloudCode `FetchAvailableModelsResponse`
/// so models advertising ~944k output tokens do not collapse Antigravity's compaction window.
pub const MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS: u64 = 128_000;

/// Reasoning effort level supported by OpenRouter's unified `reasoning.effort` parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenRouterReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
}

impl OpenRouterReasoningEffort {
    pub const ALL: [Self; 5] = [
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        }
    }
}

impl fmt::Display for OpenRouterReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OpenRouterReasoningEffort {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::XHigh),
            _ => Err(CoreError::InvalidModel {
                reason: "invalid OpenRouter reasoning effort (expected minimal, low, medium, high, or xhigh)"
                    .to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedOpenRouterModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub short_label: &'static str,
    pub family_hint: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub compaction_window: u64,
    pub supports_vision: bool,
    pub default_reasoning: bool,
    pub effort_variants: &'static [OpenRouterReasoningEffort],
    pub default_effort: Option<OpenRouterReasoningEffort>,
    pub default_enabled: bool,
}

const EFFORT_LOW_MED_HIGH_XHIGH: &[OpenRouterReasoningEffort] = &[
    OpenRouterReasoningEffort::Low,
    OpenRouterReasoningEffort::Medium,
    OpenRouterReasoningEffort::High,
    OpenRouterReasoningEffort::XHigh,
];
const EFFORT_LOW_MED_HIGH: &[OpenRouterReasoningEffort] = &[
    OpenRouterReasoningEffort::Low,
    OpenRouterReasoningEffort::Medium,
    OpenRouterReasoningEffort::High,
];
const EFFORT_MED_HIGH: &[OpenRouterReasoningEffort] = &[
    OpenRouterReasoningEffort::Medium,
    OpenRouterReasoningEffort::High,
];

/// Capability-ordered curated starter catalog for OpenRouter.
pub const CURATED_OPENROUTER_MODELS: &[CuratedOpenRouterModel] = &[
    CuratedOpenRouterModel {
        id: "anthropic/claude-opus-5.5",
        display_name: "Claude Opus 5.5 (OpenRouter)",
        short_label: "Claude Opus 5.5",
        family_hint: "claude",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_000_000, 128_000),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_LOW_MED_HIGH_XHIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "anthropic/claude-sonnet-5.5",
        display_name: "Claude Sonnet 5.5 (OpenRouter)",
        short_label: "Claude Sonnet 5.5",
        family_hint: "claude",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_000_000, 128_000),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_LOW_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::Medium),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "openai/gpt-6.3-astra",
        display_name: "GPT-6.3 Astra (OpenRouter)",
        short_label: "GPT-6.3 Astra",
        family_hint: "openai",
        context_window: 1_050_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_050_000, 128_000),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_LOW_MED_HIGH_XHIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "google/gemini-4-neon",
        display_name: "Gemini 4 Neon (OpenRouter)",
        short_label: "Gemini 4 Neon",
        family_hint: "gemini",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        compaction_window: compute_compaction_window(1_048_576, 65_536),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_LOW_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "moonshotai/kimi-k3.1-pro",
        display_name: "Kimi K3.1 Pro (OpenRouter)",
        short_label: "Kimi K3.1 Pro",
        family_hint: "kimi",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        compaction_window: compute_compaction_window(1_048_576, 65_536),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "deepseek/deepseek-v4.1-flash",
        display_name: "DeepSeek V4.1 Flash (OpenRouter)",
        short_label: "DeepSeek V4.1 Flash",
        family_hint: "deepseek",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        compaction_window: compute_compaction_window(1_048_576, 65_536),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: true,
    },
    CuratedOpenRouterModel {
        id: "z-ai/glm-5.4",
        display_name: "GLM-5.4 (OpenRouter)",
        short_label: "GLM-5.4",
        family_hint: "zai",
        context_window: 1_048_576,
        max_output_tokens: 65_536,
        compaction_window: compute_compaction_window(1_048_576, 65_536),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: false,
    },
    CuratedOpenRouterModel {
        id: "qwen/qwen4-max",
        display_name: "Qwen4 Max (OpenRouter)",
        short_label: "Qwen4 Max",
        family_hint: "qwen",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        compaction_window: compute_compaction_window(1_000_000, 128_000),
        supports_vision: true,
        default_reasoning: true,
        effort_variants: EFFORT_MED_HIGH,
        default_effort: Some(OpenRouterReasoningEffort::High),
        default_enabled: false,
    },
];

pub fn default_enabled_openrouter_models() -> Vec<String> {
    CURATED_OPENROUTER_MODELS
        .iter()
        .filter(|m| m.default_enabled)
        .map(|m| m.id.to_string())
        .collect()
}

pub fn find_curated_openrouter_model(id: &str) -> Option<&'static CuratedOpenRouterModel> {
    CURATED_OPENROUTER_MODELS.iter().find(|m| m.id == id)
}

pub fn curated_openrouter_model_presets() -> Vec<ModelPreset> {
    CURATED_OPENROUTER_MODELS
        .iter()
        .map(|m| ModelPreset {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            short_label: m.short_label.to_string(),
        })
        .collect()
}

/// Returns the human-readable picker display name for a canonical OpenRouter model ID.
pub fn openrouter_display_name(canonical_id: &str) -> String {
    if let Some(curated) = find_curated_openrouter_model(canonical_id) {
        curated.display_name.to_string()
    } else {
        format!("{canonical_id} ({OPENROUTER_BACKEND_LABEL})")
    }
}

/// Maps a canonical OpenRouter model ID (`<provider>/<model>`) to a family icon hint.
pub fn openrouter_family_hint(canonical_id: &str) -> &'static str {
    if let Some(curated) = find_curated_openrouter_model(canonical_id) {
        return curated.family_hint;
    }
    let provider = canonical_id
        .split_once('/')
        .map(|(org, _)| org)
        .unwrap_or(canonical_id);
    if provider.eq_ignore_ascii_case("anthropic") {
        "claude"
    } else if provider.eq_ignore_ascii_case("openai") {
        "openai"
    } else if provider.eq_ignore_ascii_case("google") {
        "gemini"
    } else if provider.eq_ignore_ascii_case("deepseek") {
        "deepseek"
    } else if provider.eq_ignore_ascii_case("qwen") {
        "qwen"
    } else if provider.eq_ignore_ascii_case("meta-llama") || provider.eq_ignore_ascii_case("meta") {
        "meta"
    } else if provider.eq_ignore_ascii_case("mistralai") {
        "mistral"
    } else if provider.eq_ignore_ascii_case("nvidia") {
        "nvidia"
    } else if provider.eq_ignore_ascii_case("z-ai") {
        "zai"
    } else if provider.eq_ignore_ascii_case("minimax") {
        "minimax"
    } else if provider.eq_ignore_ascii_case("moonshotai") {
        "kimi"
    } else if provider.eq_ignore_ascii_case("tencent") {
        "hunyuan"
    } else if provider.eq_ignore_ascii_case("xiaomi") {
        "xiaomi"
    } else if provider.eq_ignore_ascii_case("x-ai") {
        "xai"
    } else {
        "openrouter"
    }
}

/// Validates a canonical OpenRouter model ID (`<provider>/<model>[:<tag>]`), preserving exact ASCII case:
/// - Length `3..=MAX_OPENROUTER_MODEL_LEN` (`160`).
/// - Printable `[a-zA-Z0-9._:/-]`, free of `..` and whitespace.
/// - Exactly one `/` separating `<provider>` and `<model>`.
/// - `<provider>` starts and ends with `[a-zA-Z0-9]` with interior bytes in `[a-zA-Z0-9._-]`.
/// - `<model>` starts with `[a-zA-Z0-9]`, remaining bytes in `[a-zA-Z0-9._:-]`, no trailing `:` and no `::`.
pub fn validate_openrouter_model_id(id: &str) -> Result<(), CoreError> {
    if id.len() < 3 || id.len() > MAX_OPENROUTER_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "openrouter model ID must be between 3 and {MAX_OPENROUTER_MODEL_LEN} characters"
            ),
        });
    }
    if id.contains("..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
    {
        return Err(CoreError::InvalidModel {
            reason: "openrouter model ID must match [a-zA-Z0-9._:/-] without whitespace or '..'"
                .to_string(),
        });
    }
    let Some((provider, model)) = id.split_once('/') else {
        return Err(CoreError::InvalidModel {
            reason: "openrouter model ID must have '<provider>/<model>' format".to_string(),
        });
    };
    if model.contains('/') {
        return Err(CoreError::InvalidModel {
            reason: "openrouter model ID must contain exactly one '/'".to_string(),
        });
    }

    let p_bytes = provider.as_bytes();
    if p_bytes.is_empty()
        || !p_bytes[0].is_ascii_alphanumeric()
        || !p_bytes[p_bytes.len() - 1].is_ascii_alphanumeric()
        || !p_bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
    {
        return Err(CoreError::InvalidModel {
            reason: "openrouter provider segment must start and end with ASCII alphanumeric characters and contain only [a-zA-Z0-9._-]"
                .to_string(),
        });
    }

    let m_bytes = model.as_bytes();
    if m_bytes.is_empty()
        || !m_bytes[0].is_ascii_alphanumeric()
        || model.ends_with(':')
        || model.contains("::")
    {
        return Err(CoreError::InvalidModel {
            reason: "openrouter model segment must start with an ASCII alphanumeric character without empty or trailing ':' tags"
                .to_string(),
        });
    }

    Ok(())
}

/// Validates every OpenRouter model ID in `models`, deduplicates entries preserving first-seen order,
/// and enforces the `MAX_OPENROUTER_ENABLED_MODELS` (`64`) cap. An empty list is valid (pause).
pub fn normalize_enabled_openrouter_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len().min(MAX_OPENROUTER_ENABLED_MODELS));
    let mut normalized = Vec::with_capacity(models.len().min(MAX_OPENROUTER_ENABLED_MODELS));
    for model in models {
        validate_openrouter_model_id(&model)?;
        if seen.insert(model.clone()) {
            if normalized.len() >= MAX_OPENROUTER_ENABLED_MODELS {
                return Err(CoreError::InvalidModel {
                    reason: format!(
                        "openrouter enabled_models exceeds maximum of {MAX_OPENROUTER_ENABLED_MODELS} models"
                    ),
                });
            }
            normalized.push(model);
        }
    }
    Ok(normalized)
}

/// Encodes a canonical OpenRouter model ID and optional reasoning effort into a strictly bijective,
/// RFC 3986 `reg-name` / Go `url.Parse` safe proxy slug prefixed with `"or--"`.
///
/// Escaping rules: `~` -> `~0`, `/` -> `~s`, `:` -> `~c`, optional effort -> `~e<effort>`.
pub fn openrouter_to_proxy_slug(
    canonical_id: &str,
    effort: Option<OpenRouterReasoningEffort>,
) -> String {
    let extra = effort.map_or(0, |e| 2 + e.as_str().len());
    let mut slug =
        String::with_capacity(OPENROUTER_PROXY_SLUG_PREFIX.len() + canonical_id.len() + 4 + extra);
    slug.push_str(OPENROUTER_PROXY_SLUG_PREFIX);
    for ch in canonical_id.chars() {
        match ch {
            '~' => slug.push_str("~0"),
            '/' => slug.push_str("~s"),
            ':' => slug.push_str("~c"),
            other => slug.push(other),
        }
    }
    if let Some(eff) = effort {
        slug.push_str("~e");
        slug.push_str(eff.as_str());
    }
    slug
}

/// Decodes a proxy slug (`or--...`) back into `(canonical_openrouter_id, optional_effort)`.
///
/// Strictly bijective: rejects unknown `~X` escapes, trailing `~`, duplicate `~e`, raw `/` or `:`,
/// excessive lengths (`> MAX_OPENROUTER_SLUG_LEN`), or decoded IDs failing
/// [`validate_openrouter_model_id`].
pub fn parse_openrouter_proxy_slug(
    slug: &str,
) -> Option<(String, Option<OpenRouterReasoningEffort>)> {
    if slug.len() > MAX_OPENROUTER_SLUG_LEN {
        return None;
    }
    let rest = slug.strip_prefix(OPENROUTER_PROXY_SLUG_PREFIX)?;
    if rest.is_empty()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
    {
        return None;
    }

    let bytes = rest.as_bytes();
    let mut decoded = String::with_capacity(rest.len());
    let mut effort: Option<OpenRouterReasoningEffort> = None;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'~' {
            let next = *bytes.get(i + 1)?;
            match next {
                b'0' => {
                    decoded.push('~');
                    i += 2;
                }
                b's' => {
                    decoded.push('/');
                    i += 2;
                }
                b'c' => {
                    decoded.push(':');
                    i += 2;
                }
                b'e' => {
                    let eff_str = &rest[i + 2..];
                    effort = Some(eff_str.parse::<OpenRouterReasoningEffort>().ok()?);
                    break;
                }
                _ => return None,
            }
        } else {
            decoded.push(b as char);
            i += 1;
        }
    }

    validate_openrouter_model_id(&decoded).ok()?;
    Some((decoded, effort))
}

/// Returns `true` iff `s` is a valid OpenRouter proxy slug (`or--...`).
pub fn is_openrouter_proxy_slug(s: &str) -> bool {
    parse_openrouter_proxy_slug(s).is_some()
}

/// Attempts to strip a `-<effort>` suffix from a `companion/or--<base>-<effort>` key when it
/// corresponds to an effort variant of a curated OpenRouter model.
pub(super) fn canonicalize_companion_openrouter_effort_slug(cleaned: &str) -> Option<String> {
    if cleaned.contains("~e") {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    let (suffix_len, effort) = if lower.ends_with("-minimal") {
        (8, OpenRouterReasoningEffort::Minimal)
    } else if lower.ends_with("-medium") {
        (7, OpenRouterReasoningEffort::Medium)
    } else if lower.ends_with("-xhigh") {
        (6, OpenRouterReasoningEffort::XHigh)
    } else if lower.ends_with("-high") {
        (5, OpenRouterReasoningEffort::High)
    } else if lower.ends_with("-low") {
        (4, OpenRouterReasoningEffort::Low)
    } else {
        return None;
    };
    let base_slug = &cleaned[..cleaned.len() - suffix_len];
    let (canonical, None) = parse_openrouter_proxy_slug(base_slug)? else {
        return None;
    };
    let curated = find_curated_openrouter_model(&canonical)?;
    if curated.effort_variants.contains(&effort) {
        Some(canonical)
    } else {
        None
    }
}
