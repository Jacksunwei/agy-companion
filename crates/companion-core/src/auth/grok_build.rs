use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    AUTH_SCHEMA_VERSION, SecretString, auth_dir_for_config_path, default_auth_schema_version,
    is_header_safe_ascii,
};
use crate::config::CoreError;
use crate::fs_safe::FsError;
use crate::validation::{is_placeholder_api_key, is_printable_ascii_with_space};

pub const GROK_BUILD_AUTH_FILENAME: &str = "grok-build.json";
pub const GROK_BUILD_CREDENTIALS_SCHEMA_VERSION: u32 = AUTH_SCHEMA_VERSION;
pub const MAX_GROK_BUILD_API_KEY_BYTES: usize = 512;
pub const XAI_API_KEY_WRONG_HARNESS_MSG: &str = "This looks like an xAI Model API key (xai-...); Grok Build requires a grok_... key from grok.com/dashboard/api-keys";

/// Derives `<auth_dir>/grok-build.json` for `config_path`, rejecting traversal/NUL/empty paths.
pub fn grok_build_auth_path(config_path: &Path) -> Result<PathBuf, CoreError> {
    Ok(auth_dir_for_config_path(config_path)?.join(GROK_BUILD_AUTH_FILENAME))
}

/// Validates and trims a Grok Build API key:
/// - Rejects control chars / non-ASCII (`CoreError::InvalidAuthCredentials`).
/// - Trims surrounding ASCII spaces and rejects empty, internal whitespace, or `> 512` bytes.
/// - Quarantines `PROXY_PLACEHOLDER_API_KEY` (S2).
/// - Rejects `xai-` model API keys with explicit guidance pointing to `grok.com/dashboard/api-keys`.
pub fn validate_grok_build_api_key(raw: &str) -> Result<String, CoreError> {
    if !is_printable_ascii_with_space(raw.as_bytes()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "grok-build api_key must contain only printable ASCII characters without control characters"
                    .to_string(),
        });
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || !is_header_safe_ascii(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "grok-build api_key must be non-empty header-safe ASCII without internal spaces"
                    .to_string(),
        });
    }
    if trimmed.len() > MAX_GROK_BUILD_API_KEY_BYTES {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "grok-build api_key exceeds maximum length of {MAX_GROK_BUILD_API_KEY_BYTES} bytes"
            ),
        });
    }
    if is_placeholder_api_key(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "grok-build api_key cannot be set to the internal proxy placeholder ('agy-companion-local'); enter a real Grok Build API key"
                    .to_string(),
        });
    }
    if trimmed.starts_with("xai-") {
        return Err(CoreError::InvalidAuthCredentials {
            reason: XAI_API_KEY_WRONG_HARNESS_MSG.to_string(),
        });
    }
    Ok(trimmed.to_string())
}

#[derive(Deserialize)]
struct RawGrokBuildCredentials {
    #[serde(default = "default_auth_schema_version")]
    schema_version: u32,
    #[serde(default)]
    api_key: Option<String>,
}

/// Stored Grok Build API credentials persisted in `<auth_dir>/grok-build.json`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrokBuildCredentials {
    pub schema_version: u32,
    pub api_key: SecretString,
}

impl fmt::Debug for GrokBuildCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrokBuildCredentials")
            .field("schema_version", &self.schema_version)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl GrokBuildCredentials {
    pub fn new(api_key: SecretString) -> Self {
        Self {
            schema_version: GROK_BUILD_CREDENTIALS_SCHEMA_VERSION,
            api_key,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let clean = validate_grok_build_api_key(raw)?;
        Ok(Self::new(SecretString::new(clean)))
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != GROK_BUILD_CREDENTIALS_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: self.schema_version,
                supported: GROK_BUILD_CREDENTIALS_SCHEMA_VERSION,
            });
        }
        let raw = self.api_key.expose();
        if !is_header_safe_ascii(raw) {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "grok-build api_key must be non-empty header-safe ASCII".to_string(),
            });
        }
        validate_grok_build_api_key(raw)?;
        Ok(())
    }

    pub fn api_key_hint(&self) -> Option<String> {
        crate::redaction::api_key_hint(Some(self.api_key.expose()))
    }

    /// Dual-layer disk parser preserving exact non-leaking `CoreError` variants:
    /// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
    /// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
    /// - Control chars / non-ASCII / internal spaces / `> 512` bytes / `xai-` -> `CoreError::InvalidAuthCredentials`
    /// - Missing / `null` / empty / ASCII spaces / clean `PROXY_PLACEHOLDER_API_KEY` -> `Ok(None)`
    /// - Valid key -> `Ok(Some(GrokBuildCredentials))`
    pub fn from_json_str(raw: &str, path: &Path) -> Result<Option<Self>, CoreError> {
        let version_probe: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;
        if let Some(found) = version_probe
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            && found != u64::from(GROK_BUILD_CREDENTIALS_SCHEMA_VERSION)
        {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: u32::try_from(found).unwrap_or(u32::MAX),
                supported: GROK_BUILD_CREDENTIALS_SCHEMA_VERSION,
            });
        }

        let raw_creds: RawGrokBuildCredentials =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;

        if raw_creds.schema_version != GROK_BUILD_CREDENTIALS_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: raw_creds.schema_version,
                supported: GROK_BUILD_CREDENTIALS_SCHEMA_VERSION,
            });
        }

        let Some(ref raw_key) = raw_creds.api_key else {
            return Ok(None);
        };
        if !is_printable_ascii_with_space(raw_key.as_bytes()) {
            return Err(CoreError::InvalidAuthCredentials {
                reason:
                    "grok-build api_key must contain only printable ASCII characters without control characters"
                        .to_string(),
            });
        }
        let trimmed = raw_key.trim_matches(' ');
        if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
            return Ok(None);
        }
        let clean = validate_grok_build_api_key(trimmed)?;
        Ok(Some(Self::new(SecretString::new(clean))))
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Option<Self>, CoreError> {
        let raw = std::str::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        })?;
        Self::from_json_str(raw, path)
    }
}
