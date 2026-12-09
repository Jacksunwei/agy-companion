//! OpenCode Go subscription (<https://opencode.ai/docs/go/>) model catalog and identifiers.
//!
//! OpenCode Go serves many of the same open-weight model IDs as Ollama Cloud (`glm-5.3`,
//! `kimi-k3.1-pro`, ...). To keep proxy routing unambiguous, every OpenCode Go model is exposed
//! to Antigravity under a namespaced ID (`ocgo-<upstream-id>`), while `config.json` and the
//! upstream API use the bare upstream ID.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::Value;

use crate::config::CoreError;
use crate::models::{ModelPreset, compute_compaction_window};

pub const OPENCODE_GO_MODEL_PREFIX: &str = "ocgo-";
pub const OPENCODE_GO_BACKEND_LABEL: &str = "OpenCode Go";
pub const OPENCODE_GO_AUTH_FILENAME: &str = "opencode-go.json";
pub const DEFAULT_OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go";
pub const MAX_OPENCODE_GO_MODEL_LEN: usize = 96;
pub const FALLBACK_OPENCODE_GO_CONTEXT_WINDOW: u64 = 200_000;
pub const FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS: u64 = 32_768;
/// Upper bound advertised to Antigravity for a single response.
pub const MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS: u64 = 131_072;
/// Upper bound accepted from the live catalog for a context window.
pub const MAX_OPENCODE_GO_CONTEXT_WINDOW: u64 = 8 * 1024 * 1024;

/// Default enabled OpenCode Go models (upstream IDs) injected into Antigravity's model picker.
pub const DEFAULT_ENABLED_OPENCODE_GO_MODELS: &[&str] =
    &["deepseek-v4.1-flash", "muse-spark-1.3-contributor"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedOpenCodeGoModel {
    /// Upstream OpenCode Go model ID (as returned by `GET /v1/models`).
    pub id: &'static str,
    pub display_name: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub supports_vision: bool,
    /// The model streams reasoning in `reasoning_content` and expects it echoed back on
    /// assistant turns (DeepSeek-style interleaved thinking).
    pub reasoning_content_field: bool,
    /// The model is served only through the OpenAI Responses API (`/openai/v1/responses`)
    /// instead of chat-completions.
    pub responses_api: bool,
}

const fn m(
    id: &'static str,
    display_name: &'static str,
    context_window: u64,
    max_output_tokens: u64,
    supports_vision: bool,
    reasoning_content_field: bool,
) -> CuratedOpenCodeGoModel {
    CuratedOpenCodeGoModel {
        id,
        display_name,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_content_field,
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
        reasoning_content_field: false,
        responses_api: true,
    }
}

/// Curated OpenCode Go chat models served natively over OpenAI chat-completions
/// (verified against `GET https://opencode.ai/inference/go/v1/models`, 2026-12-07).
pub const CURATED_OPENCODE_GO_MODELS: &[CuratedOpenCodeGoModel] = &[
    m("glm-5.4", "GLM-5.4", 1_000_000, 131_072, true, true),
    m(
        "kimi-k3.1-pro",
        "Kimi K3.1 Pro",
        1_048_576,
        131_072,
        true,
        true,
    ),
    m(
        "deepseek-v4-pro",
        "DeepSeek V4 Pro",
        1_000_000,
        131_072,
        false,
        true,
    ),
    m("minimax-m4", "MiniMax M4", 1_000_000, 131_072, true, true),
    m(
        "deepseek-v4.1-flash",
        "DeepSeek V4.1 Flash",
        1_000_000,
        131_072,
        true,
        true,
    ),
    m("kimi-k3", "Kimi K3", 1_048_576, 131_072, true, true),
    m("glm-5.3", "GLM-5.3", 1_000_000, 131_072, false, true),
    m(
        "glm-5.3-flash",
        "GLM-5.3 Flash",
        1_000_000,
        131_072,
        true,
        true,
    ),
    m(
        "minimax-m3.1-flash",
        "MiniMax M3.1 Flash",
        1_000_000,
        131_072,
        true,
        true,
    ),
    m(
        "mimo-v2.6-pro",
        "MiMo-V2.6 Pro",
        1_048_576,
        131_072,
        true,
        true,
    ),
    m(
        "mimo-v2.6-flash",
        "MiMo-V2.6 Flash",
        1_048_576,
        131_072,
        true,
        true,
    ),
    m("hy4", "Hy4", 1_048_576, 65_536, true, false),
    m("hy4-flash", "Hy4 Flash", 1_048_576, 65_536, true, true),
    m(
        "hy4-preview",
        "Hy4 Preview",
        1_048_576,
        65_536,
        false,
        false,
    ),
    m("hy3", "Hy3", 256_000, 128_000, false, false),
    m("longcat-2.5", "LongCat-2.5", 1_000_000, 131_072, true, true),
    m("step-5", "Step 5", 1_000_000, 65_536, true, true),
    m(
        "beam-contributor",
        "Beam Contributor",
        1_048_576,
        131_072,
        false,
        true,
    ),
    r(
        "muse-spark-1.3-contributor",
        "Muse Spark 1.3",
        1_048_576,
        131_072,
        true,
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
        false,
    ),
];

pub fn default_enabled_opencode_go_models() -> Vec<String> {
    DEFAULT_ENABLED_OPENCODE_GO_MODELS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// One OpenCode Go model as offered in the picker and used for request routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeGoModelInfo {
    pub id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub supports_vision: bool,
    /// Streams reasoning in `reasoning_content` and expects it echoed back on assistant turns.
    pub reasoning_content_field: bool,
    /// Served through the OpenAI Responses API instead of chat-completions.
    pub responses_api: bool,
    /// Upstream `reasoning_effort` values the model accepts (empty: no effort parameter).
    pub efforts: Vec<&'static str>,
    /// Upstream default effort, when advertised.
    pub default_effort: Option<&'static str>,
}

/// The OpenCode Go models currently known to this process.
///
/// Starts as the built-in [`CURATED_OPENCODE_GO_MODELS`] list and is replaced by the live
/// `GET /v1/models` catalog once it has been fetched ([`install_opencode_go_catalog`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeGoCatalog {
    pub models: Vec<OpenCodeGoModelInfo>,
    /// `true` when built from the live API rather than the built-in list.
    pub live: bool,
}

/// Every effort value OpenCode Go uses, weakest first (`none` disables reasoning).
const EFFORT_VOCABULARY: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn intern_effort(raw: &str) -> Option<&'static str> {
    EFFORT_VOCABULARY.into_iter().find(|e| *e == raw)
}

/// Longest upstream display name accepted from the live catalog.
const MAX_OPENCODE_GO_DISPLAY_NAME_LEN: usize = 80;
/// Upstream model statuses that are not offered.
const UNAVAILABLE_STATUSES: [&str; 3] = ["deprecated", "retired", "disabled"];

impl OpenCodeGoCatalog {
    /// The built-in fallback catalog.
    pub fn seed() -> Self {
        Self {
            models: CURATED_OPENCODE_GO_MODELS
                .iter()
                .map(|m| OpenCodeGoModelInfo {
                    id: m.id.to_string(),
                    display_name: m.display_name.to_string(),
                    context_window: m.context_window,
                    max_output_tokens: m.max_output_tokens,
                    supports_vision: m.supports_vision,
                    reasoning_content_field: m.reasoning_content_field,
                    responses_api: m.responses_api,
                    efforts: seed_reasoning_efforts(m.id).to_vec(),
                    default_effort: None,
                })
                .collect(),
            live: false,
        }
    }

    /// Builds the live catalog from a `GET /v1/models` response body. Chat models served over
    /// chat-completions or the Responses API are kept; embeddings, deprecated models and
    /// entries with unusable IDs are skipped. Fails when no usable model remains.
    pub fn from_models_json(body: &[u8]) -> Result<Self, CoreError> {
        let invalid = |reason: &str| CoreError::InvalidModel {
            reason: format!("opencode go model catalog {reason}"),
        };
        let root: Value = serde_json::from_slice(body).map_err(|_| invalid("is not JSON"))?;
        let entries = root
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("has no data array"))?;
        let mut seen = HashSet::new();
        let models: Vec<OpenCodeGoModelInfo> = entries
            .iter()
            .filter_map(model_info_from_entry)
            .filter(|m| seen.insert(m.id.clone()))
            .collect();
        if models.is_empty() {
            return Err(invalid("lists no usable chat models"));
        }
        Ok(Self { models, live: true })
    }

    pub fn find(&self, upstream_id: &str) -> Option<&OpenCodeGoModelInfo> {
        self.models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(upstream_id))
    }
}

fn model_info_from_entry(entry: &Value) -> Option<OpenCodeGoModelInfo> {
    let id = entry.get("id")?.as_str()?;
    validate_opencode_go_model(id).ok()?;
    if entry
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "chat")
    {
        return None;
    }
    if entry
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| UNAVAILABLE_STATUSES.contains(&s))
    {
        return None;
    }
    let api = entry.get("api")?;
    let chat = api.get("chat-completions").filter(|v| v.is_object());
    let has_responses = api.get("responses").is_some_and(Value::is_object);
    let prefers_responses =
        entry.get("recommended_api").and_then(Value::as_str) == Some("responses");
    let responses_api = match (chat.is_some(), has_responses) {
        (false, false) => return None,
        (false, true) => true,
        (true, false) => false,
        (true, true) => prefers_responses,
    };
    let reasoning_content_field = !responses_api
        && chat
            .and_then(|c| c.pointer("/compatibility/reasoning_field"))
            .and_then(Value::as_str)
            == Some("reasoning_content");

    let positive = |ptr: &str| {
        entry
            .pointer(ptr)
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
    };
    let context_window = positive("/limit/context")
        .unwrap_or(FALLBACK_OPENCODE_GO_CONTEXT_WINDOW)
        .min(MAX_OPENCODE_GO_CONTEXT_WINDOW);
    let max_output_tokens = positive("/limit/output")
        .unwrap_or(FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS)
        .min(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS);
    let supports_vision = entry
        .pointer("/modalities/input")
        .and_then(Value::as_array)
        .is_some_and(|inputs| {
            inputs
                .iter()
                .filter_map(Value::as_str)
                .any(|m| m == "image" || m.starts_with("image/"))
        });

    let reasoning = entry.pointer("/capabilities/reasoning");
    let reasoning_supported = reasoning
        .and_then(|r| r.get("supported"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let efforts: Vec<&'static str> = if reasoning_supported {
        let listed: Vec<&'static str> = reasoning
            .and_then(|r| r.get("effort"))
            .and_then(Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .filter_map(intern_effort)
                    .collect()
            })
            .unwrap_or_default();
        EFFORT_VOCABULARY
            .into_iter()
            .filter(|e| listed.contains(e))
            .collect()
    } else {
        Vec::new()
    };
    let default_effort = reasoning
        .and_then(|r| r.get("default"))
        .filter(|d| d.get("type").and_then(Value::as_str) == Some("effort"))
        .and_then(|d| d.get("value"))
        .and_then(Value::as_str)
        .and_then(intern_effort)
        .filter(|e| efforts.contains(e));

    // Built-in labels stay stable across upstream renames ("DeepSeek V4.1 Flash 1017").
    let display_name = CURATED_OPENCODE_GO_MODELS
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.display_name.to_string())
        .or_else(|| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                // Printable ASCII only: no control, bidi or zero-width characters in the picker.
                .filter(|n| {
                    !n.is_empty()
                        && n.len() <= MAX_OPENCODE_GO_DISPLAY_NAME_LEN
                        && n.chars().all(|c| c == ' ' || c.is_ascii_graphic())
                })
                .map(str::to_string)
        })
        .unwrap_or_else(|| title_case_id(id));

    Some(OpenCodeGoModelInfo {
        id: id.to_string(),
        display_name,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_content_field,
        responses_api,
        efforts,
        default_effort,
    })
}

static LIVE_CATALOG: RwLock<Option<Arc<OpenCodeGoCatalog>>> = RwLock::new(None);

fn seed_catalog() -> Arc<OpenCodeGoCatalog> {
    static SEED: OnceLock<Arc<OpenCodeGoCatalog>> = OnceLock::new();
    Arc::clone(SEED.get_or_init(|| Arc::new(OpenCodeGoCatalog::seed())))
}

/// The catalog in effect: the live one once installed, else the built-in list.
pub fn opencode_go_catalog() -> Arc<OpenCodeGoCatalog> {
    let live = LIVE_CATALOG
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    live.unwrap_or_else(seed_catalog)
}

/// Replaces the catalog used by every lookup in this process.
pub fn install_opencode_go_catalog(catalog: OpenCodeGoCatalog) {
    *LIVE_CATALOG
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(catalog));
}

/// Looks a model up in the catalog in effect.
pub fn find_opencode_go_model(upstream_id: &str) -> Option<OpenCodeGoModelInfo> {
    opencode_go_catalog().find(upstream_id).cloned()
}

/// `false` only when the live catalog is installed and no longer lists the model.
pub fn opencode_go_model_available(upstream_id: &str) -> bool {
    let catalog = opencode_go_catalog();
    !catalog.live || catalog.find(upstream_id).is_some()
}

/// Model choices for the Settings card, in catalog order.
pub fn opencode_go_model_presets() -> Vec<ModelPreset> {
    opencode_go_catalog()
        .models
        .iter()
        .map(|m| ModelPreset {
            id: m.id.clone(),
            display_name: m.display_name.clone(),
            short_label: m.display_name.clone(),
        })
        .collect()
}

/// Validates a bare upstream OpenCode Go model ID (`[a-z0-9][a-z0-9._-]*`, no `..`).
pub fn validate_opencode_go_model(model: &str) -> Result<(), CoreError> {
    let ok = !model.is_empty()
        && model.len() <= MAX_OPENCODE_GO_MODEL_LEN
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && !model.contains("..")
        && model.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(CoreError::InvalidModel {
            reason: format!(
                "opencode go model ID must be 1..={MAX_OPENCODE_GO_MODEL_LEN} lowercase ASCII characters matching [a-z0-9._-] starting with an alphanumeric character and free of '..'"
            ),
        })
    }
}

/// Validates and deduplicates enabled upstream model IDs while preserving order.
pub fn normalize_enabled_opencode_go_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len());
    let mut normalized = Vec::with_capacity(models.len());
    for model in models {
        let trimmed = model.trim().to_string();
        validate_opencode_go_model(&trimmed)?;
        if seen.insert(trimmed.clone()) {
            normalized.push(trimmed);
        }
    }
    Ok(normalized)
}

/// Returns the bare upstream ID when `model` is a namespaced (`ocgo-…`) OpenCode Go model ID.
pub fn opencode_go_upstream_model(model: &str) -> Option<&str> {
    let rest = model.strip_prefix(OPENCODE_GO_MODEL_PREFIX)?;
    validate_opencode_go_model(rest).ok()?;
    Some(rest)
}

/// Returns `true` when `model` is a namespaced (`ocgo-…`) OpenCode Go model ID.
pub fn is_opencode_go_model(model: &str) -> bool {
    opencode_go_upstream_model(model).is_some()
}

/// Builds the namespaced picker/routing ID for an upstream OpenCode Go model ID.
pub fn opencode_go_picker_model_id(upstream_id: &str) -> String {
    format!("{OPENCODE_GO_MODEL_PREFIX}{upstream_id}")
}

/// `(context_window, max_output_tokens, compaction_window, supports_vision)` for an upstream ID.
pub fn opencode_go_model_limits(upstream_id: &str) -> (u64, u64, u64, bool) {
    let (ctx, out, vision) = find_opencode_go_model(upstream_id).map_or(
        (
            FALLBACK_OPENCODE_GO_CONTEXT_WINDOW,
            FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS,
            false,
        ),
        |m| (m.context_window, m.max_output_tokens, m.supports_vision),
    );
    let out = out
        .min(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS)
        .min((ctx / 2).max(1));
    (ctx, out, compute_compaction_window(ctx, out), vision)
}

/// Human-friendly display name for an upstream ID (curated label or title-cased ID).
pub fn opencode_go_display_name(upstream_id: &str) -> String {
    find_opencode_go_model(upstream_id)
        .map_or_else(|| title_case_id(upstream_id), |m| m.display_name)
}

fn title_case_id(upstream_id: &str) -> String {
    upstream_id
        .split('-')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Reasoning effort requested by the client, ordered from weakest to strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpenCodeGoEffort {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl OpenCodeGoEffort {
    fn from_upstream(effort: &str) -> Option<Self> {
        Some(match effort {
            "none" => Self::Off,
            "minimal" => Self::Minimal,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" => Self::XHigh,
            "max" => Self::Max,
            _ => return None,
        })
    }
}

/// Effort levels Antigravity's picker can label (`EFFORT_LABEL_RE`), in display order.
const PICKER_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Upstream `reasoning_effort` values a model accepts, from the catalog in effect. Empty means
/// the model takes no effort parameter (or is unknown).
pub fn opencode_go_reasoning_efforts(upstream_id: &str) -> Vec<&'static str> {
    find_opencode_go_model(upstream_id).map_or_else(Vec::new, |m| m.efforts)
}

/// Built-in `reasoning_effort` values (OpenCode Go `/v1/models` `capabilities.reasoning.effort`)
/// for the fallback catalog.
fn seed_reasoning_efforts(upstream_id: &str) -> &'static [&'static str] {
    match upstream_id.to_ascii_lowercase().as_str() {
        "glm-5.4"
        | "kimi-k3.1-pro"
        | "deepseek-v4.1-flash"
        | "glm-5.3"
        | "glm-5.3-flash"
        | "subq-savant-1.4-free" => &["low", "high", "max"],
        "deepseek-v4-pro" => &["high", "max"],
        "minimax-m4" | "minimax-m3.1-flash" | "beam-contributor" => {
            &["low", "medium", "high", "xhigh", "max"]
        }
        "kimi-k3" => &["max"],
        "hy4" | "hy4-flash" | "hy4-preview" => &["none", "high"],
        "hy3" => &["none", "low", "high"],
        "muse-spark-1.3-contributor" => &["minimal", "low", "medium", "high", "xhigh"],
        _ => &[],
    }
}

/// Effort variants shown in the model picker: the efforts Antigravity can label, only when a
/// model has at least two of them (a single effort is not a choice).
pub fn opencode_go_picker_efforts(upstream_id: &str) -> Vec<&'static str> {
    opencode_go_catalog().picker_efforts(upstream_id)
}

/// Picker effort preselected for a model: the upstream default when it is a picker effort,
/// else `medium`, else `high`, else the first.
pub fn opencode_go_default_effort(upstream_id: &str) -> Option<&'static str> {
    let efforts = opencode_go_picker_efforts(upstream_id);
    if let Some(upstream_default) = find_opencode_go_model(upstream_id)
        .and_then(|m| m.default_effort)
        .filter(|e| efforts.contains(e))
    {
        return Some(upstream_default);
    }
    ["medium", "high"]
        .into_iter()
        .find(|e| efforts.contains(e))
        .or_else(|| efforts.first().copied())
}

/// Maps a requested effort onto one the model accepts: the strongest supported effort not
/// above the request, else the weakest supported one. `Off` maps only to an explicit `none`.
pub fn resolve_opencode_go_effort(
    upstream_id: &str,
    requested: OpenCodeGoEffort,
) -> Option<&'static str> {
    let supported = opencode_go_reasoning_efforts(upstream_id);
    if requested == OpenCodeGoEffort::Off {
        return supported.iter().copied().find(|e| *e == "none");
    }
    let mut ranked: Vec<(OpenCodeGoEffort, &'static str)> = supported
        .iter()
        .filter_map(|e| OpenCodeGoEffort::from_upstream(e).map(|rank| (rank, *e)))
        .filter(|(rank, _)| *rank != OpenCodeGoEffort::Off)
        .collect();
    ranked.sort();
    ranked
        .iter()
        .rev()
        .find(|(rank, _)| *rank <= requested)
        .or_else(|| ranked.first())
        .map(|(_, e)| *e)
}

/// Splits a picker effort suffix off a bare upstream ID (`deepseek-v4.1-flash-max` →
/// `("deepseek-v4.1-flash", Some("max"))`). Catalog IDs are never split, and a suffix is only
/// recognized when the base model offers that effort in the picker.
pub fn split_opencode_go_effort_suffix(upstream_id: &str) -> (&str, Option<&'static str>) {
    opencode_go_catalog().split_effort_suffix(upstream_id)
}

impl OpenCodeGoCatalog {
    /// See [`opencode_go_picker_efforts`].
    pub fn picker_efforts(&self, upstream_id: &str) -> Vec<&'static str> {
        let Some(model) = self.find(upstream_id) else {
            return Vec::new();
        };
        let efforts: Vec<&'static str> = PICKER_EFFORTS
            .into_iter()
            .filter(|e| model.efforts.contains(e))
            .collect();
        if efforts.len() >= 2 {
            efforts
        } else {
            Vec::new()
        }
    }

    /// See [`split_opencode_go_effort_suffix`].
    pub fn split_effort_suffix<'a>(&self, upstream_id: &'a str) -> (&'a str, Option<&'static str>) {
        if self.find(upstream_id).is_some() {
            return (upstream_id, None);
        }
        for effort in PICKER_EFFORTS {
            if let Some(base) = upstream_id
                .strip_suffix(effort)
                .and_then(|rest| rest.strip_suffix('-'))
                && self.picker_efforts(base).contains(&effort)
            {
                return (base, Some(effort));
            }
        }
        (upstream_id, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_efforts_drive_picker_variants_defaults_and_clamping() {
        assert_eq!(
            opencode_go_reasoning_efforts("deepseek-v4.1-flash"),
            vec!["low", "high", "max"]
        );
        assert_eq!(
            opencode_go_picker_efforts("deepseek-v4.1-flash"),
            vec!["low", "high", "max"]
        );
        assert_eq!(
            opencode_go_picker_efforts("muse-spark-1.3-contributor"),
            vec!["low", "medium", "high", "xhigh"],
            "minimal has no Antigravity effort label"
        );
        assert!(
            opencode_go_picker_efforts("kimi-k3").is_empty(),
            "single effort"
        );
        assert!(
            opencode_go_picker_efforts("hy4").is_empty(),
            "none/high only"
        );
        assert!(opencode_go_picker_efforts("step-5").is_empty());
        assert!(opencode_go_picker_efforts("unknown-model").is_empty());

        assert_eq!(
            opencode_go_default_effort("deepseek-v4.1-flash"),
            Some("high")
        );
        assert_eq!(
            opencode_go_default_effort("muse-spark-1.3-contributor"),
            Some("medium")
        );
        assert_eq!(opencode_go_default_effort("kimi-k3"), None);

        // Exact, clamped down to the strongest supported effort, or up to the weakest.
        let r = resolve_opencode_go_effort;
        assert_eq!(r("deepseek-v4.1-flash", OpenCodeGoEffort::Max), Some("max"));
        assert_eq!(
            r("deepseek-v4.1-flash", OpenCodeGoEffort::XHigh),
            Some("high")
        );
        assert_eq!(
            r("deepseek-v4.1-flash", OpenCodeGoEffort::Medium),
            Some("low")
        );
        assert_eq!(r("deepseek-v4-pro", OpenCodeGoEffort::Low), Some("high"));
        assert_eq!(
            r("muse-spark-1.3-contributor", OpenCodeGoEffort::Max),
            Some("xhigh")
        );
        assert_eq!(
            r("muse-spark-1.3-contributor", OpenCodeGoEffort::Minimal),
            Some("minimal")
        );
        assert_eq!(r("hy4", OpenCodeGoEffort::Off), Some("none"));
        assert_eq!(r("deepseek-v4.1-flash", OpenCodeGoEffort::Off), None);
        assert_eq!(r("step-5", OpenCodeGoEffort::Max), None);

        assert_eq!(
            split_opencode_go_effort_suffix("deepseek-v4.1-flash-max"),
            ("deepseek-v4.1-flash", Some("max"))
        );
        assert_eq!(
            split_opencode_go_effort_suffix("deepseek-v4.1-flash"),
            ("deepseek-v4.1-flash", None)
        );
        // An unknown base model is never split.
        assert_eq!(
            split_opencode_go_effort_suffix("qwen4-max"),
            ("qwen4-max", None)
        );
        assert_eq!(
            split_opencode_go_effort_suffix("deepseek-v4.1-flash-medium"),
            ("deepseek-v4.1-flash-medium", None),
            "unsupported effort suffix stays part of the ID"
        );
    }

    #[test]
    fn namespaced_ids_round_trip_and_reject_bare_ids() {
        assert_eq!(opencode_go_upstream_model("ocgo-glm-5.4"), Some("glm-5.4"));
        assert!(is_opencode_go_model("ocgo-deepseek-v4.1-flash"));
        assert!(!is_opencode_go_model("glm-5.4"));
        assert!(!is_opencode_go_model("ocgo-"));
        assert!(!is_opencode_go_model("ocgo-../x"));
        assert!(!is_opencode_go_model("ocgo-GLM"));
        assert_eq!(opencode_go_picker_model_id("kimi-k3"), "ocgo-kimi-k3");
    }

    const LIVE_MODELS: &str = r#"{"object":"list","data":[
      {"id":"deepseek-v4.1-flash","name":"DeepSeek V4.1 Flash 1017","type":"chat",
       "modalities":{"input":["text","image/png"],"output":["text"]},
       "capabilities":{"reasoning":{"supported":true,"effort":["low","high","max"]}},
       "limit":{"context":1000000,"output":384000},
       "api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}}},
       "recommended_api":"chat-completions"},
      {"id":"grok-4.7","name":"Grok 4.7","type":"chat",
       "modalities":{"input":["text"]},
       "capabilities":{"reasoning":{"supported":true,"default":{"type":"effort","value":"high"},
                                    "effort":["xhigh","low","bogus","medium","high"]}},
       "limit":{"context":500000,"output":500000},
       "api":{"responses":{}},"recommended_api":"responses"},
      {"id":"plain-chat","type":"chat","capabilities":{"reasoning":{"supported":false,"effort":["low","high"]}},
       "api":{"chat-completions":{}}},
      {"id":"text-embedding-3-small","type":"embedding","api":{"embeddings":{}}},
      {"id":"old-model","type":"chat","status":"deprecated","api":{"chat-completions":{}}},
      {"id":"Bad/ID","type":"chat","api":{"chat-completions":{}}},
      {"id":"no-api","type":"chat"},
      {"id":"grok-4.7","type":"chat","api":{"chat-completions":{}}}
    ]}"#;

    #[test]
    fn live_catalog_keeps_usable_chat_models_with_their_capabilities() {
        let catalog = OpenCodeGoCatalog::from_models_json(LIVE_MODELS.as_bytes()).unwrap();
        assert!(catalog.live);
        let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["deepseek-v4.1-flash", "grok-4.7", "plain-chat"]);

        let flash = catalog.find("deepseek-v4.1-flash").unwrap();
        assert_eq!(
            flash.display_name, "DeepSeek V4.1 Flash",
            "built-in label wins"
        );
        assert_eq!(flash.context_window, 1_000_000);
        assert_eq!(
            flash.max_output_tokens,
            MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS
        );
        assert!(flash.supports_vision);
        assert!(flash.reasoning_content_field);
        assert!(!flash.responses_api);
        assert_eq!(flash.efforts, ["low", "high", "max"]);

        let grok = catalog.find("grok-4.7").unwrap();
        assert_eq!(grok.display_name, "Grok 4.7");
        assert!(grok.responses_api);
        assert!(!grok.supports_vision);
        assert!(!grok.reasoning_content_field);
        assert_eq!(
            grok.efforts,
            ["low", "medium", "high", "xhigh"],
            "ordered, unknown dropped"
        );
        assert_eq!(grok.default_effort, Some("high"));

        let plain = catalog.find("plain-chat").unwrap();
        assert_eq!(plain.display_name, "Plain Chat");
        assert!(plain.efforts.is_empty(), "reasoning unsupported");
        assert_eq!(plain.context_window, FALLBACK_OPENCODE_GO_CONTEXT_WINDOW);
    }

    #[test]
    fn live_catalog_bounds_untrusted_limits_and_names() {
        let body = r#"{"data":[
          {"id":"huge","name":"Huge\u202eevil","type":"chat","limit":{"context":999999999999},
           "api":{"chat-completions":{}}},
          {"id":"zero-width","name":"Zero\u200bWidth","type":"chat","api":{"chat-completions":{}}},
          {"id":"nice","name":"Nice Model 2.0 (Free)","type":"chat","api":{"chat-completions":{}}}
        ]}"#;
        let catalog = OpenCodeGoCatalog::from_models_json(body.as_bytes()).unwrap();
        let huge = catalog.find("huge").unwrap();
        assert_eq!(huge.context_window, MAX_OPENCODE_GO_CONTEXT_WINDOW);
        assert_eq!(
            huge.display_name, "Huge",
            "bidi override rejected, ID title-cased"
        );
        assert_eq!(
            catalog.find("zero-width").unwrap().display_name,
            "Zero Width"
        );
        assert_eq!(
            catalog.find("nice").unwrap().display_name,
            "Nice Model 2.0 (Free)"
        );
    }

    #[test]
    fn catalog_id_ending_like_an_effort_is_never_split() {
        let model = |id: &str| OpenCodeGoModelInfo {
            id: id.to_string(),
            display_name: id.to_string(),
            context_window: 1,
            max_output_tokens: 1,
            supports_vision: false,
            reasoning_content_field: false,
            responses_api: false,
            efforts: vec!["low", "high", "max"],
            default_effort: None,
        };
        let catalog = OpenCodeGoCatalog {
            models: vec![model("zeta"), model("zeta-max")],
            live: true,
        };
        assert_eq!(catalog.split_effort_suffix("zeta-max"), ("zeta-max", None));
        assert_eq!(
            catalog.split_effort_suffix("zeta-high"),
            ("zeta", Some("high"))
        );
        assert_eq!(
            catalog.split_effort_suffix("zeta-medium"),
            ("zeta-medium", None)
        );
    }

    #[test]
    fn live_catalog_rejects_unusable_bodies() {
        assert!(OpenCodeGoCatalog::from_models_json(b"not json").is_err());
        assert!(OpenCodeGoCatalog::from_models_json(br#"{"models":[]}"#).is_err());
        assert!(
            OpenCodeGoCatalog::from_models_json(
                br#"{"data":[{"id":"e","type":"embedding","api":{"embeddings":{}}}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn installed_live_catalog_drives_lookups() {
        // Keep the built-in models so concurrently running tests see a superset.
        let mut catalog = OpenCodeGoCatalog::seed();
        let live = OpenCodeGoCatalog::from_models_json(LIVE_MODELS.as_bytes()).unwrap();
        catalog
            .models
            .extend(live.models.into_iter().filter(|m| m.id == "grok-4.7"));
        catalog.live = true;
        install_opencode_go_catalog(catalog);

        assert_eq!(opencode_go_display_name("grok-4.7"), "Grok 4.7");
        assert_eq!(opencode_go_default_effort("grok-4.7"), Some("high"));
        assert_eq!(
            split_opencode_go_effort_suffix("grok-4.7-xhigh"),
            ("grok-4.7", Some("xhigh"))
        );
        assert!(opencode_go_model_available("grok-4.7"));
        assert!(!opencode_go_model_available("vanished-model"));
        assert!(
            opencode_go_model_presets()
                .iter()
                .any(|p| p.id == "grok-4.7")
        );

        install_opencode_go_catalog(OpenCodeGoCatalog::seed());
        assert!(
            opencode_go_model_available("vanished-model"),
            "built-in list is not live"
        );
    }

    #[test]
    fn subq_savant_is_a_responses_model_with_effort_variants() {
        let m = find_opencode_go_model("subq-savant-1.4-free").expect("curated");
        assert!(m.responses_api);
        assert!(m.supports_vision);
        assert_eq!(m.context_window, 4_194_304);
        assert_eq!(
            opencode_go_picker_efforts("subq-savant-1.4-free"),
            vec!["low", "high", "max"]
        );
        assert_eq!(
            opencode_go_default_effort("subq-savant-1.4-free"),
            Some("high")
        );
    }

    #[test]
    fn namespaced_ids_never_collide_with_other_providers() {
        for m in CURATED_OPENCODE_GO_MODELS {
            let id = opencode_go_picker_model_id(m.id);
            assert!(!crate::is_ollama_model(&id), "{id} routed to Ollama");
            assert!(!crate::is_codex_model(&id), "{id} routed to Codex");
            assert!(
                !crate::is_supported_gemini_model(&id),
                "{id} routed to Gemini"
            );
            assert_eq!(crate::canonicalize_model_id(&id), id);
        }
    }

    #[test]
    fn defaults_are_curated_and_valid() {
        let defaults = normalize_enabled_opencode_go_models(default_enabled_opencode_go_models())
            .expect("valid defaults");
        for id in defaults {
            assert!(find_opencode_go_model(&id).is_some(), "{id}");
        }
    }

    #[test]
    fn limits_fall_back_for_unknown_models() {
        let (ctx, out, compaction, vision) = opencode_go_model_limits("some-new-model");
        assert_eq!(ctx, FALLBACK_OPENCODE_GO_CONTEXT_WINDOW);
        assert_eq!(out, FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS);
        assert!(compaction > 0 && compaction < ctx);
        assert!(!vision);
        assert_eq!(opencode_go_display_name("some-new-model"), "Some New Model");
    }
}
