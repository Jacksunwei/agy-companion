use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::catalog::OpenRouterModelPricing;
use crate::ProviderError;

/// Maximum streaming response body accepted from `GET <base_url>/endpoints/zdr` (16 MiB).
pub const MAX_OPENROUTER_ZDR_BODY_BYTES: usize = 16 * 1024 * 1024;

const MIN_CODING_CONTEXT_LENGTH: u64 = 64_000;
const MIN_CODING_MAX_OUTPUT_TOKENS: u64 = 8_192;

const EXACT_DENYLIST_TOKENS: &[&str] = &[
    "llama-guard",
    "gpt-oss-safeguard",
    "safeguard",
    "moderation",
    "shieldgemma",
    "mythomax",
    "euryale",
    "rocinante",
    "lumimaid",
    "unslopnemo",
    "hy-mt2",
    "schematron",
    "deep-research",
    "sonar",
];

const LEFT_BOUNDED_DENYLIST_PREFIXES: &[&str] = &["unslop", "hy-mt"];

/// Deterministic Policy 3 coding-fitness gate failure reason attached non-destructively to
/// [`super::OpenRouterModelInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodingFilterReason {
    NonTextInput,
    NonTextOutput,
    NoTools,
    LowContext,
    LowMaxOutput,
    DynamicRouter,
    BatchOnly,
    WebSearchSurcharge,
    NonCodingSpecialty,
}

/// Aggregated active (`status == 0`) Zero Data Retention status for a single OpenRouter `model_id`
/// parsed from `GET /api/v1/endpoints/zdr`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenRouterZdrStatus {
    pub zdr_supported: bool,
    pub zdr_strict: bool,
}

/// Returns `true` if `id` carries `:<modifier>` anywhere after the first `:` (ASCII case-insensitive).
pub fn has_colon_modifier(id: &str, modifier: &str) -> bool {
    id.split(':')
        .skip(1)
        .any(|m| m.eq_ignore_ascii_case(modifier))
}

fn is_slug_delimiter(b: u8) -> bool {
    matches!(b, b'/' | b'-' | b'_' | b':' | b'.')
}

fn contains_bounded_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start_search = 0;
    while start_search < haystack.len() {
        let Some(rel) = haystack[start_search..].find(needle) else {
            break;
        };
        let start = start_search + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || is_slug_delimiter(bytes[start - 1]);
        let right_ok = end == bytes.len() || is_slug_delimiter(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        start_search = start + step;
    }
    false
}

fn contains_left_bounded_prefix(haystack: &str, prefix: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start_search = 0;
    while start_search < haystack.len() {
        let Some(rel) = haystack[start_search..].find(prefix) else {
            break;
        };
        let start = start_search + rel;
        if start == 0 || is_slug_delimiter(bytes[start - 1]) {
            return true;
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        start_search = start + step;
    }
    false
}

fn is_non_coding_specialty_slug(lower_id: &str) -> bool {
    let base = lower_id.split(':').next().unwrap_or(lower_id);
    if matches!(
        base,
        "scaledown/summarize" | "scaledown/extract" | "scaledown/toolcall"
    ) {
        return true;
    }
    if EXACT_DENYLIST_TOKENS
        .iter()
        .any(|token| contains_bounded_token(lower_id, token))
    {
        return true;
    }
    LEFT_BOUNDED_DENYLIST_PREFIXES
        .iter()
        .any(|prefix| contains_left_bounded_prefix(lower_id, prefix))
}

/// Evaluates deterministic Policy 3 coding-fitness gates (`G1–G8` + `:online`) for a parsed
/// OpenRouter model entry. Returns an empty `Vec` iff the model is `coding_ready`.
pub fn classify_coding_fitness(
    id: &str,
    input_modalities: Option<&[&str]>,
    output_modalities: Option<&[&str]>,
    supports_tools: bool,
    context_length: Option<u64>,
    max_output_tokens: Option<u64>,
    pricing: &OpenRouterModelPricing,
) -> Vec<CodingFilterReason> {
    let mut reasons = Vec::new();

    // G1: text input modality required when input_modalities is present and non-empty (fail-open otherwise).
    if let Some(inputs) = input_modalities
        && !inputs.is_empty()
        && !inputs.iter().any(|m| m.eq_ignore_ascii_case("text"))
    {
        reasons.push(CodingFilterReason::NonTextInput);
    }

    // G2: text-only output required when output_modalities is present and non-empty (fail-open otherwise).
    if let Some(outputs) = output_modalities
        && !outputs.is_empty()
    {
        let has_text = outputs.iter().any(|m| m.eq_ignore_ascii_case("text"));
        let has_media_out = outputs.iter().any(|m| {
            m.eq_ignore_ascii_case("image")
                || m.eq_ignore_ascii_case("audio")
                || m.eq_ignore_ascii_case("video")
        });
        if !has_text || has_media_out {
            reasons.push(CodingFilterReason::NonTextOutput);
        }
    }

    // G3: tool calling required for agentic coding workflows.
    if !supports_tools {
        reasons.push(CodingFilterReason::NoTools);
    }

    // G4: context window >= 64k (fail-closed if missing).
    if context_length.is_none_or(|c| c < MIN_CODING_CONTEXT_LENGTH) {
        reasons.push(CodingFilterReason::LowContext);
    }

    // G5: max output tokens >= 8k when advertised (`None` passes).
    if max_output_tokens.is_some_and(|m| m < MIN_CODING_MAX_OUTPUT_TOKENS) {
        reasons.push(CodingFilterReason::LowMaxOutput);
    }

    let lower = id.to_ascii_lowercase();

    // G6: exclude `openrouter/*` meta-routers and dynamic/missing pricing (`-1` already maps to `None`).
    if lower.starts_with("openrouter/") || pricing.prompt.is_none() || pricing.completion.is_none()
    {
        reasons.push(CodingFilterReason::DynamicRouter);
    }

    // G7: exclude async `:batch` queue variants.
    if has_colon_modifier(id, "batch") {
        reasons.push(CodingFilterReason::BatchOnly);
    }

    // `:online` modifier attaches per-request web-search surcharge.
    if has_colon_modifier(id, "online") {
        reasons.push(CodingFilterReason::WebSearchSurcharge);
    }

    // G8: token-bounded specialty/safety-classifier slug denylist.
    if is_non_coding_specialty_slug(&lower) {
        reasons.push(CodingFilterReason::NonCodingSpecialty);
    }

    reasons
}

/// Defensively parses OpenRouter `GET /api/v1/endpoints/zdr` JSON (`{ "data": [...] }`), joining
/// strictly active endpoints (`status == 0`) per `model_id`.
///
/// - `zdr_supported = true` when at least one active (`status == 0`) endpoint exists.
/// - `zdr_strict = true` when at least one active (`status == 0`) endpoint has
///   `safety_retention == Some(false)` (missing/null `safety_retention` treated fail-safely as non-strict).
pub fn parse_openrouter_zdr_endpoints_response(
    body: &[u8],
) -> Result<HashMap<String, OpenRouterZdrStatus>, ProviderError> {
    let parsed: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream(
            "OpenRouter /endpoints/zdr response contained invalid JSON".to_string(),
        )
    })?;
    let items = parsed
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProviderError::Upstream(
                "OpenRouter /endpoints/zdr response missing 'data' array".to_string(),
            )
        })?;

    let mut map: HashMap<String, OpenRouterZdrStatus> = HashMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("status").and_then(Value::as_i64) != Some(0) {
            continue;
        }
        let Some(model_id) = obj
            .get("model_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let entry = map.entry(model_id.to_string()).or_default();
        entry.zdr_supported = true;
        if obj.get("safety_retention").and_then(Value::as_bool) == Some(false) {
            entry.zdr_strict = true;
        }
    }

    Ok(map)
}
