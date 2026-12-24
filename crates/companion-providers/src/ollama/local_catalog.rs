use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::{
    LocalOllamaModelInfo, OllamaThinkingSupport, ollama_local_display_name,
    validate_ollama_local_model_id,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::ProviderError;

pub const DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_LOCAL_OLLAMA_CATALOG_TTL: Duration = Duration::from_secs(30);
pub const MAX_LOCAL_OLLAMA_SHOW_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LOCAL_OLLAMA_SHOW_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOllamaTagSummary {
    pub id: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOllamaShowMetadata {
    pub context_window: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization_level: Option<String>,
    pub supports_tools: bool,
    pub supports_vision: bool,
    pub supports_thinking: bool,
    pub thinking_levels: Vec<String>,
    pub thinking_default: Option<String>,
    pub thinking_allow_disable: bool,
    pub is_chat_capable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOllamaCatalogSnapshot {
    pub models: Vec<LocalOllamaModelInfo>,
    pub fetched: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct LocalOllamaCatalogState {
    base_url: String,
    models: Vec<LocalOllamaModelInfo>,
    by_id: HashMap<String, LocalOllamaModelInfo>,
    fetched_at_ms: Option<u64>,
    last_error: Option<String>,
}

fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn is_epoch_fresh(fetched_at_ms: u64, now_ms: u64, ttl: Duration) -> bool {
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    now_ms >= fetched_at_ms && (now_ms - fetched_at_ms) < ttl_ms
}

/// Thread-safe in-memory metadata cache for locally pulled Ollama models (`/api/tags` + `/api/show`).
#[derive(Debug, Default)]
pub struct LocalOllamaCatalogCache {
    state: RwLock<LocalOllamaCatalogState>,
}

impl LocalOllamaCatalogCache {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            state: RwLock::new(LocalOllamaCatalogState {
                base_url: base_url.into(),
                ..Default::default()
            }),
        }
    }

    pub fn snapshot(&self) -> LocalOllamaCatalogSnapshot {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        LocalOllamaCatalogSnapshot {
            models: guard.models.clone(),
            fetched: guard.fetched_at_ms.is_some(),
            last_error: guard.last_error.clone(),
        }
    }

    pub fn fetched_at_ms(&self) -> Option<u64> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.fetched_at_ms
    }

    pub fn get_model(&self, id: &str) -> Option<LocalOllamaModelInfo> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.by_id.get(id).cloned()
    }

    pub fn thinking_support_for(&self, id: &str) -> OllamaThinkingSupport {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .by_id
            .get(id)
            .map(LocalOllamaModelInfo::thinking_support)
            .unwrap_or(OllamaThinkingSupport::None)
    }

    pub fn context_window_for(&self, id: &str) -> Option<u64> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.by_id.get(id).and_then(|m| m.context_window)
    }

    pub fn is_fresh(&self, base_url: &str, ttl: Duration) -> bool {
        self.is_fresh_at(base_url, ttl, current_epoch_ms())
    }

    pub(crate) fn is_fresh_at(&self, base_url: &str, ttl: Duration, now_ms: u64) -> bool {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.base_url == base_url
            && guard
                .fetched_at_ms
                .is_some_and(|at_ms| is_epoch_fresh(at_ms, now_ms, ttl))
    }

    pub fn update(&self, base_url: &str, models: Vec<LocalOllamaModelInfo>) {
        self.update_at(base_url, models, current_epoch_ms());
    }

    pub(crate) fn update_at(&self, base_url: &str, models: Vec<LocalOllamaModelInfo>, now_ms: u64) {
        let mut by_id = HashMap::with_capacity(models.len());
        for model in &models {
            by_id.insert(model.id.clone(), model.clone());
        }
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.base_url = base_url.to_string();
        guard.models = models;
        guard.by_id = by_id;
        guard.fetched_at_ms = Some(now_ms);
        guard.last_error = None;
    }

    pub fn record_error(&self, base_url: &str, error: String) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.base_url != base_url {
            guard.base_url = base_url.to_string();
            guard.models.clear();
            guard.by_id.clear();
            guard.fetched_at_ms = None;
        }
        guard.last_error = Some(error);
    }
}

fn non_empty_trimmed(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

pub(crate) fn is_likely_embedding_model_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = base.split(':').next().unwrap_or(base);
    stem.contains("embed")
        || stem.starts_with("bge-")
        || stem.starts_with("bge_")
        || stem == "all-minilm"
        || stem.starts_with("all-minilm-")
        || stem.starts_with("paraphrase-multilingual")
        || stem.starts_with("rerank")
        || stem.contains("-reranker")
}

/// Parses Ollama `GET /api/tags` JSON into validated, deduplicated [`LocalOllamaTagSummary`] items.
pub fn parse_local_ollama_tags(body: &[u8]) -> Result<Vec<LocalOllamaTagSummary>, ProviderError> {
    #[derive(Deserialize)]
    struct TagsResponse {
        #[serde(default)]
        models: Vec<TagEntry>,
    }

    #[derive(Deserialize)]
    struct TagDetails {
        #[serde(default)]
        family: Option<String>,
        #[serde(default)]
        parameter_size: Option<String>,
        #[serde(default)]
        quantization_level: Option<String>,
    }

    #[derive(Deserialize)]
    struct TagEntry {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        details: Option<TagDetails>,
    }

    let parsed: TagsResponse = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream("Local Ollama /api/tags returned invalid JSON".to_string())
    })?;

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(parsed.models.len());

    for entry in parsed.models {
        let Some(raw_id) = entry
            .name
            .as_deref()
            .or(entry.model.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if validate_ollama_local_model_id(raw_id).is_err() {
            continue;
        }
        if !seen.insert(raw_id.to_string()) {
            continue;
        }
        let details = entry.details;
        out.push(LocalOllamaTagSummary {
            id: raw_id.to_string(),
            size_bytes: entry.size.filter(|&s| s > 0),
            family: details
                .as_ref()
                .and_then(|d| non_empty_trimmed(d.family.clone())),
            parameter_size: details
                .as_ref()
                .and_then(|d| non_empty_trimmed(d.parameter_size.clone())),
            quantization_level: details
                .as_ref()
                .and_then(|d| non_empty_trimmed(d.quantization_level.clone())),
        });
    }

    Ok(out)
}

fn extract_context_length_from_model_info(model_info: &Map<String, Value>) -> Option<u64> {
    if let Some(val) = model_info.get("context_length").and_then(Value::as_u64)
        && val > 0
    {
        return Some(val);
    }
    model_info
        .iter()
        .filter(|(k, _)| k.ends_with(".context_length"))
        .filter_map(|(_, v)| v.as_u64())
        .filter(|&v| v > 0)
        .max()
}

fn extract_num_ctx_from_parameters(parameters: &str) -> Option<u64> {
    for line in parameters.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(key), Some(val)) = (parts.next(), parts.next())
            && key.eq_ignore_ascii_case("num_ctx")
            && let Ok(parsed) = val.parse::<u64>()
            && parsed > 0
        {
            return Some(parsed);
        }
    }
    None
}

/// Parses Ollama `POST /api/show` JSON into authoritative local model capabilities and limits.
///
/// Honors ADR 0001: when an explicit `"thinking"` field is present in `/api/show`, it is
/// authoritative over `capabilities[]` (so `thinking: null` or `thinking: false` disables
/// thinking even if `capabilities` includes `"thinking"`). On older Ollama daemons that omit
/// `"thinking"`, falls back to `capabilities` containing `"thinking"`.
pub fn parse_local_ollama_show_response(
    body: &[u8],
) -> Result<LocalOllamaShowMetadata, ProviderError> {
    let root: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream("Local Ollama /api/show returned invalid JSON".to_string())
    })?;
    let obj = root.as_object().ok_or_else(|| {
        ProviderError::Upstream("Local Ollama /api/show response must be a JSON object".to_string())
    })?;

    let capabilities: Vec<String> = obj
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let has_cap = |name: &str| capabilities.iter().any(|c| c == name);
    let is_chat_capable = if capabilities.is_empty() {
        true
    } else {
        has_cap("completion")
    };
    let supports_tools = has_cap("tools");
    let supports_vision = has_cap("vision");

    let (supports_thinking, thinking_levels, thinking_default, thinking_allow_disable) =
        if let Some(thinking_val) = obj.get("thinking") {
            match thinking_val {
                Value::Null | Value::Bool(false) => (false, Vec::new(), None, false),
                Value::Bool(true) => (true, Vec::new(), Some("on".to_string()), true),
                Value::Object(t_obj) => {
                    let levels: Vec<String> = t_obj
                        .get("values")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(|s| s.trim().to_ascii_lowercase())
                                .filter(|s| !s.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    let default = t_obj.get("default").and_then(|v| match v {
                        Value::String(s) => {
                            let trimmed = s.trim().to_ascii_lowercase();
                            (!trimmed.is_empty()).then_some(trimmed)
                        }
                        Value::Bool(true) => Some("on".to_string()),
                        Value::Bool(false) => Some("off".to_string()),
                        _ => None,
                    });
                    let allow_disable = t_obj
                        .get("allow_disable")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let enabled = t_obj
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if !enabled && levels.is_empty() {
                        (false, Vec::new(), None, false)
                    } else {
                        (true, levels, default, allow_disable)
                    }
                }
                _ => (false, Vec::new(), None, false),
            }
        } else if has_cap("thinking") {
            (true, Vec::new(), Some("on".to_string()), true)
        } else {
            (false, Vec::new(), None, false)
        };

    let model_info_ctx = obj
        .get("model_info")
        .and_then(Value::as_object)
        .and_then(extract_context_length_from_model_info);
    let params_ctx = obj
        .get("parameters")
        .and_then(Value::as_str)
        .and_then(extract_num_ctx_from_parameters);
    let context_window = model_info_ctx.or(params_ctx);

    let details = obj.get("details").and_then(Value::as_object);
    let detail_str = |key: &str| {
        details
            .and_then(|d| d.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    Ok(LocalOllamaShowMetadata {
        context_window,
        family: detail_str("family"),
        parameter_size: detail_str("parameter_size"),
        quantization_level: detail_str("quantization_level"),
        supports_tools,
        supports_vision,
        supports_thinking,
        thinking_levels,
        thinking_default,
        thinking_allow_disable,
        is_chat_capable,
    })
}

/// Combines `/api/tags` and optional `/api/show` metadata into a [`LocalOllamaModelInfo`].
/// Returns `None` for non-chat (embedding/reranker) models that should not appear in the picker.
pub fn merge_tag_and_show(
    tag: &LocalOllamaTagSummary,
    show: Option<&LocalOllamaShowMetadata>,
) -> Option<LocalOllamaModelInfo> {
    match show {
        Some(meta) => {
            if !meta.is_chat_capable {
                return None;
            }
            if !meta.supports_tools
                && !meta.supports_vision
                && !meta.supports_thinking
                && is_likely_embedding_model_id(&tag.id)
            {
                return None;
            }
            Some(LocalOllamaModelInfo {
                id: tag.id.clone(),
                display_name: ollama_local_display_name(&tag.id),
                context_window: meta.context_window,
                size_bytes: tag.size_bytes,
                parameter_size: tag
                    .parameter_size
                    .clone()
                    .or_else(|| meta.parameter_size.clone()),
                quantization_level: tag
                    .quantization_level
                    .clone()
                    .or_else(|| meta.quantization_level.clone()),
                family: tag.family.clone().or_else(|| meta.family.clone()),
                supports_tools: meta.supports_tools,
                supports_vision: meta.supports_vision,
                supports_thinking: meta.supports_thinking,
                thinking_levels: meta.thinking_levels.clone(),
                thinking_default: meta.thinking_default.clone(),
                thinking_allow_disable: meta.thinking_allow_disable,
            })
        }
        None => {
            if is_likely_embedding_model_id(&tag.id) {
                return None;
            }
            Some(LocalOllamaModelInfo {
                id: tag.id.clone(),
                display_name: ollama_local_display_name(&tag.id),
                context_window: None,
                size_bytes: tag.size_bytes,
                parameter_size: tag.parameter_size.clone(),
                quantization_level: tag.quantization_level.clone(),
                family: tag.family.clone(),
                supports_tools: false,
                supports_vision: false,
                supports_thinking: false,
                thinking_levels: Vec::new(),
                thinking_default: None,
                thinking_allow_disable: false,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tags_deduplicates_and_rejects_malformed_ids() {
        let body = br#"{
            "models": [
                {
                    "name": "qwen3:32b",
                    "size": 20123456789,
                    "details": { "family": "qwen3", "parameter_size": "32.8B", "quantization_level": "Q4_K_M" }
                },
                { "name": "qwen3:32b", "size": 123 },
                { "name": "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M", "size": 42000 },
                { "name": "../escape:latest", "size": 100 },
                { "name": "nomic-embed-text:latest", "size": 274000000 }
            ]
        }"#;

        let tags = parse_local_ollama_tags(body).expect("parse tags");
        assert_eq!(tags.len(), 3);
        assert_eq!(tags[0].id, "qwen3:32b");
        assert_eq!(tags[0].parameter_size.as_deref(), Some("32.8B"));
        assert_eq!(tags[0].quantization_level.as_deref(), Some("Q4_K_M"));
        assert_eq!(
            tags[1].id,
            "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M"
        );
        assert_eq!(tags[2].id, "nomic-embed-text:latest");
    }

    #[test]
    fn parses_show_authoritative_thinking_context_and_filters_embeddings() {
        // Explicit thinking: null overrides capabilities: ["thinking"] (ADR 0001).
        let show_null_think = br#"{
            "capabilities": ["completion", "tools", "vision", "thinking"],
            "thinking": null,
            "model_info": { "mistral.context_length": 131072 }
        }"#;
        let meta = parse_local_ollama_show_response(show_null_think).expect("parse show");
        assert!(meta.is_chat_capable);
        assert!(meta.supports_tools);
        assert!(meta.supports_vision);
        assert!(!meta.supports_thinking);
        assert_eq!(meta.context_window, Some(131_072));

        // Explicit levels object.
        let show_levels = br#"{
            "capabilities": ["completion", "tools", "thinking"],
            "thinking": { "values": ["low", "medium", "high"], "default": "medium", "allow_disable": false },
            "model_info": { "gptoss.context_length": 65536 }
        }"#;
        let meta_levels = parse_local_ollama_show_response(show_levels).expect("parse levels");
        assert!(meta_levels.supports_thinking);
        assert_eq!(meta_levels.thinking_levels, vec!["low", "medium", "high"]);
        assert_eq!(meta_levels.thinking_default.as_deref(), Some("medium"));
        assert!(!meta_levels.thinking_allow_disable);
        assert_eq!(meta_levels.context_window, Some(65_536));

        // Legacy Ollama without top-level `thinking` falls back to capabilities.
        let show_legacy = br#"{
            "capabilities": ["completion", "tools", "thinking"],
            "parameters": "temperature 0.7\nnum_ctx 32768\n"
        }"#;
        let meta_legacy = parse_local_ollama_show_response(show_legacy).expect("parse legacy");
        assert!(meta_legacy.supports_thinking);
        assert!(meta_legacy.thinking_levels.is_empty());
        assert_eq!(meta_legacy.context_window, Some(32_768));

        // Pure embedding model is filtered out on merge.
        let show_embed = br#"{
            "capabilities": ["embedding"],
            "model_info": { "bert.context_length": 2048 }
        }"#;
        let meta_embed = parse_local_ollama_show_response(show_embed).expect("parse embed");
        assert!(!meta_embed.is_chat_capable);
        let embed_tag = LocalOllamaTagSummary {
            id: "nomic-embed-text:latest".to_string(),
            size_bytes: Some(274_000_000),
            family: Some("nomic-bert".to_string()),
            parameter_size: Some("137M".to_string()),
            quantization_level: Some("F16".to_string()),
        };
        assert!(merge_tag_and_show(&embed_tag, Some(&meta_embed)).is_none());
        assert!(merge_tag_and_show(&embed_tag, None).is_none());
    }

    #[test]
    fn wall_clock_ttl_cache_tracks_fetched_at_ms_and_handles_backward_clock_jump() {
        let cache = LocalOllamaCatalogCache::new("http://127.0.0.1:11434");
        assert_eq!(cache.fetched_at_ms(), None);
        assert!(!cache.is_fresh_at("http://127.0.0.1:11434", Duration::from_secs(30), 10_000));

        cache.update_at("http://127.0.0.1:11434", Vec::new(), 100_000);
        assert_eq!(cache.fetched_at_ms(), Some(100_000));
        assert!(cache.is_fresh_at("http://127.0.0.1:11434", Duration::from_secs(30), 100_000));
        assert!(cache.is_fresh_at("http://127.0.0.1:11434", Duration::from_secs(30), 129_999));
        assert!(!cache.is_fresh_at("http://127.0.0.1:11434", Duration::from_secs(30), 130_000));
        assert!(
            !cache.is_fresh_at("http://127.0.0.1:11434", Duration::from_secs(30), 99_999),
            "backward clock jump must mark cache stale rather than freezing TTL"
        );
    }
}
