//! OpenCode Go subscription (<https://opencode.ai/docs/go/>) model catalog and identifiers.
//!
//! OpenCode Go serves many of the same open-weight model IDs as Ollama Cloud (`glm-5.3`,
//! `kimi-k3.1-pro`, ...). To keep proxy routing unambiguous, every OpenCode Go model is exposed
//! to Antigravity under a namespaced ID (`ocgo-<upstream-id>`), while `config.json` and the
//! upstream API use the bare upstream ID.

mod seed;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::Value;

use crate::config::CoreError;
use crate::models::{ModelPreset, compute_compaction_window};
pub use seed::CURATED_OPENCODE_GO_MODELS;
use seed::{
    OPENCODE_GO_POPULARITY_ORDER, seed_capabilities, seed_default_effort, seed_model_metadata,
    seed_reasoning_efforts, seed_tool_choices,
};

pub const OPENCODE_GO_MODEL_PREFIX: &str = "ocgo-";
pub const OPENCODE_GO_BACKEND_LABEL: &str = "OpenCode Go";
pub const OPENCODE_GO_AUTH_FILENAME: &str = "opencode-go.json";
pub const DEFAULT_OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go";
pub const MAX_OPENCODE_GO_MODEL_LEN: usize = 96;
/// Longest `-<effort>` picker suffix (`"-medium"`, 7 bytes).
pub const MAX_OPENCODE_GO_EFFORT_SUFFIX_LEN: usize = 7;
/// Maximum number of models retained when parsing a live `GET /v1/models` catalog.
pub const MAX_OPENCODE_GO_CATALOG_MODELS: usize = 512;
pub const FALLBACK_OPENCODE_GO_CONTEXT_WINDOW: u64 = 200_000;
pub const FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS: u64 = 32_768;
/// Upper bound advertised to Antigravity for a single response.
pub const MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS: u64 = 131_072;
/// Upper bound accepted from the live catalog for a context window.
pub const MAX_OPENCODE_GO_CONTEXT_WINDOW: u64 = 8 * 1024 * 1024;

/// Default enabled OpenCode Go models (upstream IDs) injected into Antigravity's model picker.
/// Both models have `go.training: false` so they work out of the box without enabling
/// training-data endpoints in OpenCode Console.
pub const DEFAULT_ENABLED_OPENCODE_GO_MODELS: &[&str] = &["kimi-k3.1-pro", "deepseek-v4.1-flash"];

/// Upstream wire protocol API serving an OpenCode Go model (`ChatCompletions`, `Responses`, or `Messages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeGoApi {
    ChatCompletions,
    Responses,
    Messages,
}

/// How a chat-completions OpenCode Go model streams reasoning and expects it echoed back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeGoReasoningField {
    /// Reasoning is not carried in a separate chat-completions field (or uses Responses/Messages).
    None,
    /// DeepSeek-style `reasoning_content` field on delta/message objects.
    ReasoningContent,
    /// `reasoning_details` field on delta/message objects.
    ReasoningDetails,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuratedOpenCodeGoModel {
    /// Upstream OpenCode Go model ID (as returned by `GET /v1/models`).
    pub id: &'static str,
    pub display_name: &'static str,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub supports_vision: bool,
    /// How the model streams reasoning and expects it echoed back on assistant turns.
    pub reasoning_field: OpenCodeGoReasoningField,
    /// Whether the model supports reasoning (even when it exposes no discrete `effort` levels).
    pub reasoning_supported: bool,
    /// Upstream API used to serve this model.
    pub api: OpenCodeGoApi,
}

pub fn default_enabled_opencode_go_models() -> Vec<String> {
    DEFAULT_ENABLED_OPENCODE_GO_MODELS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// One OpenCode Go model as offered in the picker and used for request routing.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeGoModelInfo {
    pub id: String,
    pub display_name: String,
    /// Human-readable publisher derived from upstream `canonical_id` or curated fallback.
    pub publisher: Option<String>,
    /// Concise printable-ASCII description from upstream `/v1/models` or curated fallback.
    pub description: Option<String>,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub supports_vision: bool,
    /// How the model streams reasoning and expects it echoed back on assistant turns.
    pub reasoning_field: OpenCodeGoReasoningField,
    /// Whether the model supports reasoning (even when it exposes no discrete `effort` levels).
    pub reasoning_supported: bool,
    /// Upstream API used to serve this model.
    pub api: OpenCodeGoApi,
    /// Whether reasoning can be toggled on/off (`capabilities.reasoning.toggle`).
    pub reasoning_toggle: bool,
    /// Whether explicit token budgets are supported (`capabilities.reasoning.budget`).
    pub reasoning_budget_supported: bool,
    /// Upper bound for thinking token budgets, clamped to `MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS`.
    pub reasoning_budget_max: Option<u64>,
    /// Whether the upstream API accepts `temperature` (`capabilities.temperature`, default `true`).
    pub supports_temperature: bool,
    /// Whether the upstream API accepts `top_p` (`capabilities.top_p`, default `true`).
    pub supports_top_p: bool,
    /// Whether the upstream API accepts `top_k` (`capabilities.top_k`, default `true`).
    pub supports_top_k: bool,
    /// Whether `application/pdf` input attachments are supported (`modalities.input`).
    pub supports_pdf: bool,
    /// Whether explicit prompt caching (`cache_control`) is supported.
    pub supports_explicit_cache: bool,
    /// Upstream `reasoning_effort` (or `output_config.effort` on Messages) values the model accepts (empty: no effort parameter).
    pub efforts: Vec<&'static str>,
    /// Upstream default effort, when advertised.
    pub default_effort: Option<&'static str>,
    /// Allowed `tool_choice` tokens advertised on the active API (`None` = pass-through).
    pub tool_choices: Option<Vec<&'static str>>,
    /// Whether OpenCode Go marks this model as featured (`go.featured`).
    pub featured: bool,
    /// Whether OpenCode Go marks this model as requiring training-data opt-in (`go.training`).
    pub training: bool,
    /// ISO `YYYY-MM-DD` release date when advertised by the live catalog.
    pub release_date: Option<String>,
    /// Published USD per 1M input tokens (`cost.text.input.price`).
    pub input_per_m: Option<f64>,
    /// Published USD per 1M cached input tokens (`cost.text.input.cache.read`).
    pub cached_per_m: Option<f64>,
    /// Published USD per 1M cache-write input tokens (`cost.text.input.cache.write`).
    pub cache_write_per_m: Option<f64>,
    /// Published USD per 1M output tokens (`cost.text.output.price`).
    pub output_per_m: Option<f64>,
}

/// The OpenCode Go models currently known to this process.
///
/// Starts as the built-in [`CURATED_OPENCODE_GO_MODELS`] list and is replaced by the live
/// `GET /v1/models` catalog once it has been fetched ([`install_opencode_go_catalog`]).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeGoCatalog {
    pub models: Vec<OpenCodeGoModelInfo>,
    /// `true` when built from the live API rather than the built-in list.
    pub live: bool,
}

/// Every effort value OpenCode Go uses, weakest first (`none` disables reasoning).
const EFFORT_VOCABULARY: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// Known `capabilities.tools.choice` tokens supported on OpenCode Go APIs.
const TOOL_CHOICE_VOCABULARY: [&str; 4] = ["auto", "none", "required", "tool"];

fn intern_effort(raw: &str) -> Option<&'static str> {
    EFFORT_VOCABULARY.into_iter().find(|e| *e == raw)
}

fn intern_tool_choice(raw: &str) -> Option<&'static str> {
    TOOL_CHOICE_VOCABULARY.into_iter().find(|c| *c == raw)
}

fn parse_tool_choices(active_api: &Value) -> Option<Vec<&'static str>> {
    let arr = active_api
        .pointer("/capabilities/tools/choice")?
        .as_array()?;
    if arr.is_empty() {
        return Some(Vec::new());
    }
    let mut deduped = Vec::with_capacity(arr.len().min(TOOL_CHOICE_VOCABULARY.len()));
    for item in arr {
        if let Some(choice) = item.as_str().and_then(intern_tool_choice)
            && !deduped.contains(&choice)
        {
            deduped.push(choice);
        }
    }
    if deduped.is_empty() {
        None
    } else {
        Some(deduped)
    }
}

/// Longest upstream display name accepted from the live catalog.
const MAX_OPENCODE_GO_DISPLAY_NAME_LEN: usize = 80;
/// Longest upstream description accepted from the live catalog.
const MAX_OPENCODE_GO_DESCRIPTION_LEN: usize = 240;
/// Longest upstream `canonical_id` publisher prefix accepted from the live catalog.
const MAX_OPENCODE_GO_PUBLISHER_PREFIX_LEN: usize = 64;
/// Upstream model statuses that are not offered.
const UNAVAILABLE_STATUSES: [&str; 3] = ["deprecated", "retired", "disabled"];

impl OpenCodeGoCatalog {
    /// The built-in fallback catalog.
    pub fn seed() -> Self {
        Self {
            models: CURATED_OPENCODE_GO_MODELS
                .iter()
                .map(|m| {
                    let (publisher, description) = seed_model_metadata(m.id);
                    let caps = seed_capabilities(m.id);
                    OpenCodeGoModelInfo {
                        id: m.id.to_string(),
                        display_name: m.display_name.to_string(),
                        publisher: publisher.map(str::to_string),
                        description: description.map(str::to_string),
                        context_window: m.context_window,
                        max_output_tokens: m
                            .max_output_tokens
                            .min(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS),
                        supports_vision: m.supports_vision,
                        reasoning_field: m.reasoning_field,
                        reasoning_supported: m.reasoning_supported,
                        api: m.api,
                        reasoning_toggle: caps.reasoning_toggle,
                        reasoning_budget_supported: caps.reasoning_budget_supported,
                        reasoning_budget_max: caps.reasoning_budget_max,
                        supports_temperature: caps.supports_temperature,
                        supports_top_p: caps.supports_top_p,
                        supports_top_k: caps.supports_top_k,
                        supports_pdf: caps.supports_pdf,
                        supports_explicit_cache: caps.supports_explicit_cache,
                        efforts: seed_reasoning_efforts(m.id).to_vec(),
                        default_effort: seed_default_effort(m.id),
                        tool_choices: seed_tool_choices(m.id).map(<[&str]>::to_vec),
                        featured: false,
                        training: m.id.contains("-contributor"),
                        release_date: None,
                        input_per_m: None,
                        cached_per_m: None,
                        cache_write_per_m: None,
                        output_per_m: None,
                    }
                })
                .collect(),
            live: false,
        }
    }

    /// Builds the live catalog from a `GET /v1/models` response body. Chat models served over
    /// chat-completions, Responses, or Anthropic Messages APIs are kept (capped at
    /// [`MAX_OPENCODE_GO_CATALOG_MODELS`]); embeddings, deprecated models and entries with
    /// unusable IDs are skipped. Fails when no usable model remains.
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
        let mut models: Vec<OpenCodeGoModelInfo> = entries
            .iter()
            .filter_map(model_info_from_entry)
            .filter(|m| seen.insert(m.id.clone()))
            .take(MAX_OPENCODE_GO_CATALOG_MODELS)
            .collect();
        if models.is_empty() {
            return Err(invalid("lists no usable chat models"));
        }
        models.sort_by(|a, b| {
            a.training
                .cmp(&b.training)
                .then_with(|| is_free_model(a).cmp(&is_free_model(b)))
                .then_with(|| popularity_rank(&a.id).cmp(&popularity_rank(&b.id)))
                .then_with(|| b.featured.cmp(&a.featured))
                .then_with(|| b.release_date.as_deref().cmp(&a.release_date.as_deref()))
                .then_with(|| {
                    a.display_name
                        .to_ascii_lowercase()
                        .cmp(&b.display_name.to_ascii_lowercase())
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(Self { models, live: true })
    }

    pub fn find(&self, upstream_id: &str) -> Option<&OpenCodeGoModelInfo> {
        self.models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(upstream_id))
    }
}

fn popularity_rank(id: &str) -> usize {
    OPENCODE_GO_POPULARITY_ORDER
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(id))
        .unwrap_or(usize::MAX)
}

fn is_free_model(m: &OpenCodeGoModelInfo) -> bool {
    m.id.ends_with("-free") || (m.input_per_m == Some(0.0) && m.output_per_m == Some(0.0))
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
    let api_map = entry.get("api")?;
    let chat = api_map.get("chat-completions").filter(|v| v.is_object());
    let responses = api_map.get("responses").filter(|v| v.is_object());
    let messages = api_map.get("messages").filter(|v| v.is_object());
    let recommended = entry.get("recommended_api").and_then(Value::as_str);
    let (api, active_api) = match recommended {
        Some("chat-completions") if chat.is_some() => (OpenCodeGoApi::ChatCompletions, chat?),
        Some("responses") if responses.is_some() => (OpenCodeGoApi::Responses, responses?),
        Some("messages") if messages.is_some() => (OpenCodeGoApi::Messages, messages?),
        _ => chat
            .map(|c| (OpenCodeGoApi::ChatCompletions, c))
            .or_else(|| responses.map(|r| (OpenCodeGoApi::Responses, r)))
            .or_else(|| messages.map(|m| (OpenCodeGoApi::Messages, m)))?,
    };
    let reasoning_field = match api {
        OpenCodeGoApi::Responses | OpenCodeGoApi::Messages => OpenCodeGoReasoningField::None,
        OpenCodeGoApi::ChatCompletions => {
            match active_api
                .pointer("/compatibility/reasoning_field")
                .and_then(Value::as_str)
            {
                Some("reasoning_content") => OpenCodeGoReasoningField::ReasoningContent,
                Some("reasoning_details") => OpenCodeGoReasoningField::ReasoningDetails,
                _ => OpenCodeGoReasoningField::None,
            }
        }
    };
    let tool_choices = parse_tool_choices(active_api);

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
    let input_modalities = entry.pointer("/modalities/input").and_then(Value::as_array);
    let supports_vision = input_modalities.is_some_and(|inputs| {
        inputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m == "image" || m.starts_with("image/"))
    });
    let supports_pdf = input_modalities.is_some_and(|inputs| {
        inputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m == "application/pdf")
    });

    // Per-field fallback so partial `active_api.capabilities` objects (or null reasoning) never shadow root fields.
    let cap_field = |ptr: &str| active_api.pointer(ptr).or_else(|| entry.pointer(ptr));
    let raw_reasoning_supported = cap_field("/capabilities/reasoning/supported")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reasoning_toggle = cap_field("/capabilities/reasoning/toggle")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reasoning_budget_supported =
        cap_field("/capabilities/reasoning/budget").is_some_and(Value::is_object);
    let reasoning_budget_max = if reasoning_budget_supported {
        cap_field("/capabilities/reasoning/budget/max")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n.min(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS))
    } else {
        None
    };
    let efforts: Vec<&'static str> = if raw_reasoning_supported {
        let listed: Vec<&'static str> = cap_field("/capabilities/reasoning/effort")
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
    let reasoning_supported = raw_reasoning_supported
        || !efforts.is_empty()
        || reasoning_field != OpenCodeGoReasoningField::None;
    let default_effort = cap_field("/capabilities/reasoning/default")
        .filter(|d| d.get("type").and_then(Value::as_str) == Some("effort"))
        .and_then(|d| d.get("value"))
        .and_then(Value::as_str)
        .and_then(intern_effort)
        .filter(|e| efforts.contains(e));
    let supports_temperature = cap_field("/capabilities/temperature")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let supports_top_p = cap_field("/capabilities/top_p")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let supports_top_k = cap_field("/capabilities/top_k")
        .and_then(Value::as_bool)
        .unwrap_or(true);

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

    let (seed_publisher, seed_description) = seed_model_metadata(id);
    let publisher = entry
        .get("canonical_id")
        .and_then(Value::as_str)
        .and_then(publisher_from_canonical_id)
        .or_else(|| seed_publisher.map(str::to_string));
    let description = entry
        .get("description")
        .and_then(Value::as_str)
        .and_then(sanitize_description)
        .or_else(|| seed_description.map(str::to_string));

    let featured = entry
        .pointer("/go/featured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let training = entry
        .pointer("/go/training")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let release_date = entry
        .get("release_date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
        .map(str::to_string);
    let non_neg_f64 = |ptr: &str| {
        entry
            .pointer(ptr)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    let input_per_m = non_neg_f64("/cost/text/input/price");
    let cached_per_m = non_neg_f64("/cost/text/input/cache/read").or(input_per_m);
    let cache_write_per_m = non_neg_f64("/cost/text/input/cache/write")
        .or_else(|| non_neg_f64("/cost/text/input/cache/write/5m"));
    let output_per_m = non_neg_f64("/cost/text/output/price");

    let explicit_cap = cap_field("/capabilities/cache/explicit").is_some_and(|v| match v {
        Value::Object(_) => true,
        Value::Array(arr) => !arr.is_empty(),
        Value::Bool(b) => *b,
        _ => false,
    });
    let write_cost_supported =
        entry
            .pointer("/cost/text/input/cache/write")
            .is_some_and(|v| match v {
                Value::Object(_) => true,
                Value::Number(_) => v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0),
                _ => false,
            });
    let supports_explicit_cache = explicit_cap || write_cost_supported;

    Some(OpenCodeGoModelInfo {
        id: id.to_string(),
        display_name,
        publisher,
        description,
        context_window,
        max_output_tokens,
        supports_vision,
        reasoning_field,
        reasoning_supported,
        api,
        reasoning_toggle,
        reasoning_budget_supported,
        reasoning_budget_max,
        supports_temperature,
        supports_top_p,
        supports_top_k,
        supports_pdf,
        supports_explicit_cache,
        efforts,
        default_effort,
        tool_choices,
        featured,
        training,
        release_date,
        input_per_m,
        cached_per_m,
        cache_write_per_m,
        output_per_m,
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

/// Returns the bare upstream ID (with any `-<effort>` suffix preserved) when `model` is a
/// namespaced (`ocgo-…`) OpenCode Go model ID.
pub fn opencode_go_upstream_model(model: &str) -> Option<&str> {
    let rest = model.strip_prefix(OPENCODE_GO_MODEL_PREFIX)?;
    let (base, _) = split_opencode_go_effort_suffix(rest);
    validate_opencode_go_model(base).ok()?;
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

fn sanitize_description(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_OPENCODE_GO_DESCRIPTION_LEN
        || !trimmed.chars().all(|c| c == ' ' || c.is_ascii_graphic())
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn publisher_from_canonical_id(canonical_id: &str) -> Option<String> {
    let (prefix, rest) = canonical_id.trim().split_once('/')?;
    if prefix.is_empty()
        || rest.is_empty()
        || prefix.len() > MAX_OPENCODE_GO_PUBLISHER_PREFIX_LEN
        || !prefix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        || !prefix.bytes().any(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    let known = match prefix {
        "meta" => Some("Meta"),
        "deepseek" => Some("DeepSeek"),
        "zhipu" | "zhipuai" | "zai" | "z-ai" => Some("Z.ai"),
        "moonshot" | "moonshotai" => Some("Moonshot AI"),
        "xai" | "x-ai" => Some("xAI"),
        "openai" => Some("OpenAI"),
        "minimax" => Some("MiniMax"),
        "xiaomi" => Some("Xiaomi"),
        "tencent" => Some("Tencent"),
        "meituan" => Some("Meituan"),
        "stepfun" => Some("StepFun"),
        "anthropic" => Some("Anthropic"),
        "alibaba" => Some("Alibaba"),
        "google" => Some("Google"),
        "mistral" | "mistralai" => Some("Mistral AI"),
        "qwen" => Some("Qwen"),
        "opencode" => Some("OpenCode"),
        _ => None,
    };
    if let Some(name) = known {
        return Some(name.to_string());
    }
    let titled = title_case_tokens(prefix, &['-', '_']);
    (!titled.is_empty()).then_some(titled)
}

fn title_case_id(upstream_id: &str) -> String {
    title_case_tokens(upstream_id, &['-'])
}

fn title_case_tokens(raw: &str, delimiters: &[char]) -> String {
    raw.split(delimiters)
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
/// Upstream `"none"` is mapped to picker suffix `"off"`.
const PICKER_EFFORTS: [&str; 6] = ["off", "low", "medium", "high", "xhigh", "max"];

/// Upstream `reasoning_effort` (or `output_config.effort` on Messages) values a model accepts, from the catalog in effect. Empty means
/// the model takes no effort parameter (or is unknown).
pub fn opencode_go_reasoning_efforts(upstream_id: &str) -> Vec<&'static str> {
    find_opencode_go_model(upstream_id).map_or_else(Vec::new, |m| m.efforts)
}

/// Effort variants shown in the model picker: the efforts Antigravity can label, only when a
/// model has at least two of them (a single effort is not a choice).
pub fn opencode_go_picker_efforts(upstream_id: &str) -> Vec<&'static str> {
    opencode_go_catalog().picker_efforts(upstream_id)
}

/// Picker effort preselected for a model: the upstream default (mapping `"none"` to `"off"`)
/// when it is a picker effort, else `medium`, else `high`, else the first.
pub fn opencode_go_default_effort(upstream_id: &str) -> Option<&'static str> {
    let efforts = opencode_go_picker_efforts(upstream_id);
    if let Some(upstream_default) = find_opencode_go_model(upstream_id)
        .and_then(|m| m.default_effort)
        .map(|e| if e == "none" { "off" } else { e })
        .filter(|e| efforts.contains(e))
    {
        return Some(upstream_default);
    }
    ["medium", "high", "on"]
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
        let mut efforts: Vec<&'static str> = PICKER_EFFORTS
            .into_iter()
            .filter(|&picker_effort| {
                let upstream_effort = if picker_effort == "off" {
                    "none"
                } else {
                    picker_effort
                };
                model.efforts.contains(&upstream_effort)
            })
            .collect();
        if model.api == OpenCodeGoApi::Messages && model.reasoning_toggle {
            if efforts.is_empty() {
                return vec!["off", "on"];
            }
            if !efforts.contains(&"off") {
                efforts.insert(0, "off");
            }
        }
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
        for effort in PICKER_EFFORTS.into_iter().chain(["on"]) {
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
mod tests;
