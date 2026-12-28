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

/// Normalizes a model identifier for usage storage/read/stats according to its `provider`:
/// - For `"opencode-go"`, strips `gemini-api://`/`companion/`/`models/` wrappers, decodes canonical
///   `ocgo--<escaped>[~e<effort>]` slugs, and strips legacy `ocgo-` prefixes (+ picker effort
///   suffixes only when `ocgo-` prefixed), while preserving bare upstream IDs like `"qwen4-max"`.
/// - For all other providers, delegates to [`canonicalize_usage_model_or_display`].
pub fn canonicalize_usage_model_for_provider(provider: &str, raw: &str) -> String {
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
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::CoreError;

    #[test]
    fn parses_gemini_usage_metadata_with_cached_and_thoughts() {
        let payload = br#"{
            "candidates": [{"content": {"parts": [{"text": "hello"}]}}],
            "usageMetadata": {
                "promptTokenCount": 1200,
                "candidatesTokenCount": 350,
                "cachedContentTokenCount": 900,
                "thoughtsTokenCount": 120,
                "totalTokenCount": 1670,
                "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 1200}],
                "serviceTier": "STANDARD"
            }
        }"#;

        let parsed = GeminiUsageMetadata::parse_from_json(payload).expect("parsed usageMetadata");
        assert_eq!(parsed.prompt_token_count, 1200);
        assert_eq!(parsed.candidates_token_count, 350);
        assert_eq!(parsed.cached_content_token_count, 900);
        assert_eq!(parsed.thoughts_token_count, 120);
    }

    #[test]
    fn parses_usage_from_array_handles_missing_and_null_fields() {
        let array_payload = br#"[
            {"candidates": [{"content": {"parts": [{"text": "part1"}]}}], "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 10}},
            {"candidates": [{"content": {"parts": [{"text": "part2"}]}}], "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 42, "cachedContentTokenCount": null, "thoughtsTokenCount": null}}
        ]"#;
        let parsed = GeminiUsageMetadata::parse_from_json(array_payload).expect("array usage");
        assert_eq!(parsed.prompt_token_count, 100);
        assert_eq!(parsed.candidates_token_count, 42);
        assert_eq!(parsed.cached_content_token_count, 0);
        assert_eq!(parsed.thoughts_token_count, 0);

        let partial = br#"{"usageMetadata": {"promptTokenCount": 50}}"#;
        let parsed_partial = GeminiUsageMetadata::parse_from_json(partial).expect("partial usage");
        assert_eq!(parsed_partial.prompt_token_count, 50);
        assert_eq!(parsed_partial.candidates_token_count, 0);

        assert_eq!(
            GeminiUsageMetadata::parse_from_json(br#"{"error": {"code": 400, "message": "bad"}}"#),
            None
        );
        assert_eq!(
            GeminiUsageMetadata::parse_from_json(br#"{"candidates": []}"#),
            None
        );
        assert_eq!(
            GeminiUsageMetadata::parse_from_json(br#"{"usageMetadata": null}"#),
            None
        );
        assert_eq!(GeminiUsageMetadata::parse_from_json(b"not-json"), None);
    }

    #[test]
    fn noop_sink_accepts_events() {
        let sink: Box<dyn UsageSink> = Box::new(NoopUsageSink);
        let usage = GeminiUsageMetadata {
            prompt_token_count: 10,
            candidates_token_count: 5,
            cached_content_token_count: 2,
            thoughts_token_count: 1,
        };
        let event = UsageEvent::from_gemini("gemini-4-hydrogen", &usage, 123)
            .with_response_id(Some("  resp-abc_123  ".to_string()))
            .with_conversation_id(Some("conv_123456".to_string()))
            .with_cache_write_tokens(42);
        assert!(event.request_id.starts_with("proxy:"));
        assert_eq!(event.provider, "gemini");
        assert_eq!(event.source, "proxy");
        assert_eq!(event.telemetry_source, TelemetrySource::Proxy);
        assert_eq!(event.response_id.as_deref(), Some("resp-abc_123"));
        assert_eq!(event.conversation_id.as_deref(), Some("conv_123456"));
        assert_eq!(event.cache_write_tokens, 42);
        assert_eq!(event.ttft_ms, None);
        assert_eq!(event.cascade_step_index, None);
        assert_eq!(event.input_tokens, 10);
        assert_eq!(event.output_tokens, 5);
        assert_eq!(event.cached_tokens, 2);
        assert_eq!(event.reasoning_tokens, 1);
        assert_eq!(event.latency_ms, 123);
        let builtin = UsageEvent::from_antigravity_builtin("gemini-3.8-pro", &usage, 456);
        assert!(builtin.request_id.starts_with("proxy:"));
        assert_eq!(builtin.provider, "antigravity");
        assert_eq!(builtin.source, "builtin");
        assert_eq!(builtin.telemetry_source, TelemetrySource::Proxy);
        assert_eq!(builtin.model, "gemini-3.8-pro");
        assert_eq!(builtin.input_tokens, 10);
        assert_eq!(builtin.output_tokens, 5);
        assert_eq!(builtin.cached_tokens, 2);
        assert_eq!(builtin.reasoning_tokens, 1);
        assert_eq!(builtin.latency_ms, 456);
        let codex = UsageEvent::from_codex("gpt-6.2-sol", &usage, 789);
        assert_eq!(codex.provider, "openai-codex");
        assert_eq!(codex.source, "proxy");
        assert_eq!(codex.model, "gpt-6.2-sol");
        assert_eq!(codex.input_tokens, 10);
        assert_eq!(codex.output_tokens, 5);
        assert_eq!(codex.cached_tokens, 2);
        assert_eq!(codex.reasoning_tokens, 1);
        assert_eq!(codex.latency_ms, 789);
        let ollama = UsageEvent::from_ollama("gemma4:31b", &usage, 321);
        assert!(ollama.request_id.starts_with("proxy:"));
        assert_eq!(ollama.provider, "ollama");
        assert_eq!(ollama.source, "proxy");
        assert_eq!(ollama.telemetry_source, TelemetrySource::Proxy);
        assert_eq!(ollama.model, "gemma4:31b");
        assert_eq!(ollama.input_tokens, 10);
        assert_eq!(ollama.output_tokens, 5);
        assert_eq!(ollama.cached_tokens, 2);
        assert_eq!(ollama.reasoning_tokens, 1);
        assert_eq!(ollama.latency_ms, 321);
        sink.record(event);
        sink.record(codex);
        sink.record(ollama);
        sink.record(builtin);
    }

    #[test]
    fn sanitization_helpers_and_response_id_extraction_enforce_bounds() {
        assert_eq!(
            normalize_utc_timestamp("2026-05-15T10:30:45.987654-07:00"),
            Some("2026-05-15T17:30:45Z".to_string())
        );
        assert_eq!(
            normalize_utc_timestamp(" 2026-05-15T00:00:00+00:00 "),
            Some("2026-05-15T00:00:00Z".to_string())
        );
        assert_eq!(normalize_utc_timestamp("0000-01-01T00:00:00+05:00"), None);
        assert_eq!(normalize_utc_timestamp("not-a-timestamp"), None);

        assert_eq!(
            sanitize_response_id("  G4EIa_test-123  "),
            Some("G4EIa_test-123".to_string())
        );
        assert_eq!(sanitize_response_id("   "), None);
        assert_eq!(sanitize_response_id("has space"), None);
        assert_eq!(sanitize_response_id("bad\nctrl"), None);
        assert_eq!(sanitize_response_id("café"), None);
        assert_eq!(
            sanitize_response_id(&"a".repeat(MAX_RESPONSE_ID_LEN)),
            Some("a".repeat(MAX_RESPONSE_ID_LEN))
        );
        assert_eq!(
            sanitize_response_id(&"a".repeat(MAX_RESPONSE_ID_LEN + 1)),
            None
        );

        assert_eq!(
            sanitize_conversation_id("a1262862-1234_abcd"),
            Some("a1262862-1234_abcd".to_string())
        );
        assert_eq!(sanitize_conversation_id("short"), None);
        assert_eq!(sanitize_conversation_id("../etc/passwd"), None);
        assert_eq!(
            sanitize_conversation_id(&"c".repeat(MAX_CONVERSATION_ID_LEN + 1)),
            None
        );

        assert_eq!(
            sanitize_model_display_name("  Gemini\x00 3.8\t Pro \n "),
            Some("Gemini 3.8 Pro".to_string())
        );
        assert_eq!(sanitize_model_display_name("\x00\x07  "), None);
        let long_name = "M".repeat(MAX_MODEL_DISPLAY_NAME_LEN + 20);
        assert_eq!(
            sanitize_model_display_name(&long_name).map(|s| s.len()),
            Some(MAX_MODEL_DISPLAY_NAME_LEN)
        );

        for (variant, wire) in [
            (TelemetrySource::Proxy, "proxy"),
            (TelemetrySource::Ls, "ls"),
            (TelemetrySource::Reconciled, "reconciled"),
        ] {
            assert_eq!(variant.as_str(), wire);
            assert_eq!(variant.to_string(), wire);
            assert_eq!(TelemetrySource::parse(wire), Some(variant));
            let json = serde_json::to_string(&variant).expect("serialize");
            assert_eq!(json, format!("\"{wire}\""));
            assert_eq!(
                serde_json::from_str::<TelemetrySource>(&json).expect("deserialize"),
                variant
            );
        }
        assert_eq!(TelemetrySource::parse("unknown"), None);

        // Top-level responseId + usageMetadata
        let (usage, rid) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
            br#"{"responseId":"G4EIa123","usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":3}}"#,
        );
        assert_eq!(usage.map(|u| u.prompt_token_count), Some(12));
        assert_eq!(rid.as_deref(), Some("G4EIa123"));

        // Wrapped CloudCode response.responseId without usageMetadata
        let (usage2, rid2) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
            br#"{"response":{"responseId":"AJ8Ia456","candidates":[]}}"#,
        );
        assert_eq!(usage2, None);
        assert_eq!(rid2.as_deref(), Some("AJ8Ia456"));

        // Array payload picks last valid responseId and usageMetadata
        let (usage3, rid3) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
            br#"[{"responseId":"first_id"},{"response":{"responseId":"  ","usageMetadata":{"promptTokenCount":9}}}]"#,
        );
        assert_eq!(usage3.map(|u| u.prompt_token_count), Some(9));
        assert_eq!(rid3.as_deref(), Some("first_id"));
    }

    #[test]
    fn parses_wrapped_cloudcode_usage_metadata_envelopes() {
        let wrapped = br#"{
            "response": {
                "candidates": [{"content": {"parts": [{"text": "ok"}]}}],
                "usageMetadata": {
                    "promptTokenCount": 2000,
                    "candidatesTokenCount": 400,
                    "cachedContentTokenCount": 1500,
                    "thoughtsTokenCount": 90
                }
            }
        }"#;
        let parsed = GeminiUsageMetadata::parse_from_json(wrapped).expect("wrapped usageMetadata");
        assert_eq!(parsed.prompt_token_count, 2000);
        assert_eq!(parsed.candidates_token_count, 400);
        assert_eq!(parsed.cached_content_token_count, 1500);
        assert_eq!(parsed.thoughts_token_count, 90);

        let wrapped_array = br#"[
            {"response": {"candidates": []}},
            {"response": {"usageMetadata": {"promptTokenCount": 300, "candidatesTokenCount": 50}}}
        ]"#;
        let parsed_arr =
            GeminiUsageMetadata::parse_from_json(wrapped_array).expect("wrapped array usage");
        assert_eq!(parsed_arr.prompt_token_count, 300);
        assert_eq!(parsed_arr.candidates_token_count, 50);

        // Top-level null falls through to wrapped response.usageMetadata
        let fallthrough = br#"{
            "usageMetadata": null,
            "response": {"usageMetadata": {"promptTokenCount": 77, "candidatesTokenCount": 11}}
        }"#;
        let parsed_ft =
            GeminiUsageMetadata::parse_from_json(fallthrough).expect("fallthrough usage");
        assert_eq!(parsed_ft.prompt_token_count, 77);
        assert_eq!(parsed_ft.candidates_token_count, 11);

        // Wrapped null returns None
        assert_eq!(
            GeminiUsageMetadata::parse_from_json(br#"{"response": {"usageMetadata": null}}"#),
            None
        );
    }

    #[test]
    fn usage_range_serde_and_since_utc_math() {
        for (variant, expected) in [
            (UsageRange::Today, "\"1d\""),
            (UsageRange::Days7, "\"7d\""),
            (UsageRange::Days30, "\"30d\""),
        ] {
            let json = serde_json::to_string(&variant).expect("serialize range");
            assert_eq!(json, expected);
            let parsed: UsageRange = serde_json::from_str(&json).expect("deserialize range");
            assert_eq!(parsed, variant);
        }
        assert!(serde_json::from_str::<UsageRange>("\"90d\"").is_err());

        let now = DateTime::parse_from_rfc3339("2026-05-15T14:32:10Z")
            .expect("rfc3339")
            .with_timezone(&Utc);
        assert_eq!(UsageRange::Today.since_utc_at(now), "2026-05-15T00:00:00Z");
        assert_eq!(UsageRange::Days7.since_utc_at(now), "2026-05-09T00:00:00Z");
        assert_eq!(UsageRange::Days30.since_utc_at(now), "2026-04-16T00:00:00Z");

        let empty = UsageSummary::empty_at(UsageRange::Days7, now);
        assert_eq!(empty.range, UsageRange::Days7);
        assert_eq!(empty.since_utc, "2026-05-09T00:00:00Z");
        assert_eq!(empty.totals, UsageBucket::default());
        assert!(empty.buckets.is_empty());
        assert!(empty.by_model.is_empty());
        assert!(empty.by_provider.is_empty());

        // PST (-08:00) on 2026-12-13T18:11:13-08:00 (2026-12-14T02:11:13Z)
        let pst_now = DateTime::parse_from_rfc3339("2026-12-13T18:11:13-08:00").expect("pst");
        assert_eq!(
            UsageRange::Today.start_date_at(pst_now),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
        );
        assert_eq!(
            UsageRange::Today.since_utc_at(pst_now),
            "2026-12-13T08:00:00Z"
        );
        assert_eq!(
            UsageRange::Days7.since_utc_at(pst_now),
            "2026-12-07T08:00:00Z"
        );

        // +08:00 and +05:30 offsets
        let plus8_now = DateTime::parse_from_rfc3339("2026-12-14T02:11:13+08:00").expect("+08:00");
        assert_eq!(
            UsageRange::Today.since_utc_at(plus8_now),
            "2026-12-13T16:00:00Z"
        );
        let ist_now = DateTime::parse_from_rfc3339("2026-12-13T23:50:00+05:30").expect("+05:30");
        assert_eq!(
            UsageRange::Today.since_utc_at(ist_now),
            "2026-12-12T18:30:00Z"
        );
        assert!(empty.by_project.is_empty());
        assert!(empty.by_project_models.is_empty());
    }

    #[test]
    fn sanitize_project_path_normalizes_uris_separators_and_enforces_s6_bounds() {
        assert_eq!(
            sanitize_project_path("file:///workspace/acme-web/"),
            Some("/workspace/acme-web".to_string())
        );
        assert_eq!(
            sanitize_project_path("FILE://localhost/workspace/acme%20web///"),
            Some("/workspace/acme web".to_string())
        );
        assert_eq!(
            sanitize_project_path("file:///C:/workspace/acme-api/"),
            Some("C:/workspace/acme-api".to_string())
        );
        assert_eq!(
            sanitize_project_path("file:///C%3A/workspace/acme-api"),
            Some("C:/workspace/acme-api".to_string())
        );
        assert_eq!(
            sanitize_project_path(r"C:\workspace\acme-web\"),
            Some("C:/workspace/acme-web".to_string())
        );
        assert_eq!(sanitize_project_path(r"C:\"), Some("C:/".to_string()));
        assert_eq!(sanitize_project_path("/"), Some("/".to_string()));
        assert_eq!(sanitize_project_path("///"), Some("/".to_string()));
        assert_eq!(
            sanitize_project_path("  /workspace/acme\x00-web\r\n "),
            Some("/workspace/acme-web".to_string())
        );
        assert_eq!(sanitize_project_path(""), None);
        assert_eq!(sanitize_project_path("   \x00\n "), None);
        assert_eq!(sanitize_project_path("file://"), None);
        assert_eq!(sanitize_project_path("/workspace/../etc/passwd"), None);
        assert_eq!(sanitize_project_path("file:///workspace/%2e%2e/etc"), None);
        assert_eq!(sanitize_project_path(r"C:\workspace\..\secret"), None);
        assert_eq!(sanitize_project_path(".."), None);
        // Invalid UTF-8 percent-encoding fails closed.
        assert_eq!(sanitize_project_path("file:///workspace/%FF%FE"), None);
        // Length cap at MAX_PROJECT_PATH_LEN chars.
        let long_path = format!("/workspace/{}", "a".repeat(MAX_PROJECT_PATH_LEN + 40));
        let sanitized = sanitize_project_path(&long_path).expect("capped path");
        assert_eq!(sanitized.chars().count(), MAX_PROJECT_PATH_LEN);

        // UsageEvent::with_project builder sanitizes and rejects invalid paths.
        let usage = GeminiUsageMetadata::default();
        let ev = UsageEvent::from_gemini("gemini-4-carbon", &usage, 10)
            .with_project(Some("file:///workspace/acme-web/".to_string()));
        assert_eq!(ev.project.as_deref(), Some("/workspace/acme-web"));
        let ev_bad = UsageEvent::from_gemini("gemini-4-carbon", &usage, 10)
            .with_project(Some("/workspace/../escape".to_string()));
        assert_eq!(ev_bad.project, None);
    }

    #[test]
    fn canonicalize_project_path_resolves_live_worktrees_and_enforces_s6() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let main_repo = tmp.path().join("acme-web");
        std::fs::create_dir_all(main_repo.join(".git").join("worktrees")).expect("main .git dir");
        let main_repo_norm = sanitize_project_path(&main_repo.to_string_lossy()).expect("main");

        // 1. Main checkout (.git is a directory) -> unchanged.
        assert_eq!(
            canonicalize_project_path(&main_repo.to_string_lossy()),
            Some(main_repo_norm.clone())
        );

        // 2. Live named agy worktree -> resolves to main repo root.
        let named_wt = tmp
            .path()
            .join(".gemini")
            .join("antigravity")
            .join("worktrees")
            .join("acme-web")
            .join("feat-x");
        std::fs::create_dir_all(&named_wt).expect("named wt dir");
        std::fs::write(
            named_wt.join(".git"),
            format!("gitdir: {main_repo_norm}/.git/worktrees/feat-x\n"),
        )
        .expect("named wt .git");
        assert_eq!(
            canonicalize_project_path(&named_wt.to_string_lossy()),
            Some(main_repo_norm.clone())
        );

        // 3. Live UUID swarm worktree -> resolves to main repo root.
        let uuid_wt = tmp
            .path()
            .join(".gemini")
            .join("antigravity")
            .join("worktrees")
            .join("123e4567-e89b-12d3-a456-426614174000")
            .join("worker-1");
        std::fs::create_dir_all(&uuid_wt).expect("uuid wt dir");
        std::fs::write(
            uuid_wt.join(".git"),
            format!("gitdir: {main_repo_norm}/.git/worktrees/worker-1\n"),
        )
        .expect("uuid wt .git");
        assert_eq!(
            canonicalize_project_path(&uuid_wt.to_string_lossy()),
            Some(main_repo_norm.clone())
        );

        // 4. Standard `git worktree add` outside `.gemini/antigravity/worktrees/` (with relative gitdir).
        let std_wt = tmp.path().join("wt-outside").join("branch-a");
        std::fs::create_dir_all(&std_wt).expect("std wt dir");
        std::fs::write(
            std_wt.join(".git"),
            "gitdir: ../../acme-web/.git/worktrees/branch-a\n",
        )
        .expect("std wt .git");
        assert_eq!(
            canonicalize_project_path(&std_wt.to_string_lossy()),
            Some(main_repo_norm.clone())
        );

        // 5. Symlink `.git` file is rejected (S6) -> returns sanitized worktree path unchanged.
        #[cfg(unix)]
        {
            let sym_wt = tmp.path().join("sym-wt");
            std::fs::create_dir_all(&sym_wt).expect("sym wt dir");
            let real_pointer = tmp.path().join("real-git-pointer");
            std::fs::write(
                &real_pointer,
                format!("gitdir: {main_repo_norm}/.git/worktrees/sym\n"),
            )
            .expect("real pointer");
            std::os::unix::fs::symlink(&real_pointer, sym_wt.join(".git")).expect("symlink .git");
            let sym_wt_norm = sanitize_project_path(&sym_wt.to_string_lossy()).expect("sym norm");
            assert_eq!(
                canonicalize_project_path(&sym_wt.to_string_lossy()),
                Some(sym_wt_norm)
            );
        }

        // 6. Non-existent / deleted worktree -> returns sanitized path unchanged.
        let deleted_wt = "/home/dev/.gemini/antigravity/worktrees/acme-web/deleted-branch";
        assert_eq!(
            canonicalize_project_path(deleted_wt),
            Some(deleted_wt.to_string())
        );

        // 7. Helper predicates for agy worktree paths and fallback project name.
        assert!(is_agy_worktree_path(deleted_wt));
        assert!(is_agy_worktree_path(
            "/home/dev/.gemini/antigravity/worktrees/acme-web/feat-x/subdir"
        ));
        assert!(is_agy_worktree_path(
            r"C:\Users\dev\.gemini\antigravity\worktrees\acme-web\feat-x"
        ));
        assert!(!is_agy_worktree_path("/home/dev/acme-web"));
        assert!(!is_agy_worktree_path(
            "/home/dev/.gemini/antigravity/worktrees/only-one-seg"
        ));

        assert_eq!(
            fallback_agy_worktree_project_name(deleted_wt),
            Some("acme-web".to_string())
        );
        assert_eq!(
            fallback_agy_worktree_project_name(
                "/home/dev/.gemini/antigravity/worktrees/123e4567-e89b-12d3-a456-426614174000/worker-1"
            ),
            None
        );
        assert_eq!(
            fallback_agy_worktree_project_name("/home/dev/acme-web"),
            None
        );
    }

    #[test]
    fn agy_project_key_formatting_and_path_preservation() {
        assert_eq!(
            format_agy_project_key("  proj-acme_web.1  "),
            Some("agy:proj-acme_web.1".to_string())
        );
        assert_eq!(
            format_agy_project_key("default-cli-project"),
            Some("agy:default-cli-project".to_string())
        );
        assert_eq!(format_agy_project_key(""), None);
        assert_eq!(format_agy_project_key("   "), None);
        assert_eq!(format_agy_project_key(".."), None);
        assert_eq!(format_agy_project_key("foo..bar"), None);
        assert_eq!(format_agy_project_key("foo/bar"), None);
        assert_eq!(format_agy_project_key("foo bar"), None);
        assert_eq!(format_agy_project_key("foo\0bar"), None);
        assert_eq!(format_agy_project_key("foo\nbar"), None);
        assert_eq!(format_agy_project_key(&"a".repeat(129)), None);
        assert_eq!(
            format_agy_project_key(&"a".repeat(128)),
            Some(format!("agy:{}", "a".repeat(128)))
        );

        assert!(is_agy_project_key("agy:proj-acme-web"));
        assert!(!is_agy_project_key("agy:"));
        assert!(!is_agy_project_key("agy:../escape"));
        assert!(!is_agy_project_key("/workspace/acme-web"));

        // sanitize_project_path and canonicalize_project_path preserve valid agy: keys verbatim
        // and reject malformed agy: keys.
        assert_eq!(
            sanitize_project_path("  agy:proj-acme-web  "),
            Some("agy:proj-acme-web".to_string())
        );
        assert_eq!(
            canonicalize_project_path("agy:proj-acme-web"),
            Some("agy:proj-acme-web".to_string())
        );
        assert_eq!(sanitize_project_path("agy:../bad"), None);
        assert_eq!(canonicalize_project_path("agy:"), None);
    }

    #[test]
    fn usage_database_error_display_is_unconditional() {
        let db_err = CoreError::UsageDatabase {
            path: PathBuf::from("/tmp/usage.db"),
            reason: "boom".to_string(),
        };
        assert_eq!(
            db_err.to_string(),
            "usage database error at '/tmp/usage.db': boom"
        );
    }

    #[test]
    fn usage_event_constructors_canonicalize_model_ids() {
        let usage = GeminiUsageMetadata::default();
        assert_eq!(
            UsageEvent::from_antigravity_builtin("gemini-helium-tiered-high", &usage, 10).model,
            "gemini-helium"
        );
        assert_eq!(
            UsageEvent::from_gemini("companion/gemini-helium-xhigh", &usage, 10).model,
            "gemini-helium"
        );
        assert_eq!(
            UsageEvent::from_antigravity_builtin("gemini-4-hydrogen-tiered-high", &usage, 10).model,
            "gemini-4-hydrogen"
        );
        assert_eq!(
            UsageEvent::from_gemini("models/gemini-4-neon-medium", &usage, 10).model,
            "gemini-4-neon"
        );
        assert_eq!(
            UsageEvent::from_codex("companion/gpt-6.2-sol-xhigh", &usage, 10).model,
            "gpt-6.2-sol"
        );
        assert_eq!(
            UsageEvent::from_ollama("gemma4:31b-on", &usage, 10).model,
            "gemma4:31b"
        );
        assert_eq!(
            UsageEvent::from_ollama("qwen3-max", &usage, 10).model,
            "qwen3-max"
        );
        let or_ev = UsageEvent::from_openrouter(
            "or--anthropic~sclaude-sonnet-4.6~ehigh",
            &GeminiUsageMetadata {
                prompt_token_count: 100,
                candidates_token_count: 50,
                cached_content_token_count: 25,
                thoughts_token_count: 10,
            },
            42,
        );
        assert_eq!(or_ev.provider, "openrouter");
        assert_eq!(or_ev.source, "proxy");
        assert_eq!(or_ev.model, "anthropic/claude-sonnet-4.6");
        assert_eq!(or_ev.input_tokens, 100);
        assert_eq!(or_ev.output_tokens, 50);
        assert_eq!(or_ev.cached_tokens, 25);
        assert_eq!(or_ev.reasoning_tokens, 10);
        assert_eq!(or_ev.latency_ms, 42);
        assert_eq!(
            UsageEvent::from_openrouter("openai/o3-mini-high", &usage, 10).model,
            "openai/o3-mini-high"
        );
        assert_eq!(USAGE_DB_SCHEMA_VERSION, 4);
        assert_eq!(
            UsageEvent::from_antigravity_builtin("Gemini 5 Nova (High)", &usage, 10).model,
            "Gemini 5 Nova (High)"
        );
        assert_eq!(
            UsageEvent::from_antigravity_builtin("  Gemini 5 Nova (High)\n\x00 ", &usage, 10).model,
            "Gemini 5 Nova (High)"
        );
        assert_eq!(
            UsageEvent::from_antigravity_builtin("\x07 \x08", &usage, 10).model,
            "unknown"
        );

        // OpenCode Go bare IDs preserve `-max`/`-high`/`-low` while canonical/legacy prefixes strip cleanly.
        assert_eq!(
            UsageEvent::from_opencode_go("ocgo--deepseek-v4.1-flash~emax", &usage, 10).model,
            "deepseek-v4.1-flash"
        );
        assert_eq!(
            UsageEvent::from_opencode_go("qwen4-max", &usage, 10).model,
            "qwen4-max"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider(
                "opencode-go",
                "gemini-api://ocgo--qwen4-max~ehigh"
            ),
            "qwen4-max"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider(
                "opencode-go",
                "companion/ocgo-deepseek-v4.1-flash-max"
            ),
            "deepseek-v4.1-flash"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("opencode-go", "ocgo-glm-5.4"),
            "glm-5.4"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("opencode-go", "ocgo-qwen4-max"),
            "qwen4-max"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("opencode-go", "custom-model-high"),
            "custom-model-high"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("opencode-go", "OCGO--glm-5.4"),
            "OCGO--glm-5.4"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("opencode-go", "ocgo--bad~ebogus"),
            "ocgo--bad~ebogus"
        );
        assert_eq!(
            canonicalize_usage_model_for_provider("gemini", "models/gemini-4-neon-medium"),
            "gemini-4-neon"
        );
    }
}
