use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::CoreError;
use crate::fs_safe::{
    self, AtomicWriteOptions, OpenRegularMode, ParentDirPolicy, TargetFilePolicy,
    open_verified_regular_file_0600,
};

use super::redact::{redact_json_value, redact_secret_patterns};
use super::{
    CapturedBodyFormat, CapturedHttpBody, CleanupStats, DEBUG_FILE_PREFIX, DEBUG_METADATA_DIR_NAME,
    DEBUG_UNATTRIBUTED_SESSION_DIR, DebugCaptureRecord,
};

const STALE_TEMP_MIN_TTL_SECS: u64 = 3600;
const MAX_PROVIDER_SLUG_LEN: usize = 48;
const MAX_MODEL_SLUG_LEN: usize = 48;
const MAX_SESSION_SLUG_LEN: usize = 96;

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes arbitrary bytes into standard RFC 4648 base64 with `=` padding.
pub fn encode_base64(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < input.len() {
        let b0 = input[i];
        let has_b1 = i + 1 < input.len();
        let has_b2 = i + 2 < input.len();
        let b1 = if has_b1 { input[i + 1] } else { 0 };
        let b2 = if has_b2 { input[i + 2] } else { 0 };

        let triple = ((u32::from(b0)) << 16) | ((u32::from(b1)) << 8) | u32::from(b2);
        out.push(BASE64_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(BASE64_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if has_b1 {
            BASE64_ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if has_b2 {
            BASE64_ALPHABET[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}

fn clamp_capture_slice(bytes: &[u8], truncated: bool, total_bytes: u64) -> (&[u8], bool, u64) {
    let total = total_bytes.max(bytes.len() as u64);
    (bytes, truncated, total)
}

fn is_text_or_incomplete_trailing_utf8(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none(),
    }
}

fn text_body_from_slice(slice: &[u8], truncated: bool, total_bytes: u64) -> CapturedHttpBody {
    let text = String::from_utf8_lossy(slice);
    CapturedHttpBody {
        format: CapturedBodyFormat::Text,
        truncated,
        total_bytes,
        json: None,
        events: None,
        text: Some(redact_secret_patterns(&text)),
        base64: None,
        omitted_reason: None,
    }
}

fn binary_body_from_slice(slice: &[u8], truncated: bool, total_bytes: u64) -> CapturedHttpBody {
    CapturedHttpBody {
        format: CapturedBodyFormat::BinaryBase64,
        truncated,
        total_bytes,
        json: None,
        events: None,
        text: None,
        base64: Some(encode_base64(slice)),
        omitted_reason: None,
    }
}

fn is_text_content_type(ct: &str) -> bool {
    ct.starts_with("text/")
        || ct == "application/json"
        || ct.ends_with("+json")
        || ct == "application/x-ndjson"
        || ct == "application/ndjson"
        || ct == "application/x-www-form-urlencoded"
        || ct == "application/xml"
        || ct.ends_with("+xml")
}

impl CapturedHttpBody {
    pub fn omitted(reason: impl Into<String>, total_bytes: u64) -> Self {
        Self {
            format: CapturedBodyFormat::Omitted,
            truncated: false,
            total_bytes,
            json: None,
            events: None,
            text: None,
            base64: None,
            omitted_reason: Some(redact_secret_patterns(&reason.into())),
        }
    }

    pub fn from_bytes(
        bytes: &[u8],
        content_type: Option<&str>,
        total_bytes: u64,
        truncated: bool,
    ) -> Self {
        let (slice, truncated, total_bytes) = clamp_capture_slice(bytes, truncated, total_bytes);
        if slice.is_empty() && !truncated {
            return Self {
                format: CapturedBodyFormat::Text,
                truncated: false,
                total_bytes: 0,
                json: None,
                events: None,
                text: Some(String::new()),
                base64: None,
                omitted_reason: None,
            };
        }

        let ct = content_type
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        if ct == "text/event-stream" {
            return Self::from_sse_bytes(slice, total_bytes, truncated);
        }
        if ct == "application/x-ndjson" || ct == "application/ndjson" {
            return Self::from_ndjson_bytes(slice, total_bytes, truncated);
        }
        if ct == "application/json" || ct.ends_with("+json") {
            return Self::from_json_bytes(slice, total_bytes, truncated);
        }

        if truncated {
            if is_text_content_type(&ct) || is_text_or_incomplete_trailing_utf8(slice) {
                return text_body_from_slice(slice, true, total_bytes);
            }
            return binary_body_from_slice(slice, true, total_bytes);
        }

        if let Ok(text) = std::str::from_utf8(slice) {
            let trimmed = text.trim();
            if ct.is_empty()
                && (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(mut val) = serde_json::from_str::<serde_json::Value>(trimmed)
            {
                redact_json_value(&mut val);
                return Self {
                    format: CapturedBodyFormat::Json,
                    truncated: false,
                    total_bytes,
                    json: Some(val),
                    events: None,
                    text: None,
                    base64: None,
                    omitted_reason: None,
                };
            }
            return Self {
                format: CapturedBodyFormat::Text,
                truncated: false,
                total_bytes,
                json: None,
                events: None,
                text: Some(redact_secret_patterns(text)),
                base64: None,
                omitted_reason: None,
            };
        }

        binary_body_from_slice(slice, false, total_bytes)
    }

    pub fn from_json_bytes(bytes: &[u8], total_bytes: u64, truncated: bool) -> Self {
        let (slice, truncated, total_bytes) = clamp_capture_slice(bytes, truncated, total_bytes);
        if !truncated && let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(slice) {
            redact_json_value(&mut val);
            return Self {
                format: CapturedBodyFormat::Json,
                truncated: false,
                total_bytes,
                json: Some(val),
                events: None,
                text: None,
                base64: None,
                omitted_reason: None,
            };
        }
        if (truncated && is_text_or_incomplete_trailing_utf8(slice))
            || std::str::from_utf8(slice).is_ok()
        {
            text_body_from_slice(slice, truncated, total_bytes)
        } else {
            binary_body_from_slice(slice, truncated, total_bytes)
        }
    }

    pub fn from_sse_bytes(bytes: &[u8], total_bytes: u64, truncated: bool) -> Self {
        let (slice, truncated, total_bytes) = clamp_capture_slice(bytes, truncated, total_bytes);
        if truncated {
            if is_text_or_incomplete_trailing_utf8(slice) {
                return text_body_from_slice(slice, true, total_bytes);
            }
            return binary_body_from_slice(slice, true, total_bytes);
        }

        let Ok(raw_text) = std::str::from_utf8(slice) else {
            return binary_body_from_slice(slice, false, total_bytes);
        };

        let normalized = raw_text.replace("\r\n", "\n");
        let mut events = Vec::new();
        for block in normalized.split("\n\n") {
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("data:") {
                    let payload = rest.strip_prefix(' ').unwrap_or(rest);
                    data_lines.push(payload);
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let joined = data_lines.join("\n");
            if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&joined) {
                redact_json_value(&mut val);
                events.push(val);
            } else {
                events.push(serde_json::Value::String(redact_secret_patterns(&joined)));
            }
        }

        if events.is_empty() && !raw_text.trim().is_empty() {
            return Self::from_json_bytes(slice, total_bytes, false);
        }

        Self {
            format: CapturedBodyFormat::Sse,
            truncated: false,
            total_bytes,
            json: None,
            events: Some(events),
            text: None,
            base64: None,
            omitted_reason: None,
        }
    }

    pub fn from_ndjson_bytes(bytes: &[u8], total_bytes: u64, truncated: bool) -> Self {
        let (slice, truncated, total_bytes) = clamp_capture_slice(bytes, truncated, total_bytes);
        if truncated {
            if is_text_or_incomplete_trailing_utf8(slice) {
                return text_body_from_slice(slice, true, total_bytes);
            }
            return binary_body_from_slice(slice, true, total_bytes);
        }

        let Ok(raw_text) = std::str::from_utf8(slice) else {
            return binary_body_from_slice(slice, false, total_bytes);
        };

        let mut events = Vec::new();
        for line in raw_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                redact_json_value(&mut val);
                events.push(val);
            } else {
                events.push(serde_json::Value::String(redact_secret_patterns(trimmed)));
            }
        }

        Self {
            format: CapturedBodyFormat::Ndjson,
            truncated: false,
            total_bytes,
            json: None,
            events: Some(events),
            text: None,
            base64: None,
            omitted_reason: None,
        }
    }
}

pub fn sanitize_provider_slug(provider: &str) -> String {
    sanitize_filename_segment(provider, MAX_PROVIDER_SLUG_LEN, "unknown")
}

pub fn sanitize_model_slug(model: Option<&str>) -> String {
    match model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => sanitize_filename_segment(m, MAX_MODEL_SLUG_LEN, "unknown"),
        None => "unknown".to_string(),
    }
}

fn sanitize_filename_segment(raw: &str, max_len: usize, fallback: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if slug.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '-' {
            if !slug.is_empty() && !prev_dash {
                slug.push('-');
                prev_dash = true;
            }
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches(['-', '.']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sanitizes an optional conversation/session ID into a safe single-segment directory name,
/// preserving UUIDs verbatim and falling back to [`DEBUG_UNATTRIBUTED_SESSION_DIR`].
pub fn sanitize_session_dir_slug(conversation_id: Option<&str>) -> String {
    let Some(raw) = conversation_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEBUG_UNATTRIBUTED_SESSION_DIR.to_string();
    };
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if slug.len() >= MAX_SESSION_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            prev_dash = ch == '-';
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        DEBUG_UNATTRIBUTED_SESSION_DIR.to_string()
    } else {
        trimmed.to_string()
    }
}

fn ensure_owner_dir_secure(dir: &Path) -> Result<(), CoreError> {
    fs_safe::ensure_dir_no_symlink(dir, 0o700)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if let Some(meta) = fs_safe::inspect_existing_dir(dir)?
            && (meta.permissions().mode() & 0o777) != 0o700
        {
            let normalized = fs_safe::normalize_path(dir);
            fs::set_permissions(&normalized, fs::Permissions::from_mode(0o700)).map_err(
                |source| CoreError::Io {
                    path: dir.to_path_buf(),
                    source,
                },
            )?;
        }
    }
    Ok(())
}

/// Fail-closed atomic store for `<runtime_data_dir>/debug/<session>/<timestamp>_p<pid>_<provider>_<model>.json`.
#[derive(Debug)]
pub struct DebugCacheStore {
    dir: PathBuf,
}

impl DebugCacheStore {
    pub fn new(dir: PathBuf) -> Result<Self, CoreError> {
        fs_safe::validate_path(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn ensure_dir_secure(&self) -> Result<(), CoreError> {
        ensure_owner_dir_secure(&self.dir)
    }

    pub fn write_capture(&self, record: &DebugCaptureRecord) -> Result<PathBuf, CoreError> {
        self.ensure_dir_secure()?;
        let session_dir = self
            .dir
            .join(sanitize_session_dir_slug(record.conversation_id.as_deref()));
        ensure_owner_dir_secure(&session_dir)?;

        let captured_local = chrono::DateTime::parse_from_rfc3339(&record.captured_at)
            .map(|dt| dt.with_timezone(&chrono::Local))
            .unwrap_or_else(|_| chrono::Local::now());
        let ts_prefix = captured_local.format("%Y-%m-%d_%H-%M-%S%.3f");
        let pid = record.server.pid;
        let provider_slug = sanitize_provider_slug(&record.provider);
        let model_slug = sanitize_model_slug(record.model.as_deref());
        let stem = format!("{ts_prefix}_p{pid}_{provider_slug}_{model_slug}");

        let mut file_path = session_dir.join(format!("{stem}.json"));
        if fs::symlink_metadata(&file_path).is_ok() {
            let mut suffix = 2u64;
            loop {
                let candidate = session_dir.join(format!("{stem}_{suffix}.json"));
                if fs::symlink_metadata(&candidate).is_err() {
                    file_path = candidate;
                    break;
                }
                suffix += 1;
            }
        }

        let mut payload =
            serde_json::to_vec_pretty(record).map_err(|err| CoreError::SerializeConfig {
                reason: err.to_string(),
            })?;
        payload.push(b'\n');

        fs_safe::write_atomic(
            &file_path,
            &payload,
            AtomicWriteOptions {
                file_mode: 0o600,
                dir_mode: 0o700,
                parent_policy: ParentDirPolicy::RejectSymlinkAndTighten,
                target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
            },
        )?;

        Ok(file_path)
    }

    /// Appends one compact metadata/control-plane capture record as a JSON line to
    /// `<debug>/_metadata/<YYYY-MM-DD_HH>.jsonl` (0700 dir, 0600 file, fail-closed regular-file
    /// open). Hourly buckets bound retention to at most `ttl_secs + 1h`.
    pub fn write_metadata_capture(
        &self,
        record: &DebugCaptureRecord,
    ) -> Result<PathBuf, CoreError> {
        self.ensure_dir_secure()?;
        let metadata_dir = self.dir.join(DEBUG_METADATA_DIR_NAME);
        ensure_owner_dir_secure(&metadata_dir)?;

        let captured_local = chrono::DateTime::parse_from_rfc3339(&record.captured_at)
            .map(|dt| dt.with_timezone(&chrono::Local))
            .unwrap_or_else(|_| chrono::Local::now());
        let file_path =
            metadata_dir.join(format!("{}.jsonl", captured_local.format("%Y-%m-%d_%H")));
        let mut line = serde_json::to_string(record).map_err(|err| CoreError::SerializeConfig {
            reason: err.to_string(),
        })?;
        line.push('\n');

        let (mut file, _meta) =
            open_verified_regular_file_0600(&file_path, OpenRegularMode::AppendCreate)?;
        file.write_all(line.as_bytes())
            .map_err(|source| CoreError::Io {
                path: file_path.clone(),
                source,
            })?;
        file.flush().map_err(|source| CoreError::Io {
            path: file_path.clone(),
            source,
        })?;
        Ok(file_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheEntryKind {
    CaptureJson,
    MetadataJsonl,
    StaleTemp,
}

fn is_timestamped_capture_json(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let bytes = stem.as_bytes();
    // YYYY-MM-DD_HH-MM-SS.mmm_p<pid>_<provider>_<model>
    if bytes.len() < 27 {
        return false;
    }
    let digit_positions = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18, 20, 21, 22];
    if !digit_positions.iter().all(|&i| bytes[i].is_ascii_digit()) {
        return false;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'_'
        || bytes[13] != b'-'
        || bytes[16] != b'-'
        || bytes[19] != b'.'
        || bytes[23] != b'_'
        || bytes[24] != b'p'
    {
        return false;
    }
    let after_p = &stem[25..];
    let pid_digits = after_p.bytes().take_while(|b| b.is_ascii_digit()).count();
    pid_digits > 0 && after_p.as_bytes().get(pid_digits) == Some(&b'_')
}

pub fn is_capture_filename(name: &str) -> bool {
    (name.starts_with(DEBUG_FILE_PREFIX) && name.ends_with(".json"))
        || is_timestamped_capture_json(name)
}

/// Returns `true` for compact hourly metadata JSONL files (`YYYY-MM-DD_HH.jsonl`) under
/// `_metadata/`.
pub fn is_metadata_capture_filename(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".jsonl") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() == 13
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'_'
        && bytes[11..13].iter().all(u8::is_ascii_digit)
}

fn classify_cache_filename(name: &str) -> Option<CacheEntryKind> {
    if is_capture_filename(name) {
        Some(CacheEntryKind::CaptureJson)
    } else if is_metadata_capture_filename(name) {
        Some(CacheEntryKind::MetadataJsonl)
    } else if let Some(rest) = name.strip_prefix('.')
        && let Some((base, _)) = rest.split_once(".tmp.")
        && is_capture_filename(base)
    {
        Some(CacheEntryKind::StaleTemp)
    } else {
        None
    }
}

/// Removes expired `llm-debug-*.json` files (`age >= ttl_secs`) and stale `.llm-debug-*.tmp.*`
/// files (`age >= max(ttl_secs, 3600)`) from `dir` and 1 level of non-symlink session
/// subdirectories, pruning session subdirectories that become empty after deleting owned files.
///
/// Missing `dir` returns `Ok(CleanupStats::default())` without creating it. Symlinked or
/// non-directory `dir` fails closed; symlinked, FIFO, nested-directory, and unrelated entries
/// are skipped untouched. Clock-skewed entries (`modified > now`) are skipped safely.
fn cleanup_dir_files(
    dir: &Path,
    capture_ttl: Duration,
    temp_ttl: Duration,
    now: SystemTime,
    stats: &mut CleanupStats,
    recurse_subdirs: bool,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(_) => {
            stats.errors += 1;
            return;
        }
    };

    for entry_res in entries {
        let entry = match entry_res {
            Ok(entry) => entry,
            Err(_) => {
                stats.errors += 1;
                continue;
            }
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                stats.errors += 1;
                continue;
            }
        };

        if recurse_subdirs && meta.file_type().is_dir() {
            let deleted_before = stats.deleted;
            cleanup_dir_files(&path, capture_ttl, temp_ttl, now, stats, false);
            if stats.deleted > deleted_before {
                let _ = fs::remove_dir(&path);
            }
            continue;
        }

        stats.scanned += 1;

        if !meta.file_type().is_file() {
            stats.skipped_other += 1;
            continue;
        }

        let Ok(name) = entry.file_name().into_string() else {
            stats.skipped_other += 1;
            continue;
        };
        let Some(kind) = classify_cache_filename(&name) else {
            stats.skipped_other += 1;
            continue;
        };

        let Ok(modified) = meta.modified() else {
            stats.errors += 1;
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            stats.skipped_clock_skew += 1;
            continue;
        };

        let threshold = match kind {
            CacheEntryKind::CaptureJson | CacheEntryKind::MetadataJsonl => capture_ttl,
            CacheEntryKind::StaleTemp => temp_ttl,
        };
        if age >= threshold {
            match fs::remove_file(&path) {
                Ok(()) => stats.deleted += 1,
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(_) => stats.errors += 1,
            }
        } else {
            stats.skipped_not_expired += 1;
        }
    }
}

pub fn cleanup_expired(
    dir: &Path,
    ttl_secs: u64,
    now: SystemTime,
) -> Result<CleanupStats, CoreError> {
    if fs_safe::inspect_existing_dir(dir)?.is_none() {
        return Ok(CleanupStats::default());
    }

    let mut stats = CleanupStats::default();
    let capture_ttl = Duration::from_secs(ttl_secs);
    let temp_ttl = Duration::from_secs(ttl_secs.max(STALE_TEMP_MIN_TTL_SECS));
    cleanup_dir_files(dir, capture_ttl, temp_ttl, now, &mut stats, true);

    Ok(stats)
}

pub fn cleanup_expired_now(dir: &Path, ttl_secs: u64) -> Result<CleanupStats, CoreError> {
    cleanup_expired(dir, ttl_secs, SystemTime::now())
}

fn purge_dir_files(dir: &Path, recurse_subdirs: bool) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };

    let mut deleted = 0usize;
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if recurse_subdirs && meta.file_type().is_dir() {
            let sub_deleted = purge_dir_files(&path, false);
            deleted += sub_deleted;
            if sub_deleted > 0 {
                let _ = fs::remove_dir(&path);
            }
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if classify_cache_filename(&name).is_some() && fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// Removes all owned `llm-debug-*.json` and `.llm-debug-*.tmp.*` regular files in `dir`
/// and 1 level of non-symlink session subdirectories (skipping symlinks and unrelated entries)
/// and removes empty session subdirectories and `dir`.
pub fn purge_all(dir: &Path) -> Result<usize, CoreError> {
    if fs_safe::inspect_existing_dir(dir)?.is_none() {
        return Ok(0);
    }

    let deleted = purge_dir_files(dir, true);
    let _ = fs::remove_dir(dir);
    Ok(deleted)
}
