use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    AUTH_WRITE_OPTIONS, FileAuthStore, MAX_AUTH_FILE_BYTES, MemoryAuthStore, SecretString,
    auth_dir_for_config_path, inspect_auth_file_stamp, is_header_safe_ascii, open_codex_lock_file,
    utf8_auth_bytes,
};
use crate::auth::openrouter::MAX_OPENROUTER_API_KEY_BYTES;
use crate::config::CoreError;
use crate::custom_endpoints::{
    CUSTOM_ENDPOINT_AUTH_PREFIX, CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
    custom_endpoint_auth_filename, validate_custom_endpoint_id,
};
use crate::fs_safe::{self, FileStamp, FsError, SymlinkPolicy};
use crate::validation::{is_placeholder_api_key, is_printable_ascii_with_space};

/// Derives `<auth_dir>/custom-<endpoint_id>.json` for `config_path`, rejecting traversal/NUL/empty paths.
pub fn custom_endpoint_auth_path(
    config_path: &Path,
    endpoint_id: &str,
) -> Result<PathBuf, CoreError> {
    Ok(auth_dir_for_config_path(config_path)?.join(custom_endpoint_auth_filename(endpoint_id)?))
}

/// Validates and trims a custom endpoint Bearer API key:
/// - Rejects control chars / non-ASCII (`CoreError::InvalidAuthCredentials`).
/// - Trims surrounding ASCII spaces and rejects empty, internal whitespace, or `> 512` bytes.
/// - Quarantines `PROXY_PLACEHOLDER_API_KEY` (S2).
pub fn validate_custom_endpoint_api_key(raw: &str) -> Result<String, CoreError> {
    if !is_printable_ascii_with_space(raw.as_bytes()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "custom endpoint api_key must contain only printable ASCII characters without control characters"
                    .to_string(),
        });
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || !is_header_safe_ascii(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "custom endpoint api_key must be non-empty header-safe ASCII without internal spaces"
                    .to_string(),
        });
    }
    if trimmed.len() > MAX_OPENROUTER_API_KEY_BYTES {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "custom endpoint api_key exceeds maximum length of {MAX_OPENROUTER_API_KEY_BYTES} bytes"
            ),
        });
    }
    if is_placeholder_api_key(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason:
                "custom endpoint api_key cannot be set to the internal proxy placeholder ('agy-companion-local'); enter a real API key"
                    .to_string(),
        });
    }
    Ok(trimmed.to_string())
}

fn default_custom_endpoints_schema_version() -> u32 {
    CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION
}

#[derive(Deserialize)]
struct RawCustomEndpointCredentials {
    #[serde(default = "default_custom_endpoints_schema_version")]
    schema_version: u32,
    #[serde(default)]
    api_key: Option<String>,
}

/// Single custom endpoint Bearer API key persisted in `<auth_dir>/custom-<endpoint_id>.json` (`0600`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpointCredentials {
    pub schema_version: u32,
    pub api_key: SecretString,
}

impl fmt::Debug for CustomEndpointCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomEndpointCredentials")
            .field("schema_version", &self.schema_version)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl CustomEndpointCredentials {
    pub fn new(api_key: SecretString) -> Self {
        Self {
            schema_version: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            api_key,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: self.schema_version,
                supported: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            });
        }
        let raw = self.api_key.expose();
        if !is_header_safe_ascii(raw) {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "custom endpoint api_key must be non-empty header-safe ASCII".to_string(),
            });
        }
        validate_custom_endpoint_api_key(raw)?;
        Ok(())
    }

    /// Dual-layer disk parser preserving exact non-leaking `CoreError` variants:
    /// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
    /// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
    /// - Empty/null/spaces/placeholder `api_key` -> `Ok(None)`.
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
            && found != u64::from(CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION)
        {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: u32::try_from(found).unwrap_or(u32::MAX),
                supported: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            });
        }

        let raw_creds: RawCustomEndpointCredentials =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;

        if raw_creds.schema_version != CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: raw_creds.schema_version,
                supported: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            });
        }

        let Some(raw_key) = raw_creds.api_key else {
            return Ok(None);
        };
        if !is_printable_ascii_with_space(raw_key.as_bytes()) {
            return Err(CoreError::InvalidAuthCredentials {
                reason:
                    "custom endpoint api_key must contain only printable ASCII characters without control characters"
                        .to_string(),
            });
        }
        let trimmed = raw_key.trim_matches(' ');
        if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
            return Ok(None);
        }
        let clean = validate_custom_endpoint_api_key(trimmed)?;
        Ok(Some(Self::new(SecretString::new(clean))))
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Option<Self>, CoreError> {
        Self::from_json_str(utf8_auth_bytes(bytes, path)?, path)
    }
}

/// In-memory map of custom endpoint Bearer API keys loaded from `<auth_dir>/custom-<id>.json`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpointsCredentials {
    pub schema_version: u32,
    pub keys: BTreeMap<String, SecretString>,
}

impl Default for CustomEndpointsCredentials {
    fn default() -> Self {
        Self {
            schema_version: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            keys: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for CustomEndpointsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_keys: BTreeMap<&String, &str> =
            self.keys.keys().map(|id| (id, "[REDACTED]")).collect();
        f.debug_struct("CustomEndpointsCredentials")
            .field("schema_version", &self.schema_version)
            .field("keys", &redacted_keys)
            .finish()
    }
}

impl CustomEndpointsCredentials {
    pub fn new(keys: BTreeMap<String, SecretString>) -> Self {
        Self {
            schema_version: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            keys,
        }
    }

    pub fn get(&self, endpoint_id: &str) -> Option<&SecretString> {
        self.keys.get(endpoint_id)
    }

    pub fn api_key_hint(&self, endpoint_id: &str) -> Option<String> {
        self.keys
            .get(endpoint_id)
            .and_then(|secret| crate::redaction::api_key_hint(Some(secret.expose())))
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: self.schema_version,
                supported: CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
            });
        }
        for (endpoint_id, secret) in &self.keys {
            validate_custom_endpoint_id(endpoint_id)?;
            validate_custom_endpoint_api_key(secret.expose())?;
        }
        Ok(())
    }
}

/// Extracts `<endpoint_id>` from a flat auth filename `custom-<endpoint_id>.json`.
pub fn parse_custom_endpoint_auth_filename(filename: &str) -> Option<&str> {
    let rest = filename.strip_prefix(CUSTOM_ENDPOINT_AUTH_PREFIX)?;
    let id = rest.strip_suffix(".json")?;
    if validate_custom_endpoint_id(id).is_ok() {
        Some(id)
    } else {
        None
    }
}

pub(super) fn acquire_auth_mutation_lock(
    auth_dir: &Path,
    filename: &str,
    timeout: Duration,
) -> Result<File, CoreError> {
    let (file, path) = open_codex_lock_file(auth_dir, filename)?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(CoreError::Io {
                        path,
                        source: ErrorKind::TimedOut.into(),
                    });
                }
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
            Err(TryLockError::Error(source)) => return Err(CoreError::Io { path, source }),
        }
    }
}

impl FileAuthStore {
    pub fn custom_endpoint_path(&self, endpoint_id: &str) -> Result<PathBuf, CoreError> {
        Ok(self
            .auth_dir
            .join(custom_endpoint_auth_filename(endpoint_id)?))
    }

    pub fn inspect_custom_endpoint_stamp(&self, endpoint_id: &str) -> FileStamp {
        let Ok(filename) = custom_endpoint_auth_filename(endpoint_id) else {
            return FileStamp::Missing;
        };
        inspect_auth_file_stamp(&self.auth_dir, &filename)
    }

    /// Scans `<auth_dir>` for `custom-<id>.json` files and returns their `FileStamp`s keyed by ID.
    pub fn inspect_custom_endpoints_stamps(
        &self,
    ) -> Result<BTreeMap<String, FileStamp>, CoreError> {
        let mut stamps = BTreeMap::new();
        let Some(_dir_meta) = fs_safe::inspect_existing_dir(&self.auth_dir)? else {
            return Ok(stamps);
        };
        let entries = fs::read_dir(&self.auth_dir).map_err(|source| CoreError::Io {
            path: self.auth_dir.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| CoreError::Io {
                path: self.auth_dir.clone(),
                source,
            })?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(endpoint_id) = parse_custom_endpoint_auth_filename(&name) else {
                continue;
            };
            stamps.insert(
                endpoint_id.to_string(),
                inspect_auth_file_stamp(&self.auth_dir, &name),
            );
        }
        Ok(stamps)
    }

    pub fn load_custom_endpoint_file(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<SecretString>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.custom_endpoint_path(endpoint_id)?;
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        Ok(CustomEndpointCredentials::from_json_str(&raw, &path)?.map(|c| c.api_key))
    }

    pub(super) fn load_custom_endpoints_file(
        &self,
    ) -> Result<Option<CustomEndpointsCredentials>, CoreError> {
        let Some(_dir_meta) = fs_safe::inspect_existing_dir(&self.auth_dir)? else {
            return Ok(None);
        };
        let entries = fs::read_dir(&self.auth_dir).map_err(|source| CoreError::Io {
            path: self.auth_dir.clone(),
            source,
        })?;
        let mut keys = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|source| CoreError::Io {
                path: self.auth_dir.clone(),
                source,
            })?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(endpoint_id) = parse_custom_endpoint_auth_filename(&name) else {
                continue;
            };
            let path = self.auth_dir.join(&name);
            let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
                &path,
                MAX_AUTH_FILE_BYTES,
                SymlinkPolicy::Reject,
            )?
            else {
                continue;
            };
            if let Some(creds) = CustomEndpointCredentials::from_json_str(&raw, &path)? {
                keys.insert(endpoint_id.to_string(), creds.api_key);
            }
        }
        if keys.is_empty() {
            Ok(None)
        } else {
            Ok(Some(CustomEndpointsCredentials::new(keys)))
        }
    }

    pub(super) fn save_custom_endpoints_file(
        &self,
        creds: &CustomEndpointsCredentials,
    ) -> Result<(), CoreError> {
        creds.validate()?;
        for (endpoint_id, secret) in &creds.keys {
            self.set_custom_endpoint_api_key_file(endpoint_id, secret.clone())?;
        }
        Ok(())
    }

    pub(super) fn clear_custom_endpoints_file(&self) -> Result<(), CoreError> {
        let Some(_dir_meta) = fs_safe::inspect_existing_dir(&self.auth_dir)? else {
            return Ok(());
        };
        let entries = fs::read_dir(&self.auth_dir).map_err(|source| CoreError::Io {
            path: self.auth_dir.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| CoreError::Io {
                path: self.auth_dir.clone(),
                source,
            })?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(endpoint_id) = parse_custom_endpoint_auth_filename(&name) else {
                continue;
            };
            self.remove_custom_endpoint_api_key_file(endpoint_id)?;
        }
        Ok(())
    }

    pub(super) fn set_custom_endpoint_api_key_file(
        &self,
        endpoint_id: &str,
        api_key: SecretString,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        let clean_key = validate_custom_endpoint_api_key(api_key.expose())?;
        let creds = CustomEndpointCredentials::new(SecretString::new(clean_key));
        let mut payload =
            serde_json::to_string_pretty(&creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');
        let path = self.custom_endpoint_path(&clean_id)?;
        fs_safe::write_atomic(&path, payload.as_bytes(), AUTH_WRITE_OPTIONS)?;
        Ok(())
    }

    pub(super) fn remove_custom_endpoint_api_key_file(
        &self,
        endpoint_id: &str,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.custom_endpoint_path(&clean_id)?;
        match fs_safe::inspect_regular_file_if_exists(&path, None) {
            Ok(None) => return Ok(()),
            Ok(Some(_)) => {}
            Err(FsError::SymlinkRejected { .. }) => {
                return Err(FsError::SymlinkRejected { path }.into());
            }
            Err(err) => return Err(err.into()),
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }
}

impl MemoryAuthStore {
    pub(super) fn load_custom_endpoints_mem(
        &self,
    ) -> Result<Option<CustomEndpointsCredentials>, CoreError> {
        let guard = self
            .custom_endpoints
            .read()
            .unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    pub(super) fn load_custom_endpoint_mem(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<SecretString>, CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        let guard = self
            .custom_endpoints
            .read()
            .unwrap_or_else(|e| e.into_inner());
        Ok(guard.as_ref().and_then(|c| c.get(&clean_id).cloned()))
    }

    pub(super) fn save_custom_endpoints_mem(
        &self,
        creds: &CustomEndpointsCredentials,
    ) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self
            .custom_endpoints
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = if creds.keys.is_empty() {
            None
        } else {
            Some(creds.clone())
        };
        Ok(())
    }

    pub(super) fn clear_custom_endpoints_mem(&self) -> Result<(), CoreError> {
        let mut guard = self
            .custom_endpoints
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    pub(super) fn set_custom_endpoint_api_key_mem(
        &self,
        endpoint_id: &str,
        api_key: SecretString,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        let clean_key = validate_custom_endpoint_api_key(api_key.expose())?;
        let mut guard = self
            .custom_endpoints
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut creds = guard.clone().unwrap_or_default();
        creds.keys.insert(clean_id, SecretString::new(clean_key));
        *guard = Some(creds);
        Ok(())
    }

    pub(super) fn remove_custom_endpoint_api_key_mem(
        &self,
        endpoint_id: &str,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        let mut guard = self
            .custom_endpoints
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut creds) = *guard {
            creds.keys.remove(&clean_id);
            if creds.keys.is_empty() {
                *guard = None;
            }
        }
        Ok(())
    }
}
