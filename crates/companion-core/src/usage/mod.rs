pub mod agy_projects;
#[cfg(feature = "sqlite")]
pub mod query;
#[cfg(feature = "sqlite")]
pub mod session;
pub mod session_types;
#[cfg(feature = "sqlite")]
pub mod sqlite;

pub use agy_projects::{
    AGY_SUMMARIES_DB_FILENAME, ANTIGRAVITY_APP_DATA_DIR_ENV, default_agy_projects_dir,
    default_agy_summaries_db, default_agy_summaries_dbs, default_agy_summaries_dbs_from,
    load_agy_project_names,
};
#[cfg(feature = "sqlite")]
pub use agy_projects::{
    load_all_conversation_agy_projects_from_dbs, load_conversation_agy_projects,
    load_conversation_agy_projects_from_dbs,
};
#[cfg(feature = "sqlite")]
pub use query::{
    query_usage_summary, query_usage_summary_at,
    query_usage_summary_now_with_projects_and_resolved_cids,
    query_usage_summary_now_with_projects_and_summaries, query_usage_summary_now_with_projects_dir,
    query_usage_summary_with_projects_and_resolved_cids,
    query_usage_summary_with_projects_and_summaries, query_usage_summary_with_projects_dir,
};
#[cfg(feature = "sqlite")]
pub use session::{query_session_usage, query_session_usage_at};
pub use session_types::{SessionUsage, SessionUsageRow, SessionUsageScope, SessionUsageTotals};
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteUsageSink;

use std::fmt;

use chrono::{DateTime, Datelike, Duration, Local, LocalResult, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub const USAGE_DB_FILENAME: &str = "usage.db";
pub const USAGE_DB_SCHEMA_VERSION: u32 = 4;
pub const MAX_RESPONSE_ID_LEN: usize = 128;
pub const MIN_CONVERSATION_ID_LEN: usize = 6;
pub const MAX_CONVERSATION_ID_LEN: usize = 64;
pub const MAX_MODEL_DISPLAY_NAME_LEN: usize = 128;
pub const MAX_PROJECT_PATH_LEN: usize = 256;
pub const AGY_PROJECT_PREFIX: &str = "agy:";
pub const MAX_AGY_PROJECT_ID_LEN: usize = 128;

fn is_valid_agy_project_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_AGY_PROJECT_ID_LEN
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns `true` when `key` is a valid canonical `agy:<project_id>` key.
pub fn is_agy_project_key(key: &str) -> bool {
    key.strip_prefix(AGY_PROJECT_PREFIX)
        .is_some_and(is_valid_agy_project_id)
}

/// Formats and validates a raw Antigravity `project_id` into a canonical `agy:<project_id>` key.
///
/// Trims outer whitespace and rejects empty values, `..`, control characters / NUL, characters
/// outside `[A-Za-z0-9._-]`, and lengths over `MAX_AGY_PROJECT_ID_LEN` (128).
pub fn format_agy_project_key(raw_id: &str) -> Option<String> {
    let trimmed = raw_id.trim();
    if !is_valid_agy_project_id(trimmed) {
        return None;
    }
    Some(format!("{AGY_PROJECT_PREFIX}{trimmed}"))
}

/// Normalizes any valid RFC-3339 timestamp with a 4-digit UTC year (`0000..=9999`)
/// to strict `YYYY-MM-DDTHH:MM:SSZ` format required by `WINDOW_FILTER_SQL`.
pub fn normalize_utc_timestamp(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = DateTime::parse_from_rfc3339(trimmed)
        .ok()?
        .with_timezone(&Utc);
    let year = parsed.year();
    if !(0..=9999).contains(&year) {
        return None;
    }
    Some(parsed.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Sanitizes an upstream `responseId` / `response.responseId` before persistence:
/// trims ASCII whitespace, rejects empty values, values longer than `MAX_RESPONSE_ID_LEN`,
/// or any byte outside printable non-space ASCII (`0x21..=0x7E`).
pub fn sanitize_response_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESPONSE_ID_LEN {
        return None;
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Sanitizes a conversation / cascade identifier to `[0-9a-zA-Z_-]{6,64}`.
pub fn sanitize_conversation_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(MIN_CONVERSATION_ID_LEN..=MAX_CONVERSATION_ID_LEN).contains(&trimmed.len()) {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Sanitizes an optional human-readable model display name by stripping control
/// characters, trimming outer whitespace, and capping at `MAX_MODEL_DISPLAY_NAME_LEN` chars.
pub fn sanitize_model_display_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_MODEL_DISPLAY_NAME_LEN)
        .collect();
    let final_trimmed = cleaned.trim();
    if final_trimmed.is_empty() {
        None
    } else {
        Some(final_trimmed.to_string())
    }
}

fn percent_decode_uri_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                crate::validation::decode_ascii_hex_nibble(bytes[i + 1]),
                crate::validation::decode_ascii_hex_nibble(bytes[i + 2]),
            )
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn trim_trailing_slashes_preserving_root(path: &mut String) {
    while path.ends_with('/') {
        if path == "/" {
            break;
        }
        let bytes = path.as_bytes();
        if bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/'
        {
            break;
        }
        path.pop();
    }
}

fn is_windows_drive_prefixed_slash(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
}

/// Sanitizes and normalizes a workspace / project path or `file://` URI before persistence:
/// strips `file://` (percent-decoding the URI path safely), normalizes `\` to `/`,
/// strips control characters and NUL, trims outer whitespace and trailing slashes (preserving
/// `/` and Windows drive roots like `C:/`), rejects `..` path traversal segments (S6),
/// caps length at `MAX_PROJECT_PATH_LEN` characters, and returns `None` if empty.
pub fn sanitize_project_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix(AGY_PROJECT_PREFIX) {
        return format_agy_project_key(rest);
    }

    let (decoded, was_file_uri) =
        if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
            let rest = &trimmed[7..];
            let without_localhost =
                if rest.len() >= 10 && rest[..10].eq_ignore_ascii_case("localhost/") {
                    &rest[9..]
                } else {
                    rest
                };
            (percent_decode_uri_path(without_localhost)?, true)
        } else {
            (trimmed.to_string(), false)
        };

    let mut normalized: String = decoded
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '\\' { '/' } else { c })
        .collect::<String>()
        .trim()
        .to_string();

    if was_file_uri && is_windows_drive_prefixed_slash(&normalized) {
        normalized.remove(0);
    }

    if normalized.split('/').any(|seg| seg == "..") {
        return None;
    }

    trim_trailing_slashes_preserving_root(&mut normalized);
    if normalized.is_empty() {
        return None;
    }

    if normalized.chars().count() > MAX_PROJECT_PATH_LEN {
        normalized = normalized.chars().take(MAX_PROJECT_PATH_LEN).collect();
        normalized = normalized.trim().to_string();
        trim_trailing_slashes_preserving_root(&mut normalized);
        if normalized.split('/').any(|seg| seg == "..") {
            return None;
        }
    }

    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

const AGY_WORKTREES_MARKERS: &[&str] = &[
    "/.gemini/antigravity/worktrees/",
    "/.gemini/antigravity-cli/worktrees/",
];
const MAX_GIT_FILE_BYTES: u64 = 4096;

fn extract_agy_worktree_seg1(path: &str) -> Option<String> {
    let normalized = if path.contains('\\') {
        std::borrow::Cow::Owned(path.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let after = AGY_WORKTREES_MARKERS
        .iter()
        .find_map(|marker| normalized.split_once(marker).map(|(_, tail)| tail))?;
    let mut parts = after.split('/');
    let seg1 = parts.next()?;
    let seg2 = parts.next()?;
    if seg1.is_empty()
        || seg1 == "."
        || seg1 == ".."
        || seg2.is_empty()
        || seg2 == "."
        || seg2 == ".."
    {
        return None;
    }
    Some(seg1.to_string())
}

/// Returns `true` when `path` contains an Antigravity worktree segment
/// `/.gemini/antigravity/worktrees/<seg1>/<seg2>` (with optional trailing subpath).
pub fn is_agy_worktree_path(path: &str) -> bool {
    extract_agy_worktree_seg1(path).is_some()
}

/// Last-resort project label for an unresolved Antigravity worktree path
/// `/.gemini/antigravity/worktrees/<seg1>/<seg2>`: returns `Some(<seg1>)` when `<seg1>`
/// is not a UUID, or `None` for UUID swarm worktrees and non-worktree paths.
pub fn fallback_agy_worktree_project_name(path: &str) -> Option<String> {
    let seg1 = extract_agy_worktree_seg1(path)?;
    if Uuid::parse_str(&seg1).is_ok() {
        return None;
    }
    sanitize_project_path(&seg1)
}

fn is_windows_drive_root_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn normalize_slash_path_stack(base: Option<&str>, target: &str) -> Option<String> {
    let (prefix, initial_rest, target_rest) = if let Some(rest) = target.strip_prefix('/') {
        ("/", "", rest)
    } else if is_windows_drive_root_path(target) {
        (&target[..3], "", &target[3..])
    } else {
        let base = base?;
        if let Some(rest) = base.strip_prefix('/') {
            ("/", rest, target)
        } else if is_windows_drive_root_path(base) {
            (&base[..3], &base[3..], target)
        } else {
            ("", base, target)
        }
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in initial_rest.split('/').chain(target_rest.split('/')) {
        match seg {
            "" | "." => continue,
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }

    if stack.is_empty() {
        if prefix.is_empty() {
            None
        } else {
            Some(prefix.to_string())
        }
    } else {
        Some(format!("{prefix}{}", stack.join("/")))
    }
}

/// Sanitizes `raw` and, when `<sanitized>/.git` is a regular git worktree pointer file
/// (`gitdir: <main-repo>/.git/worktrees/<name>`), resolves it to the canonical `<main-repo>`
/// root using `fs_safe::read_regular_file_utf8_bounded` with `SymlinkPolicy::Reject` (S6).
///
/// Falls back to the sanitized path unchanged if `.git` does not exist, is a directory or
/// symlink, fails bounded reading, or does not reference `/.git/worktrees/`.
pub fn canonicalize_project_path(raw: &str) -> Option<String> {
    let sanitized = sanitize_project_path(raw)?;
    if is_agy_project_key(&sanitized) {
        return Some(sanitized);
    }
    let git_file = std::path::Path::new(&sanitized).join(".git");
    let Ok(Some((contents, _))) = crate::fs_safe::read_regular_file_utf8_bounded(
        &git_file,
        MAX_GIT_FILE_BYTES,
        crate::fs_safe::SymlinkPolicy::Reject,
    ) else {
        return Some(sanitized);
    };

    let first_line = contents.lines().next().unwrap_or("").trim();
    let Some(raw_gitdir) = first_line.strip_prefix("gitdir:").map(str::trim) else {
        return Some(sanitized);
    };
    if raw_gitdir.is_empty() {
        return Some(sanitized);
    }

    let normalized_gitdir: String = raw_gitdir
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '\\' { '/' } else { c })
        .collect();
    let Some(resolved_gitdir) = normalize_slash_path_stack(Some(&sanitized), &normalized_gitdir)
    else {
        return Some(sanitized);
    };

    let Some((main_repo, worktree_tail)) = resolved_gitdir.split_once("/.git/worktrees/") else {
        return Some(sanitized);
    };
    if main_repo.is_empty() || worktree_tail.is_empty() {
        return Some(sanitized);
    }

    match sanitize_project_path(main_repo) {
        Some(canonical) => Some(canonical),
        None => Some(sanitized),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetrySource {
    #[default]
    Proxy,
    Ls,
    Reconciled,
}

impl TelemetrySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Ls => "ls",
            Self::Reconciled => "reconciled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "proxy" => Some(Self::Proxy),
            "ls" => Some(Self::Ls),
            "reconciled" => Some(Self::Reconciled),
            _ => None,
        }
    }
}

impl fmt::Display for TelemetrySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LsSyncWatermark {
    pub cascade_id: String,
    pub trajectory_id: String,
    pub step_offset: u32,
    pub last_modified_utc: String,
    pub updated_at_utc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedModel {
    pub provider: String,
    pub model: String,
    pub compaction_limit_tokens: Option<u64>,
    pub updated_at_utc: String,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiUsageMetadata {
    #[serde(
        rename = "promptTokenCount",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub prompt_token_count: u64,
    #[serde(
        rename = "candidatesTokenCount",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub candidates_token_count: u64,
    #[serde(
        rename = "cachedContentTokenCount",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub cached_content_token_count: u64,
    #[serde(
        rename = "thoughtsTokenCount",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub thoughts_token_count: u64,
}

impl GeminiUsageMetadata {
    fn extract_from_object(value: &Value) -> Option<GeminiUsageMetadata> {
        let obj = value.as_object()?;
        let usage = obj
            .get("usageMetadata")
            .filter(|v| v.is_object())
            .or_else(|| {
                obj.get("response")
                    .and_then(Value::as_object)
                    .and_then(|resp| resp.get("usageMetadata"))
                    .filter(|v| v.is_object())
            })?;
        serde_json::from_value(usage.clone()).ok()
    }

    fn extract_response_id_from_object(value: &Value) -> Option<String> {
        let obj = value.as_object()?;
        obj.get("responseId")
            .and_then(Value::as_str)
            .and_then(sanitize_response_id)
            .or_else(|| {
                obj.get("response")
                    .and_then(Value::as_object)
                    .and_then(|resp| resp.get("responseId"))
                    .and_then(Value::as_str)
                    .and_then(sanitize_response_id)
            })
    }

    pub fn parse_from_json(bytes: &[u8]) -> Option<GeminiUsageMetadata> {
        Self::parse_usage_and_response_id_from_json(bytes).0
    }

    /// Parses `usageMetadata` and optional sanitized `responseId` (top-level or wrapped under
    /// `response.*`) from a JSON object or JSON array chunk without mutating the payload.
    pub fn parse_usage_and_response_id_from_json(
        bytes: &[u8],
    ) -> (Option<GeminiUsageMetadata>, Option<String>) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return (None, None);
        };
        match &value {
            Value::Object(_) => (
                Self::extract_from_object(&value),
                Self::extract_response_id_from_object(&value),
            ),
            Value::Array(items) => (
                items.iter().rev().find_map(Self::extract_from_object),
                items
                    .iter()
                    .rev()
                    .find_map(Self::extract_response_id_from_object),
            ),
            _ => (None, None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEvent {
    pub timestamp_utc: String,
    pub request_id: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub latency_ms: u64,
    pub source: String,
    #[serde(default)]
    pub response_id: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub root_conversation_id: Option<String>,
    #[serde(default)]
    pub parent_conversation_id: Option<String>,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub ttft_ms: Option<u64>,
    #[serde(default)]
    pub model_display_name: Option<String>,
    #[serde(default)]
    pub telemetry_source: TelemetrySource,
    #[serde(default)]
    pub cascade_step_index: Option<u32>,
    #[serde(default)]
    pub project: Option<String>,
}

pub(super) fn canonicalize_usage_model_or_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(' ')
        && let Some(display) = sanitize_model_display_name(trimmed)
    {
        return display;
    }
    crate::models::canonicalize_model_id(trimmed)
}

fn truncate_usage_model_id(s: &str) -> String {
    s.chars().take(crate::models::MAX_MODEL_ID_LEN).collect()
}

/// Returns `true` when `provider` is the generic `"custom"` key or a per-endpoint `"custom:<id>"` key.
pub fn is_custom_provider_key(provider: &str) -> bool {
    provider == "custom" || provider.starts_with("custom:")
}

/// Normalizes a model identifier for usage storage/read/stats according to its `provider`:
/// - For `"custom"` / `"custom:*"`, strips `gemini-api://`/`companion/`/`models/` wrappers,
///   decodes canonical `custom--<endpoint_id>--<escaped>[~e<effort>]` slugs, and preserves raw
///   upstream IDs verbatim without Antigravity `-max`/`-high` truncation.
/// - For `"opencode-go"`, strips `gemini-api://`/`companion/`/`models/` wrappers, decodes canonical
///   `ocgo--<escaped>[~e<effort>]` slugs, and strips legacy `ocgo-` prefixes (+ picker effort
///   suffixes only when `ocgo-` prefixed), while preserving bare upstream IDs like `"qwen4-max"`.
/// - For all other providers, delegates to [`canonicalize_usage_model_or_display`].
pub fn canonicalize_usage_model_for_provider(provider: &str, raw: &str) -> String {
    if is_custom_provider_key(provider) {
        let trimmed = raw.trim();
        if trimmed.contains(' ')
            && let Some(display) = sanitize_model_display_name(trimmed)
        {
            return display;
        }
        let mut s = trimmed;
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
            break;
        }
        let s = s.trim_matches('/').trim();
        let cleaned: String = s
            .chars()
            .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
            .collect();
        if cleaned.is_empty() {
            return "unknown".to_string();
        }
        if cleaned.starts_with("custom--")
            && let Ok(routed) = crate::models::parse_routing_slug(&cleaned)
            && routed.target.provider == crate::models::ProviderId::CustomOpenAi
        {
            return truncate_usage_model_id(&routed.target.upstream_model);
        }
        return truncate_usage_model_id(&cleaned);
    }

    if provider == "ollama-local" {
        let trimmed = raw.trim();
        if trimmed.contains(' ')
            && let Some(display) = sanitize_model_display_name(trimmed)
        {
            return display;
        }
        let mut s = trimmed;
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
            break;
        }
        let s = s.trim_matches('/').trim();
        let cleaned: String = s
            .chars()
            .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
            .collect();
        if cleaned.is_empty() {
            return "unknown".to_string();
        }
        if cleaned.starts_with("olocal--")
            && let Ok(routed) = crate::models::parse_routing_slug(&cleaned)
            && routed.target.provider == crate::models::ProviderId::OllamaLocal
        {
            return truncate_usage_model_id(&routed.target.upstream_model);
        }
        return truncate_usage_model_id(&cleaned);
    }

    if provider != "opencode-go" {
        return canonicalize_usage_model_or_display(raw);
    }

    let trimmed = raw.trim();
    if trimmed.contains(' ')
        && let Some(display) = sanitize_model_display_name(trimmed)
    {
        return display;
    }

    let mut s = trimmed;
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
        break;
    }
    let s = s.trim_matches('/').trim();
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
        .collect();
    if cleaned.is_empty() {
        return "unknown".to_string();
    }

    if cleaned.len() >= 6 && cleaned[..6].eq_ignore_ascii_case("ocgo--") {
        if cleaned.starts_with("ocgo--")
            && let Ok(routed) = crate::models::parse_routing_slug(&cleaned)
            && routed.target.provider == crate::models::ProviderId::OpenCodeGo
        {
            return truncate_usage_model_id(&routed.target.upstream_model);
        }
        return truncate_usage_model_id(&cleaned);
    }

    if let Some(upstream) = crate::opencode_go::opencode_go_upstream_model(&cleaned) {
        let (base, _) = crate::opencode_go::split_opencode_go_effort_suffix(upstream);
        return truncate_usage_model_id(base);
    }

    if cleaned.len() > 5 && cleaned[..5].eq_ignore_ascii_case("ocgo-") {
        let rest = &cleaned[5..];
        if !rest.starts_with('-') {
            let (base, _) = crate::opencode_go::split_opencode_go_effort_suffix(rest);
            if !base.is_empty() {
                return truncate_usage_model_id(base);
            }
        }
    }

    truncate_usage_model_id(&cleaned)
}

impl UsageEvent {
    fn from_parts(
        provider: &str,
        source: &str,
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        let raw_model = model.into();
        let model = canonicalize_usage_model_for_provider(provider, &raw_model);
        Self {
            timestamp_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            request_id: format!("proxy:{}", Uuid::new_v4()),
            provider: provider.to_string(),
            model,
            input_tokens: usage.prompt_token_count,
            output_tokens: usage.candidates_token_count,
            cached_tokens: usage.cached_content_token_count,
            reasoning_tokens: usage.thoughts_token_count,
            latency_ms,
            source: source.to_string(),
            response_id: None,
            conversation_id: None,
            root_conversation_id: None,
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        }
    }

    pub fn from_gemini(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("gemini", "proxy", model, usage, latency_ms)
    }

    pub fn from_codex(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("openai-codex", "proxy", model, usage, latency_ms)
    }

    pub fn from_ollama(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("ollama", "proxy", model, usage, latency_ms)
    }

    pub fn from_ollama_local(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("ollama-local", "proxy", model, usage, latency_ms)
    }

    pub fn from_openrouter(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("openrouter", "proxy", model, usage, latency_ms)
    }

    pub fn from_opencode_go(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("opencode-go", "proxy", model, usage, latency_ms)
    }

    pub fn from_custom_openai(
        endpoint_id: &str,
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts(
            &format!("custom:{endpoint_id}"),
            "proxy",
            model,
            usage,
            latency_ms,
        )
    }

    pub fn from_antigravity_builtin(
        model: impl Into<String>,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) -> Self {
        Self::from_parts("antigravity", "builtin", model, usage, latency_ms)
    }

    pub fn with_response_id(mut self, response_id: Option<String>) -> Self {
        self.response_id = response_id.as_deref().and_then(sanitize_response_id);
        self
    }

    pub fn with_conversation_id(mut self, conversation_id: Option<String>) -> Self {
        self.conversation_id = conversation_id
            .as_deref()
            .and_then(sanitize_conversation_id);
        self
    }

    pub fn with_project(mut self, project: Option<String>) -> Self {
        self.project = project.as_deref().and_then(canonicalize_project_path);
        self
    }

    pub fn with_cache_write_tokens(mut self, cache_write_tokens: u64) -> Self {
        self.cache_write_tokens = cache_write_tokens;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UsageRange {
    #[serde(rename = "1d")]
    Today,
    #[default]
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
}

pub(crate) fn local_midnight_to_utc<Tz: TimeZone>(
    tz: &Tz,
    date: chrono::NaiveDate,
) -> DateTime<Utc> {
    let naive = date.and_hms_opt(0, 0, 0).expect("00:00:00 is always valid");
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(earliest, _) => earliest.with_timezone(&Utc),
        LocalResult::None => {
            for mins in 1..=180u32 {
                if let Some(candidate) = date.and_hms_opt(mins / 60, mins % 60, 0) {
                    match tz.from_local_datetime(&candidate) {
                        LocalResult::Single(dt) => return dt.with_timezone(&Utc),
                        LocalResult::Ambiguous(earliest, _) => return earliest.with_timezone(&Utc),
                        LocalResult::None => continue,
                    }
                }
            }
            naive.and_utc()
        }
    }
}

impl UsageRange {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Today => "1d",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
        }
    }

    pub fn start_date_at<Tz: TimeZone>(self, now: DateTime<Tz>) -> chrono::NaiveDate {
        let today = now.date_naive();
        match self {
            Self::Today => today,
            Self::Days7 => today - Duration::days(6),
            Self::Days30 => today - Duration::days(29),
        }
    }

    pub fn since_utc_at<Tz: TimeZone>(self, now: DateTime<Tz>) -> String {
        let start_date = self.start_date_at(now.clone());
        local_midnight_to_utc(&now.timezone(), start_date)
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBucket {
    pub label: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBreakdownRow {
    pub key: String,
    pub provider: String,
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_display_name: Option<String>,
    pub model_count: Option<u64>,
    pub requests: u64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub avg_latency_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageProjectModelRow {
    pub project: String,
    pub provider: String,
    pub source: String,
    pub model: String,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub range: UsageRange,
    pub since_utc: String,
    pub totals: UsageBucket,
    pub buckets: Vec<UsageBucket>,
    pub by_model: Vec<UsageBreakdownRow>,
    pub by_provider: Vec<UsageBreakdownRow>,
    #[serde(default)]
    pub by_project: Vec<UsageBreakdownRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_project_models: Vec<UsageProjectModelRow>,
}

impl UsageSummary {
    pub fn empty(range: UsageRange) -> Self {
        Self::empty_at(range, Local::now())
    }

    pub fn empty_at<Tz: TimeZone>(range: UsageRange, now: DateTime<Tz>) -> Self {
        Self {
            range,
            since_utc: range.since_utc_at(now),
            totals: UsageBucket::default(),
            buckets: Vec::new(),
            by_model: Vec::new(),
            by_provider: Vec::new(),
            by_project: Vec::new(),
            by_project_models: Vec::new(),
        }
    }
}

pub trait UsageSink: Send + Sync {
    fn record(&self, event: UsageEvent);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopUsageSink;

impl UsageSink for NoopUsageSink {
    fn record(&self, _event: UsageEvent) {}
}

#[cfg(test)]
mod tests;
