//! Declarative, ordered schema-fallback extraction for custom OpenAI-compatible `/models`
//! metadata (GitHub #445).
//!
//! Each metadata field is resolved by iterating an ordered table of JSON paths / extractor
//! descriptors and taking the first candidate that yields a **valid** parsed value.
//! Missing keys, `null`, wrong JSON types, out-of-range numbers, blank strings, and empty or
//! unparseable arrays fall through cleanly to the next candidate.
//!
//! Charter invariant (`C1` / `S9`): extracts fixed structural metadata only (`id`,
//! `display_name`, token limits, `supports_images`, `effort_levels`, `default_effort`) —
//! never descriptions, prompts, or raw JSON blobs.

use companion_core::{RoutingEffort, sanitize_model_display_name};
use serde_json::{Map, Value};

/// Upper bound for advertised context windows and max output token limits.
pub(crate) const MAX_REASONABLE_CONTEXT_WINDOW: u64 = 100_000_000;

const ENVELOPE_ARRAY_KEYS: &[&str] = &["data", "models"];

const ID_PATHS: &[&[&str]] = &[&["id"], &["name"]];
const DISPLAY_NAME_PATHS: &[&[&str]] = &[&["display_name"], &["displayName"], &["name"]];
const CONTEXT_WINDOW_PATHS: &[&[&str]] = &[
    &["context_window"],
    &["context_length"],
    &["max_context_length"],
    &["max_model_len"],
    &["limit", "context"],
];
const MAX_OUTPUT_TOKENS_PATHS: &[&[&str]] = &[
    &["max_output_tokens"],
    &["max_completion_tokens"],
    &["top_provider", "max_completion_tokens"],
    &["limit", "output"],
];
const INPUT_MODALITIES_PATHS: &[&[&str]] = &[
    &["input_modalities"],
    &["architecture", "input_modalities"],
    &["modalities", "input"],
];
const DEFAULT_EFFORT_PATHS: &[&[&str]] = &[
    &["effort", "default_level"],
    &["default_reasoning_effort"],
    &["default_reasoning_level"],
];

#[derive(Clone, Copy)]
enum EffortListShape {
    /// Array of effort strings (e.g. `["low", "medium", "high"]`).
    StringsOnly,
    /// Array of `{ "effort": "<level>" }` objects or bare effort strings (including mixed arrays).
    EffortObjectsOrStrings,
}

struct EffortLevelsExtractor {
    path: &'static [&'static str],
    shape: EffortListShape,
}

const EFFORT_LEVEL_EXTRACTORS: &[EffortLevelsExtractor] = &[
    EffortLevelsExtractor {
        path: &["effort", "supported_levels"],
        shape: EffortListShape::StringsOnly,
    },
    EffortLevelsExtractor {
        path: &["supported_reasoning_efforts"],
        shape: EffortListShape::StringsOnly,
    },
    EffortLevelsExtractor {
        path: &["reasoning_levels"],
        shape: EffortListShape::StringsOnly,
    },
    EffortLevelsExtractor {
        path: &["supported_reasoning_levels"],
        shape: EffortListShape::EffortObjectsOrStrings,
    },
];

/// Structural metadata extracted from a single `/models` JSON object prior to ID validation
/// and deduplication.
pub(crate) struct ExtractedModelMetadata<'a> {
    pub raw_id: &'a str,
    pub sanitized_display_name: Option<String>,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: Option<bool>,
    pub effort_levels: Vec<RoutingEffort>,
    pub default_effort: Option<RoutingEffort>,
}

/// Extracts the model array from supported `/models` envelopes in precedence order:
/// bare `[...]` -> `{ "data": [...] }` -> `{ "models": [...] }`.
///
/// A non-array `data` field (e.g. `null`) falls through to `models`; a valid empty
/// `data: []` stops and returns `Some(&[])`.
pub(crate) fn extract_models_array(parsed: &Value) -> Option<&[Value]> {
    match parsed {
        Value::Array(arr) => Some(arr.as_slice()),
        Value::Object(obj) => ENVELOPE_ARRAY_KEYS
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_array).map(Vec::as_slice)),
        _ => None,
    }
}

/// Extracts all supported structural metadata fields from a `/models` object entry.
/// Returns `None` if no valid non-empty model ID can be extracted.
pub(crate) fn extract_model_metadata(
    obj: &Map<String, Value>,
) -> Option<ExtractedModelMetadata<'_>> {
    let raw_id = extract_first_from_paths(obj, ID_PATHS, parse_non_empty_str)?;
    let sanitized_display_name =
        extract_first_from_paths(obj, DISPLAY_NAME_PATHS, parse_display_name);
    let context_window = extract_first_from_paths(obj, CONTEXT_WINDOW_PATHS, parse_token_limit);
    let max_output_tokens =
        extract_first_from_paths(obj, MAX_OUTPUT_TOKENS_PATHS, parse_token_limit);
    let supports_images =
        extract_first_from_paths(obj, INPUT_MODALITIES_PATHS, parse_supports_images);
    let effort_levels = extract_effort_levels(obj);
    let default_effort = extract_default_effort(obj, &effort_levels);

    Some(ExtractedModelMetadata {
        raw_id,
        sanitized_display_name,
        context_window,
        max_output_tokens,
        supports_images,
        effort_levels,
        default_effort,
    })
}

fn lookup_path<'a>(obj: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let (&first, rest) = path.split_first()?;
    let mut current = obj.get(first)?;
    for &segment in rest {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn extract_first_from_paths<'a, T>(
    obj: &'a Map<String, Value>,
    paths: &[&[&str]],
    parse: impl Fn(&'a Value) -> Option<T>,
) -> Option<T> {
    paths
        .iter()
        .find_map(|path| lookup_path(obj, path).and_then(&parse))
}

fn parse_non_empty_str(val: &Value) -> Option<&str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn parse_display_name(val: &Value) -> Option<String> {
    val.as_str().and_then(sanitize_model_display_name)
}

fn parse_token_limit(val: &Value) -> Option<u64> {
    val.as_u64()
        .filter(|&n| n > 0 && n <= MAX_REASONABLE_CONTEXT_WINDOW)
}

fn is_image_modality(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.eq_ignore_ascii_case(b"image")
        || (bytes.len() > 6 && bytes[..6].eq_ignore_ascii_case(b"image/"))
}

fn parse_supports_images(val: &Value) -> Option<bool> {
    let arr = val.as_array()?;
    let mut saw_non_empty_string = false;
    let mut supports_image = false;
    for entry in arr {
        if let Some(trimmed) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            saw_non_empty_string = true;
            if is_image_modality(trimmed) {
                supports_image = true;
            }
        }
    }
    saw_non_empty_string.then_some(supports_image)
}

fn extract_effort_levels(obj: &Map<String, Value>) -> Vec<RoutingEffort> {
    EFFORT_LEVEL_EXTRACTORS
        .iter()
        .find_map(|ext| {
            let arr = lookup_path(obj, ext.path)?.as_array()?;
            let mut levels = Vec::new();
            for entry in arr {
                let raw = match ext.shape {
                    EffortListShape::StringsOnly => entry.as_str(),
                    EffortListShape::EffortObjectsOrStrings => entry.as_str().or_else(|| {
                        entry
                            .as_object()
                            .and_then(|o| o.get("effort"))
                            .and_then(Value::as_str)
                    }),
                };
                if let Some(parsed) = raw.and_then(|s| RoutingEffort::parse_ci(s.trim()))
                    && !levels.contains(&parsed)
                {
                    levels.push(parsed);
                }
            }
            (!levels.is_empty()).then_some(levels)
        })
        .unwrap_or_default()
}

fn extract_default_effort(
    obj: &Map<String, Value>,
    effort_levels: &[RoutingEffort],
) -> Option<RoutingEffort> {
    if effort_levels.is_empty() {
        return None;
    }
    extract_first_from_paths(obj, DEFAULT_EFFORT_PATHS, |val| {
        val.as_str()
            .and_then(|s| RoutingEffort::parse_ci(s.trim()))
            .filter(|d| effort_levels.contains(d))
    })
}
