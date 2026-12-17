use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::config::{Config, CoreError, default_data_dir};
use crate::fs_safe::{
    self, AtomicWriteOptions, FsError, ParentDirPolicy, SymlinkPolicy, TargetFilePolicy,
};

pub mod cache;
pub mod redact;
#[cfg(test)]
mod tests;

pub use cache::{
    DebugCacheStore, cleanup_expired, cleanup_expired_now, encode_base64, is_capture_filename,
    is_metadata_capture_filename, purge_all, sanitize_session_dir_slug,
};
pub use redact::{redact_headers, redact_json_value, redact_secret_patterns, redact_url_or_path};

pub const DEBUG_CONFIG_SCHEMA_VERSION: u32 = 1;
pub const DEBUG_CAPTURE_SCHEMA_VERSION: u32 = 1;
pub const DEBUG_CONFIG_FILENAME: &str = "debug.json";
pub const DEBUG_CACHE_DIR_NAME: &str = "debug";
pub const DEBUG_UNATTRIBUTED_SESSION_DIR: &str = "_unattributed";
pub const DEBUG_METADATA_DIR_NAME: &str = "_metadata";
pub const DEBUG_METADATA_BODY_OMITTED_REASON: &str = "metadata RPC body not stored";
pub const DEBUG_FILE_PREFIX: &str = "llm-debug-";
pub const DEFAULT_DEBUG_TTL_SECS: u64 = 24 * 60 * 60;
pub const MAX_DEBUG_TTL_SECS: u64 = 365 * 24 * 60 * 60;
pub const MAX_DEBUG_CONFIG_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DebugConfig {
    pub schema_version: u32,
    pub enabled: bool,
    pub ttl_secs: u64,
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            schema_version: DEBUG_CONFIG_SCHEMA_VERSION,
            enabled: false,
            ttl_secs: DEFAULT_DEBUG_TTL_SECS,
        }
    }
}

impl DebugConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != DEBUG_CONFIG_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: DEBUG_CONFIG_SCHEMA_VERSION,
            });
        }
        if self.ttl_secs == 0 || self.ttl_secs > MAX_DEBUG_TTL_SECS {
            return Err(CoreError::InvalidField {
                field: "ttl_secs".to_string(),
                reason: format!("must be between 1 and {MAX_DEBUG_TTL_SECS} seconds"),
            });
        }
        Ok(())
    }

    pub fn from_json_str(raw: &str, path: &Path) -> Result<Self, CoreError> {
        let probe: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseConfig {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;
        if let Some(found) = probe
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            && found != u64::from(DEBUG_CONFIG_SCHEMA_VERSION)
        {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: u32::try_from(found).unwrap_or(u32::MAX),
                supported: DEBUG_CONFIG_SCHEMA_VERSION,
            });
        }

        let cfg: Self = serde_json::from_str(raw).map_err(|err| CoreError::ParseConfig {
            path: path.to_path_buf(),
            line: err.line(),
            column: err.column(),
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Self, CoreError> {
        let raw = std::str::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        })?;
        Self::from_json_str(raw, path)
    }

    pub fn load_or_default(path: &Path) -> Result<Self, CoreError> {
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            path,
            MAX_DEBUG_CONFIG_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(Self::default());
        };
        Self::from_json_str(&raw, path)
    }

    pub fn save_secure(&self, path: &Path) -> Result<(), CoreError> {
        self.validate()?;

        let mut payload =
            serde_json::to_string_pretty(self).map_err(|err| CoreError::SerializeConfig {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic(
            path,
            payload.as_bytes(),
            AtomicWriteOptions {
                file_mode: 0o600,
                dir_mode: 0o700,
                parent_policy: ParentDirPolicy::RejectSymlink,
                target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
            },
        )?;
        Ok(())
    }
}

/// Derives the sibling `debug.json` path for `config_path`, rejecting empty paths, NUL bytes,
/// and `..` traversal components fail-closed.
pub fn debug_config_path_for_config(config_path: &Path) -> Result<PathBuf, CoreError> {
    fs_safe::validate_path(config_path)?;
    let parent = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(parent.join(DEBUG_CONFIG_FILENAME))
}

/// Derives `<runtime_data_dir>/debug` for `config`, mirroring `resolve_runtime_data_dir` so
/// explicit `config.usage_dir` overrides keep debug captures isolated in hermetic tests.
pub fn debug_cache_dir_for_config(config: &Config) -> Result<PathBuf, CoreError> {
    debug_cache_dir_for_config_with_default(config, default_data_dir)
}

pub(crate) fn debug_cache_dir_for_config_with_default<F>(
    config: &Config,
    default_dir: F,
) -> Result<PathBuf, CoreError>
where
    F: FnOnce() -> Result<PathBuf, CoreError>,
{
    if let Some(ref usage_dir) = config.usage_dir {
        fs_safe::validate_path(usage_dir)?;
        let normalized: PathBuf = usage_dir.components().collect();
        let runtime_dir = if normalized.file_name().and_then(|n| n.to_str()) == Some("usage")
            && let Some(parent) = normalized.parent()
            && parent.file_name().is_some()
        {
            parent.to_path_buf()
        } else {
            normalized
        };
        return Ok(runtime_dir.join(DEBUG_CACHE_DIR_NAME));
    }
    Ok(default_dir()?.join(DEBUG_CACHE_DIR_NAME))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturedBodyFormat {
    Json,
    Sse,
    Ndjson,
    Text,
    BinaryBase64,
    Omitted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturedHttpBody {
    pub format: CapturedBodyFormat,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub total_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturedHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<CapturedHttpBody>,
}

impl CapturedHttpRequest {
    pub fn new<I, K, V>(
        method: impl Into<String>,
        url: &str,
        headers: I,
        body: Option<CapturedHttpBody>,
    ) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        Self {
            method: method.into(),
            url: redact_url_or_path(url),
            headers: redact_headers(headers),
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturedHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<CapturedHttpBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CapturedHttpResponse {
    pub fn new<I, K, V>(
        status: u16,
        headers: I,
        body: Option<CapturedHttpBody>,
        error: Option<&str>,
    ) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        Self {
            status,
            headers: redact_headers(headers),
            body,
            error: error.map(redact_secret_patterns),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugAttemptCapture {
    pub attempt: u32,
    pub provider: String,
    pub request: CapturedHttpRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<CapturedHttpResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugServerMetadata {
    pub version: String,
    pub pid: u32,
    pub started_at: String,
    pub listen_addr: String,
    pub os: String,
    pub arch: String,
    pub debug_ttl_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugCaptureRecord {
    pub schema_version: u32,
    pub captured_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub server: DebugServerMetadata,
    pub inbound_request: CapturedHttpRequest,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_attempts: Vec<DebugAttemptCapture>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_response: Option<CapturedHttpResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DebugCaptureRecord {
    pub fn format_local_rfc3339(ts: SystemTime) -> String {
        chrono::DateTime::<chrono::Local>::from(ts)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    pub fn current_local_timestamp() -> String {
        Self::format_local_rfc3339(SystemTime::now())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupStats {
    pub scanned: usize,
    pub deleted: usize,
    pub skipped_not_expired: usize,
    pub skipped_clock_skew: usize,
    pub skipped_other: usize,
    pub errors: usize,
}
