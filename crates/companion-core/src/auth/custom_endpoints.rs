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
    CUSTOM_ENDPOINTS_AUTH_FILENAME, CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION,
    validate_custom_endpoint_id,
};
use crate::fs_safe::{self, FileStamp, SymlinkPolicy};
use crate::validation::{is_placeholder_api_key, is_printable_ascii_with_space};

const CUSTOM_ENDPOINTS_MUTATION_LOCK_FILENAME: &str = ".custom-endpoints-mutation.lock";
const CUSTOM_ENDPOINTS_MUTATION_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Derives `<auth_dir>/custom-endpoints.json` for `config_path`, rejecting traversal/NUL/empty paths.
pub fn custom_endpoints_auth_path(config_path: &Path) -> Result<PathBuf, CoreError> {
    Ok(auth_dir_for_config_path(config_path)?.join(CUSTOM_ENDPOINTS_AUTH_FILENAME))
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
struct RawCustomEndpointsCredentials {
    #[serde(default = "default_custom_endpoints_schema_version")]
    schema_version: u32,
    #[serde(default)]
    keys: BTreeMap<String, Option<String>>,
}

/// Stored per-endpoint Bearer API keys persisted in `<auth_dir>/custom-endpoints.json` (`0600`).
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
            let raw = secret.expose();
            if !is_header_safe_ascii(raw) {
                return Err(CoreError::InvalidAuthCredentials {
                    reason: "custom endpoint api_key must be non-empty header-safe ASCII"
                        .to_string(),
                });
            }
            validate_custom_endpoint_api_key(raw)?;
        }
        Ok(())
    }

    /// Dual-layer disk parser preserving exact non-leaking `CoreError` variants:
    /// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
    /// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
    /// - Invalid endpoint ID or invalid key syntax -> `CoreError::InvalidAuthCredentials` / `InvalidField`
    /// - Empty/null/spaces/placeholder key entries are ignored; returns `Ok(None)` if no valid keys remain.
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

        let raw_creds: RawCustomEndpointsCredentials =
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

        let mut clean_keys = BTreeMap::new();
        for (endpoint_id, maybe_raw_key) in raw_creds.keys {
            validate_custom_endpoint_id(&endpoint_id)?;
            let Some(raw_key) = maybe_raw_key else {
                continue;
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
                continue;
            }
            let clean = validate_custom_endpoint_api_key(trimmed)?;
            clean_keys.insert(endpoint_id, SecretString::new(clean));
        }

        if clean_keys.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Self::new(clean_keys)))
        }
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Option<Self>, CoreError> {
        Self::from_json_str(utf8_auth_bytes(bytes, path)?, path)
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

struct CustomEndpointsMutationLock(File);

impl CustomEndpointsMutationLock {
    fn acquire(auth_dir: &Path) -> Result<Self, CoreError> {
        acquire_auth_mutation_lock(
            auth_dir,
            CUSTOM_ENDPOINTS_MUTATION_LOCK_FILENAME,
            CUSTOM_ENDPOINTS_MUTATION_LOCK_TIMEOUT,
        )
        .map(Self)
    }
}

impl Drop for CustomEndpointsMutationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl FileAuthStore {
    pub fn custom_endpoints_path(&self) -> PathBuf {
        self.auth_dir.join(CUSTOM_ENDPOINTS_AUTH_FILENAME)
    }

    pub fn inspect_custom_endpoints_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, CUSTOM_ENDPOINTS_AUTH_FILENAME)
    }

    pub fn load_custom_endpoints_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<CustomEndpointsCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.custom_endpoints_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = CustomEndpointsCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, creds))
    }

    fn remove_custom_endpoints_file_locked(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.custom_endpoints_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn write_custom_endpoints_locked(
        &self,
        creds: &CustomEndpointsCredentials,
    ) -> Result<(), CoreError> {
        if creds.keys.is_empty() {
            return self.remove_custom_endpoints_file_locked();
        }
        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');
        fs_safe::write_atomic(
            &self.custom_endpoints_path(),
            payload.as_bytes(),
            AUTH_WRITE_OPTIONS,
        )?;
        Ok(())
    }

    pub(super) fn load_custom_endpoints_file(
        &self,
    ) -> Result<Option<CustomEndpointsCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.custom_endpoints_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        CustomEndpointsCredentials::from_json_str(&raw, &path)
    }

    pub(super) fn save_custom_endpoints_file(
        &self,
        creds: &CustomEndpointsCredentials,
    ) -> Result<(), CoreError> {
        creds.validate()?;
        if creds.keys.is_empty() {
            return self.clear_custom_endpoints_file();
        }
        let _lock = CustomEndpointsMutationLock::acquire(&self.auth_dir)?;
        self.write_custom_endpoints_locked(creds)
    }

    pub(super) fn clear_custom_endpoints_file(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let _lock = CustomEndpointsMutationLock::acquire(&self.auth_dir)?;
        self.remove_custom_endpoints_file_locked()
    }

    pub(super) fn set_custom_endpoint_api_key_file(
        &self,
        endpoint_id: &str,
        api_key: SecretString,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        let clean_key = validate_custom_endpoint_api_key(api_key.expose())?;
        let _lock = CustomEndpointsMutationLock::acquire(&self.auth_dir)?;
        let mut creds = self.load_custom_endpoints_file()?.unwrap_or_default();
        creds.keys.insert(clean_id, SecretString::new(clean_key));
        self.write_custom_endpoints_locked(&creds)
    }

    pub(super) fn remove_custom_endpoint_api_key_file(
        &self,
        endpoint_id: &str,
    ) -> Result<(), CoreError> {
        let clean_id = validate_custom_endpoint_id(endpoint_id)?;
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let _lock = CustomEndpointsMutationLock::acquire(&self.auth_dir)?;
        let Some(mut creds) = self.load_custom_endpoints_file()? else {
            return Ok(());
        };
        if creds.keys.remove(&clean_id).is_some() {
            self.write_custom_endpoints_locked(&creds)?;
        }
        Ok(())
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
