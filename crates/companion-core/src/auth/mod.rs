use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::codex_quota::CodexSignInBinding;
use crate::config::CoreError;
use crate::fs_safe::{
    self, AtomicWriteOptions, FileStamp, FsError, OpenRegularMode, ParentDirPolicy, RejectedReason,
    SymlinkPolicy, TargetFilePolicy,
};
use crate::redaction::mask_account_id;
use crate::validation::{ApiKey, is_placeholder_api_key, is_printable_ascii_with_space};

mod grok_build;
mod openrouter;

pub use grok_build::{
    GROK_BUILD_AUTH_FILENAME, GROK_BUILD_CREDENTIALS_SCHEMA_VERSION, GrokBuildCredentials,
    MAX_GROK_BUILD_API_KEY_BYTES, XAI_API_KEY_WRONG_HARNESS_MSG, grok_build_auth_path,
    validate_grok_build_api_key,
};
pub use openrouter::{
    MAX_OPENROUTER_API_KEY_BYTES, OPENROUTER_AUTH_FILENAME, OPENROUTER_CREDENTIALS_SCHEMA_VERSION,
    OpenRouterCredentials, openrouter_auth_path, validate_openrouter_api_key,
};

pub const AUTH_SCHEMA_VERSION: u32 = 1;
pub const MAX_AUTH_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_BEARER_API_KEY_BYTES: usize = 4096;
pub const AUTH_DIR_NAME: &str = "auth";
pub const GEMINI_AUTH_FILENAME: &str = "gemini.json";
pub const CODEX_AUTH_FILENAME: &str = "codex.json";
pub const OLLAMA_AUTH_FILENAME: &str = "ollama.json";
pub const CODEX_REFRESH_LOCK_FILENAME: &str = ".codex-refresh.lock";
const CODEX_MUTATION_LOCK_FILENAME: &str = ".codex-mutation.lock";
const CODEX_MUTATION_LOCK_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_ACCOUNT_ID_LEN: usize = 128;
const MAX_PLAN_TYPE_LEN: usize = 64;
const MAX_EMAIL_HINT_LEN: usize = 256;
const MAX_LAST_REFRESH_LEN: usize = 64;

const AUTH_WRITE_OPTIONS: AtomicWriteOptions = AtomicWriteOptions {
    file_mode: 0o600,
    dir_mode: 0o700,
    parent_policy: ParentDirPolicy::RejectSymlinkAndTighten,
    target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
};

fn default_auth_schema_version() -> u32 {
    AUTH_SCHEMA_VERSION
}

/// Derives the sibling `auth/` directory path for `config_path`.
///
/// Validates `config_path` via `fs_safe::validate_path` *before* calling `.parent()` so
/// empty/whitespace paths, `..` traversal components, and NUL bytes fail closed.
pub fn auth_dir_for_config_path(config_path: &Path) -> Result<PathBuf, CoreError> {
    fs_safe::validate_path(config_path)?;
    let parent = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(parent.join(AUTH_DIR_NAME))
}

/// Redacted secret string wrapper for provider tokens/credentials.
///
/// - `Debug` always emits `"SecretString([REDACTED])"`.
/// - Intentionally omits `Display`, `Deref`, and `AsRef<str>` to prevent accidental leaks.
/// - Callers must explicitly invoke `.expose()` when constructing outbound auth headers.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl Serialize for SecretString {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self)
    }
}

#[derive(Deserialize)]
struct RawGeminiCredentials {
    #[serde(default = "default_auth_schema_version")]
    schema_version: u32,
    #[serde(default)]
    api_key: Option<String>,
}

/// Stored Google AI Studio / Gemini API credentials persisted in `<auth_dir>/gemini.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiCredentials {
    pub schema_version: u32,
    pub api_key: ApiKey,
}

impl GeminiCredentials {
    pub fn new(api_key: ApiKey) -> Self {
        Self {
            schema_version: AUTH_SCHEMA_VERSION,
            api_key,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != AUTH_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: self.schema_version,
                supported: AUTH_SCHEMA_VERSION,
            });
        }
        Ok(())
    }

    /// Dual-layer disk parser preserving exact non-leaking `CoreError` variants:
    /// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
    /// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
    /// - Control chars / non-ASCII / internal spaces -> `CoreError::InvalidApiKey`
    /// - Missing / `null` / empty / ASCII spaces / `PROXY_PLACEHOLDER_API_KEY` -> `Ok(None)`
    /// - Valid key -> `Ok(Some(GeminiCredentials))`
    pub fn from_json_str(raw: &str, path: &Path) -> Result<Option<Self>, CoreError> {
        let raw_creds: RawGeminiCredentials =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;

        if raw_creds.schema_version != AUTH_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: raw_creds.schema_version,
                supported: AUTH_SCHEMA_VERSION,
            });
        }

        let Some(ref raw_key) = raw_creds.api_key else {
            return Ok(None);
        };
        Ok(ApiKey::parse_from_disk(raw_key)?.map(Self::new))
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Option<Self>, CoreError> {
        let raw = std::str::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        })?;
        Self::from_json_str(raw, path)
    }
}

#[derive(Deserialize)]
struct RawOllamaCredentials {
    #[serde(default = "default_auth_schema_version")]
    schema_version: u32,
    #[serde(default)]
    api_key: Option<String>,
}

/// Stored Ollama Cloud API credentials persisted in `<auth_dir>/ollama.json`.
///
/// `Debug` is safe to derive because `SecretString` always formats as
/// `"SecretString([REDACTED])"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OllamaCredentials {
    pub schema_version: u32,
    pub api_key: SecretString,
}

/// Error wording for a provider's bearer API key (`field` names the key in validation errors,
/// `product` is used in user-facing guidance).
#[derive(Clone, Copy)]
struct ApiKeyLabels {
    field: &'static str,
    product: &'static str,
}

const OLLAMA_KEY_LABELS: ApiKeyLabels = ApiKeyLabels {
    field: "ollama api_key",
    product: "Ollama API key",
};

const OPENCODE_GO_KEY_LABELS: ApiKeyLabels = ApiKeyLabels {
    field: "OpenCode Go API key",
    product: "OpenCode Go API key",
};

fn parse_bearer_api_key(raw: &str, labels: ApiKeyLabels) -> Result<SecretString, CoreError> {
    let field = labels.field;
    if !is_printable_ascii_with_space(raw.as_bytes()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "{field} must contain only printable ASCII characters without control characters"
            ),
        });
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || !is_header_safe_ascii(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} must be non-empty header-safe ASCII without internal spaces"),
        });
    }
    if trimmed.len() > MAX_BEARER_API_KEY_BYTES {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} exceeds maximum length of {MAX_BEARER_API_KEY_BYTES} bytes"),
        });
    }
    if is_placeholder_api_key(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "{field} cannot be set to the internal proxy placeholder ('agy-companion-local'); enter a real {}",
                labels.product
            ),
        });
    }
    Ok(SecretString::new(trimmed))
}

fn validate_bearer_api_key(
    schema_version: u32,
    api_key: &SecretString,
    labels: ApiKeyLabels,
) -> Result<(), CoreError> {
    let field = labels.field;
    if schema_version != AUTH_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedAuthSchemaVersion {
            found: schema_version,
            supported: AUTH_SCHEMA_VERSION,
        });
    }
    if !is_header_safe_ascii(api_key.expose()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} must be non-empty header-safe ASCII"),
        });
    }
    if api_key.expose().len() > MAX_BEARER_API_KEY_BYTES {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} exceeds maximum length of {MAX_BEARER_API_KEY_BYTES} bytes"),
        });
    }
    if is_placeholder_api_key(api_key.expose()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "{field} cannot be set to the internal proxy placeholder ('agy-companion-local')"
            ),
        });
    }
    Ok(())
}

/// Dual-layer disk parser for `{"schema_version":1,"api_key":"..."}` bearer-key files,
/// preserving exact non-leaking `CoreError` variants:
/// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
/// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
/// - Control chars / non-ASCII / internal spaces -> `CoreError::InvalidAuthCredentials`
/// - Missing / `null` / empty / ASCII spaces / clean `PROXY_PLACEHOLDER_API_KEY` -> `Ok(None)`
/// - Valid key -> `Ok(Some(key))`
fn bearer_api_key_from_json_str(
    raw: &str,
    path: &Path,
    labels: ApiKeyLabels,
) -> Result<Option<SecretString>, CoreError> {
    let field = labels.field;
    let version_probe: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
            path: path.to_path_buf(),
            line: err.line(),
            column: err.column(),
        })?;
    if let Some(found) = version_probe
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        && found != u64::from(AUTH_SCHEMA_VERSION)
    {
        return Err(CoreError::UnsupportedAuthSchemaVersion {
            found: u32::try_from(found).unwrap_or(u32::MAX),
            supported: AUTH_SCHEMA_VERSION,
        });
    }

    let raw_creds: RawOllamaCredentials =
        serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
            path: path.to_path_buf(),
            line: err.line(),
            column: err.column(),
        })?;

    if raw_creds.schema_version != AUTH_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedAuthSchemaVersion {
            found: raw_creds.schema_version,
            supported: AUTH_SCHEMA_VERSION,
        });
    }

    let Some(ref raw_key) = raw_creds.api_key else {
        return Ok(None);
    };
    if !is_printable_ascii_with_space(raw_key.as_bytes()) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!(
                "{field} must contain only printable ASCII characters without control characters"
            ),
        });
    }
    let trimmed = raw_key.trim_matches(' ');
    if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
        return Ok(None);
    }
    if !is_header_safe_ascii(trimmed) {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} must be non-empty header-safe ASCII without internal spaces"),
        });
    }
    if trimmed.len() > MAX_BEARER_API_KEY_BYTES {
        return Err(CoreError::InvalidAuthCredentials {
            reason: format!("{field} exceeds maximum length of {MAX_BEARER_API_KEY_BYTES} bytes"),
        });
    }
    Ok(Some(SecretString::new(trimmed)))
}

fn utf8_auth_bytes<'a>(bytes: &'a [u8], path: &Path) -> Result<&'a str, CoreError> {
    std::str::from_utf8(bytes).map_err(|_| {
        FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        }
        .into()
    })
}

/// Implements the shared bearer-key API (`new`, `parse`, `validate`, `api_key_hint`,
/// `from_json_str`, `from_json_bytes`) for a `{schema_version, api_key}` credentials type.
macro_rules! impl_bearer_api_key_credentials {
    ($ty:ident, $labels:expr) => {
        impl $ty {
            pub fn new(api_key: SecretString) -> Self {
                Self {
                    schema_version: AUTH_SCHEMA_VERSION,
                    api_key,
                }
            }

            pub fn parse(raw: &str) -> Result<Self, CoreError> {
                parse_bearer_api_key(raw, $labels).map(Self::new)
            }

            pub fn validate(&self) -> Result<(), CoreError> {
                validate_bearer_api_key(self.schema_version, &self.api_key, $labels)
            }

            pub fn api_key_hint(&self) -> Option<String> {
                crate::redaction::api_key_hint(Some(self.api_key.expose()))
            }

            /// See [`bearer_api_key_from_json_str`] for the exact error contract.
            pub fn from_json_str(raw: &str, path: &Path) -> Result<Option<Self>, CoreError> {
                Ok(bearer_api_key_from_json_str(raw, path, $labels)?.map(Self::new))
            }

            pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Option<Self>, CoreError> {
                Self::from_json_str(utf8_auth_bytes(bytes, path)?, path)
            }
        }
    };
}

impl_bearer_api_key_credentials!(OllamaCredentials, OLLAMA_KEY_LABELS);

/// Stored OpenCode Go API key persisted in `<auth_dir>/opencode-go.json`. Same on-disk shape
/// and validation rules as [`OllamaCredentials`] (`{"schema_version":1,"api_key":"..."}`),
/// but a distinct type so errors and logs name OpenCode Go rather than Ollama.
///
/// `Debug` is safe to derive because `SecretString` always formats as
/// `"SecretString([REDACTED])"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeGoCredentials {
    pub schema_version: u32,
    pub api_key: SecretString,
}

impl_bearer_api_key_credentials!(OpenCodeGoCredentials, OPENCODE_GO_KEY_LABELS);

const MAX_JWT_PAYLOAD_B64_BYTES: usize = 32 * 1024;

fn decode_base64url_no_pad(encoded: &str) -> Option<Vec<u8>> {
    let bytes = encoded.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_JWT_PAYLOAD_B64_BYTES || bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3 + 2);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in bytes {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn extract_jwt_email_claim(jwt: &str) -> Option<String> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let payload_bytes = decode_base64url_no_pad(payload_b64)?;
    let parsed: serde_json::Value = serde_json::from_slice(&payload_bytes).ok()?;
    let obj = parsed.as_object()?;
    let raw = obj
        .get("email")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            obj.get("https://api.openai.com/profile")
                .and_then(serde_json::Value::as_object)
                .and_then(|ns| ns.get("email"))
                .and_then(serde_json::Value::as_str)
        })?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_EMAIL_HINT_LEN
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Authentication mode persisted inside `<auth_dir>/codex.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexAuthMode {
    #[serde(rename = "chatgpt_oauth")]
    ChatGptOAuth,
}

#[derive(Deserialize)]
struct RawCodexCredentials {
    #[serde(default = "default_auth_schema_version")]
    schema_version: u32,
    auth_mode: CodexAuthMode,
    access_token: SecretString,
    refresh_token: SecretString,
    #[serde(default)]
    id_token: Option<SecretString>,
    account_id: String,
    expires_at_ms: u64,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    email_hint: Option<String>,
    last_refresh_utc: String,
    #[serde(default, with = "crate::codex_quota::auth_binding_serde")]
    quota_binding: Option<CodexSignInBinding>,
}

fn is_header_safe_ascii(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

fn is_printable_ascii_non_empty(value: &str, max_len: usize) -> bool {
    !value.is_empty() && value.len() <= max_len && value.bytes().all(|b| (0x20..=0x7E).contains(&b))
}

/// Stored OpenAI Codex OAuth credentials persisted in `<auth_dir>/codex.json`.
///
/// `Debug` is safe to derive because `SecretString` always formats as
/// `"SecretString([REDACTED])"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexCredentials {
    pub schema_version: u32,
    pub auth_mode: CodexAuthMode,
    pub access_token: SecretString,
    pub refresh_token: SecretString,
    pub id_token: Option<SecretString>,
    pub account_id: String,
    pub expires_at_ms: u64,
    pub plan_type: Option<String>,
    pub email_hint: Option<String>,
    pub last_refresh_utc: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::codex_quota::auth_binding_serde"
    )]
    pub quota_binding: Option<CodexSignInBinding>,
}

impl CodexCredentials {
    /// Validates schema version and field safety without echoing any secret values in errors.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != AUTH_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: self.schema_version,
                supported: AUTH_SCHEMA_VERSION,
            });
        }
        if !is_header_safe_ascii(self.access_token.expose()) {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex access_token must be non-empty header-safe ASCII".to_string(),
            });
        }
        if !is_header_safe_ascii(self.refresh_token.expose()) {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex refresh_token must be non-empty header-safe ASCII".to_string(),
            });
        }
        if let Some(ref id_token) = self.id_token
            && !is_header_safe_ascii(id_token.expose())
        {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex id_token must be non-empty header-safe ASCII".to_string(),
            });
        }
        if !is_header_safe_ascii(&self.account_id) || self.account_id.len() > MAX_ACCOUNT_ID_LEN {
            return Err(CoreError::InvalidAuthCredentials {
                reason: format!(
                    "codex account_id must be non-empty header-safe ASCII (<= {MAX_ACCOUNT_ID_LEN} bytes)"
                ),
            });
        }
        if !is_printable_ascii_non_empty(&self.last_refresh_utc, MAX_LAST_REFRESH_LEN) {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex last_refresh_utc must be non-empty printable ASCII".to_string(),
            });
        }
        if let Some(ref plan_type) = self.plan_type
            && (plan_type.is_empty()
                || plan_type.len() > MAX_PLAN_TYPE_LEN
                || plan_type.chars().any(char::is_control))
        {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex plan_type must be non-empty and free of control characters"
                    .to_string(),
            });
        }
        if let Some(ref email_hint) = self.email_hint
            && (email_hint.is_empty()
                || email_hint.len() > MAX_EMAIL_HINT_LEN
                || email_hint.chars().any(char::is_control))
        {
            return Err(CoreError::InvalidAuthCredentials {
                reason: "codex email_hint must be non-empty and free of control characters"
                    .to_string(),
            });
        }
        Ok(())
    }

    /// Dual-layer disk parser preserving exact non-leaking `CoreError` variants:
    /// - Malformed JSON -> `CoreError::ParseAuth { path, line, column }` (zero secret echo)
    /// - Unsupported `schema_version` (`!= 1`) -> `CoreError::UnsupportedAuthSchemaVersion`
    /// - Invalid token/account/metadata syntax -> `CoreError::InvalidAuthCredentials` (zero secret echo)
    pub fn from_json_str(raw: &str, path: &Path) -> Result<Self, CoreError> {
        // Check `schema_version` cleanly even if future schema versions add/change fields.
        let version_probe: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;
        if let Some(found) = version_probe
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            && found != u64::from(AUTH_SCHEMA_VERSION)
        {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: u32::try_from(found).unwrap_or(u32::MAX),
                supported: AUTH_SCHEMA_VERSION,
            });
        }

        let raw_creds: RawCodexCredentials =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseAuth {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;

        if raw_creds.schema_version != AUTH_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedAuthSchemaVersion {
                found: raw_creds.schema_version,
                supported: AUTH_SCHEMA_VERSION,
            });
        }

        let creds = Self {
            schema_version: raw_creds.schema_version,
            auth_mode: raw_creds.auth_mode,
            access_token: raw_creds.access_token,
            refresh_token: raw_creds.refresh_token,
            id_token: raw_creds.id_token,
            account_id: raw_creds.account_id,
            expires_at_ms: raw_creds.expires_at_ms,
            plan_type: raw_creds.plan_type,
            email_hint: raw_creds.email_hint,
            last_refresh_utc: raw_creds.last_refresh_utc,
            quota_binding: raw_creds.quota_binding,
        };
        creds.validate()?;
        Ok(creds)
    }

    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Self, CoreError> {
        let raw = std::str::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        })?;
        Self::from_json_str(raw, path)
    }

    /// Returns the UI display label for the signed-in Codex account: full email from `email_hint`
    /// (upgrading legacy masked `***` hints from the stored `id_token`/`access_token` JWT `email`
    /// claim when present), otherwise a masked suffix of `account_id` (`...wxyz` or `"****"`).
    /// Never exposes raw account IDs or tokens.
    pub fn account_hint(&self) -> Option<String> {
        let stored = self
            .email_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(hint) = stored
            && !hint.contains("***")
        {
            return Some(hint.to_string());
        }
        if let Some(jwt_email) = self
            .id_token
            .as_ref()
            .and_then(|tok| extract_jwt_email_claim(tok.expose()))
            .or_else(|| extract_jwt_email_claim(self.access_token.expose()))
        {
            return Some(jwt_email);
        }
        if let Some(hint) = stored {
            return Some(hint.to_string());
        }
        let masked = mask_account_id(&self.account_id);
        if masked.is_empty() {
            None
        } else {
            Some(masked)
        }
    }

    /// Formats `expires_at_ms` as an RFC 3339 UTC timestamp string (seconds precision),
    /// returning `None` if `expires_at_ms` is out of `chrono::DateTime` range.
    pub fn expires_at_rfc3339(&self) -> Option<String> {
        let millis = i64::try_from(self.expires_at_ms).ok()?;
        let dt = chrono::DateTime::from_timestamp_millis(millis)?;
        Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    }
}

/// Exclusive cross-process advisory lock over `<auth_dir>/.codex-refresh.lock` (`0600`)
/// serializing rotating OpenAI Codex refresh-token grants across `serve`, `companion-ui`, and `doctor`.
///
/// `Drop` explicitly unlocks the open file description before closing the descriptor so
/// concurrently spawning child processes cannot keep the `flock(2)` lock held across
/// `fork()`/`exec()`. The lock file is intentionally never unlinked on drop to avoid
/// classic flock-unlink inode races.
#[derive(Debug)]
pub struct CodexRefreshLock {
    file: File,
    path: PathBuf,
}

impl CodexRefreshLock {
    pub fn acquire(auth_dir: &Path) -> Result<Self, CoreError> {
        let (file, lock_path) = open_codex_lock_file(auth_dir, CODEX_REFRESH_LOCK_FILENAME)?;
        file.lock().map_err(|source| CoreError::Io {
            path: lock_path.clone(),
            source,
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn try_acquire(auth_dir: &Path) -> Result<Option<Self>, CoreError> {
        let (file, lock_path) = open_codex_lock_file(auth_dir, CODEX_REFRESH_LOCK_FILENAME)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                file,
                path: lock_path,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(source)) => Err(CoreError::Io {
                path: lock_path,
                source,
            }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CodexRefreshLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_codex_lock_file(auth_dir: &Path, filename: &str) -> Result<(File, PathBuf), CoreError> {
    fs_safe::validate_path(auth_dir)?;
    fs_safe::inspect_existing_dir(auth_dir)?;
    fs_safe::ensure_dir_no_symlink(auth_dir, 0o700)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let normalized = fs_safe::normalize_path(auth_dir);
        fs::set_permissions(&normalized, fs::Permissions::from_mode(0o700)).map_err(|source| {
            CoreError::Io {
                path: normalized,
                source,
            }
        })?;
    }

    let lock_path = auth_dir.join(filename);
    let (file, _meta) =
        fs_safe::open_verified_regular_file_0600(&lock_path, OpenRegularMode::ReadWriteCreate)?;
    Ok((file, lock_path))
}

// This lock is shared by every Codex credential mutation. It may be taken under the
// refresh lock, never the reverse, and no guard leaves synchronous local store code.
struct CodexMutationLock(File);

impl CodexMutationLock {
    fn acquire(auth_dir: &Path) -> Result<Self, CoreError> {
        let (file, path) = open_codex_lock_file(auth_dir, CODEX_MUTATION_LOCK_FILENAME)?;
        let deadline = Instant::now() + CODEX_MUTATION_LOCK_TIMEOUT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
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
}

impl Drop for CodexMutationLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Snapshots the metadata stamp of `<auth_dir>/<filename>`, verifying `auth_dir` via
/// `fs_safe::inspect_existing_dir` *before* inspecting the leaf file so symlinked or
/// non-directory `auth/` directories fail closed instead of being traversed.
pub fn inspect_auth_file_stamp(auth_dir: &Path, filename: &str) -> FileStamp {
    match fs_safe::inspect_existing_dir(auth_dir) {
        Ok(None) => FileStamp::Missing,
        Ok(Some(_)) => fs_safe::inspect_file_stamp(&auth_dir.join(filename)),
        Err(FsError::SymlinkRejected { .. }) => FileStamp::Rejected(RejectedReason::Symlink),
        Err(FsError::NotDirectory { .. }) => FileStamp::Rejected(RejectedReason::NotRegularFile),
        Err(FsError::Io { source, .. }) => FileStamp::Unreadable(source.kind()),
        Err(_) => FileStamp::Unreadable(ErrorKind::InvalidInput),
    }
}

/// Reads verified bytes for `<auth_dir>/<filename>` matching `stamp`, checking `auth_dir`
/// via `fs_safe::inspect_existing_dir` *before* opening the file.
pub fn read_verified_auth_bytes_for_stamp(
    auth_dir: &Path,
    filename: &str,
    stamp: &FileStamp,
) -> Result<Option<Vec<u8>>, FsError> {
    if fs_safe::inspect_existing_dir(auth_dir)?.is_none() {
        return Ok(None);
    }
    fs_safe::read_verified_bytes_for_stamp(&auth_dir.join(filename), stamp, MAX_AUTH_FILE_BYTES)
}

/// Unified credential storage abstraction shared by all providers.
pub trait AuthStore: Send + Sync {
    fn auth_dir(&self) -> Option<&Path>;
    fn load_gemini(&self) -> Result<Option<GeminiCredentials>, CoreError>;
    fn save_gemini(&self, creds: &GeminiCredentials) -> Result<(), CoreError>;
    fn clear_gemini(&self) -> Result<(), CoreError>;
    fn load_codex(&self) -> Result<Option<CodexCredentials>, CoreError>;
    fn save_codex(&self, creds: &CodexCredentials) -> Result<(), CoreError>;
    /// Replaces the complete current credentials atomically, returning false if they changed or
    /// were removed. Implementations without atomic mutation must not fall back to load + save.
    fn compare_and_save_codex(
        &self,
        _expected: &CodexCredentials,
        _replacement: &CodexCredentials,
    ) -> Result<bool, CoreError> {
        Err(CoreError::Io {
            path: self
                .auth_dir()
                .unwrap_or(Path::new(""))
                .join(CODEX_AUTH_FILENAME),
            source: io::Error::new(
                ErrorKind::Unsupported,
                "atomic Codex auth update unavailable",
            ),
        })
    }
    fn clear_codex(&self) -> Result<(), CoreError>;
    fn load_ollama(&self) -> Result<Option<OllamaCredentials>, CoreError>;
    fn save_ollama(&self, creds: &OllamaCredentials) -> Result<(), CoreError>;
    fn clear_ollama(&self) -> Result<(), CoreError>;
    fn load_openrouter(&self) -> Result<Option<OpenRouterCredentials>, CoreError>;
    fn save_openrouter(&self, creds: &OpenRouterCredentials) -> Result<(), CoreError>;
    fn clear_openrouter(&self) -> Result<(), CoreError>;
    fn load_opencode_go(&self) -> Result<Option<OpenCodeGoCredentials>, CoreError> {
        Ok(None)
    }
    /// Cheap change marker of the stored OpenCode Go key (file metadata stamp), letting
    /// callers cache the key and skip re-reading it until it changes. `None` means the store
    /// has no cheap change detection and must be re-read on every lookup.
    fn opencode_go_stamp(&self) -> Option<FileStamp> {
        None
    }
    fn save_opencode_go(&self, _creds: &OpenCodeGoCredentials) -> Result<(), CoreError> {
        Err(CoreError::InvalidAuthCredentials {
            reason: "this credential store does not support OpenCode Go keys".to_string(),
        })
    }
    fn clear_opencode_go(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_grok_build(&self) -> Result<Option<GrokBuildCredentials>, CoreError> {
        Ok(None)
    }
    fn save_grok_build(&self, _creds: &GrokBuildCredentials) -> Result<(), CoreError> {
        Err(CoreError::InvalidAuthCredentials {
            reason: "this credential store does not support Grok Build keys".to_string(),
        })
    }
    fn clear_grok_build(&self) -> Result<(), CoreError> {
        Ok(())
    }
}

/// Filesystem-backed `AuthStore` persisting provider secrets under `<config_dir>/auth/`
/// with `0700` directory and `0600` atomic regular files.
#[derive(Debug, Clone)]
pub struct FileAuthStore {
    auth_dir: PathBuf,
}

impl FileAuthStore {
    pub fn new(auth_dir: PathBuf) -> Result<Self, CoreError> {
        fs_safe::validate_path(&auth_dir)?;
        Ok(Self { auth_dir })
    }

    pub fn for_config_path(config_path: &Path) -> Result<Self, CoreError> {
        let auth_dir = auth_dir_for_config_path(config_path)?;
        Self::new(auth_dir)
    }

    pub fn gemini_path(&self) -> PathBuf {
        self.auth_dir.join(GEMINI_AUTH_FILENAME)
    }

    pub fn codex_path(&self) -> PathBuf {
        self.auth_dir.join(CODEX_AUTH_FILENAME)
    }

    pub fn ollama_path(&self) -> PathBuf {
        self.auth_dir.join(OLLAMA_AUTH_FILENAME)
    }

    pub fn openrouter_path(&self) -> PathBuf {
        self.auth_dir.join(OPENROUTER_AUTH_FILENAME)
    }

    pub fn opencode_go_path(&self) -> PathBuf {
        self.auth_dir
            .join(crate::opencode_go::OPENCODE_GO_AUTH_FILENAME)
    }

    pub fn grok_build_path(&self) -> PathBuf {
        self.auth_dir.join(GROK_BUILD_AUTH_FILENAME)
    }

    pub fn inspect_opencode_go_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(
            &self.auth_dir,
            crate::opencode_go::OPENCODE_GO_AUTH_FILENAME,
        )
    }

    pub fn codex_refresh_lock_path(&self) -> PathBuf {
        self.auth_dir.join(CODEX_REFRESH_LOCK_FILENAME)
    }

    fn write_codex_locked(&self, creds: &CodexCredentials) -> Result<(), CoreError> {
        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');
        fs_safe::write_atomic(&self.codex_path(), payload.as_bytes(), AUTH_WRITE_OPTIONS)?;
        Ok(())
    }

    pub fn inspect_gemini_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, GEMINI_AUTH_FILENAME)
    }

    pub fn inspect_codex_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, CODEX_AUTH_FILENAME)
    }

    pub fn inspect_ollama_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, OLLAMA_AUTH_FILENAME)
    }

    pub fn inspect_openrouter_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, OPENROUTER_AUTH_FILENAME)
    }

    pub fn inspect_grok_build_stamp(&self) -> FileStamp {
        inspect_auth_file_stamp(&self.auth_dir, GROK_BUILD_AUTH_FILENAME)
    }

    pub fn load_gemini_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<GeminiCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.gemini_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = GeminiCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, creds))
    }

    pub fn load_codex_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<CodexCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.codex_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = CodexCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, Some(creds)))
    }

    pub fn load_ollama_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<OllamaCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.ollama_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = OllamaCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, creds))
    }

    pub fn load_openrouter_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<OpenRouterCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.openrouter_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = OpenRouterCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, creds))
    }

    pub fn load_grok_build_with_stamp(
        &self,
    ) -> Result<(FileStamp, Option<GrokBuildCredentials>), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok((FileStamp::Missing, None));
        }
        let path = self.grok_build_path();
        let stamp = fs_safe::inspect_file_stamp(&path);
        let Some(bytes) =
            fs_safe::read_verified_bytes_for_stamp(&path, &stamp, MAX_AUTH_FILE_BYTES)?
        else {
            return Ok((FileStamp::Missing, None));
        };
        let creds = GrokBuildCredentials::from_json_bytes(&bytes, &path)?;
        Ok((stamp, creds))
    }
}

impl AuthStore for FileAuthStore {
    fn auth_dir(&self) -> Option<&Path> {
        Some(&self.auth_dir)
    }

    fn load_gemini(&self) -> Result<Option<GeminiCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.gemini_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        GeminiCredentials::from_json_str(&raw, &path)
    }

    fn save_gemini(&self, creds: &GeminiCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        fs_safe::inspect_existing_dir(&self.auth_dir)?;

        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic(&self.gemini_path(), payload.as_bytes(), AUTH_WRITE_OPTIONS)?;
        Ok(())
    }

    fn clear_gemini(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.gemini_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn load_codex(&self) -> Result<Option<CodexCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.codex_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        CodexCredentials::from_json_str(&raw, &path).map(Some)
    }

    fn save_codex(&self, creds: &CodexCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let _lock = CodexMutationLock::acquire(&self.auth_dir)?;
        self.write_codex_locked(creds)
    }

    fn compare_and_save_codex(
        &self,
        expected: &CodexCredentials,
        replacement: &CodexCredentials,
    ) -> Result<bool, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(false);
        }
        let _lock = CodexMutationLock::acquire(&self.auth_dir)?;
        if self.load_codex()?.as_ref() != Some(expected) {
            return Ok(false);
        }
        replacement.validate()?;
        self.write_codex_locked(replacement)?;
        Ok(true)
    }

    fn clear_codex(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let _lock = CodexMutationLock::acquire(&self.auth_dir)?;
        let path = self.codex_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn load_ollama(&self) -> Result<Option<OllamaCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.ollama_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        OllamaCredentials::from_json_str(&raw, &path)
    }

    fn save_ollama(&self, creds: &OllamaCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        fs_safe::inspect_existing_dir(&self.auth_dir)?;

        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic(&self.ollama_path(), payload.as_bytes(), AUTH_WRITE_OPTIONS)?;
        Ok(())
    }

    fn opencode_go_stamp(&self) -> Option<FileStamp> {
        Some(self.inspect_opencode_go_stamp())
    }

    fn load_opencode_go(&self) -> Result<Option<OpenCodeGoCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.opencode_go_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        OpenCodeGoCredentials::from_json_str(&raw, &path)
    }

    fn save_opencode_go(&self, creds: &OpenCodeGoCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        fs_safe::inspect_existing_dir(&self.auth_dir)?;
        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');
        fs_safe::write_atomic(
            &self.opencode_go_path(),
            payload.as_bytes(),
            AUTH_WRITE_OPTIONS,
        )?;
        Ok(())
    }

    fn clear_opencode_go(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.opencode_go_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn clear_ollama(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.ollama_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn load_openrouter(&self) -> Result<Option<OpenRouterCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.openrouter_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        OpenRouterCredentials::from_json_str(&raw, &path)
    }

    fn save_openrouter(&self, creds: &OpenRouterCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        fs_safe::inspect_existing_dir(&self.auth_dir)?;

        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic(
            &self.openrouter_path(),
            payload.as_bytes(),
            AUTH_WRITE_OPTIONS,
        )?;
        Ok(())
    }

    fn clear_openrouter(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.openrouter_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }

    fn load_grok_build(&self) -> Result<Option<GrokBuildCredentials>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(None);
        }
        let path = self.grok_build_path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AUTH_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(None);
        };
        GrokBuildCredentials::from_json_str(&raw, &path)
    }

    fn save_grok_build(&self, creds: &GrokBuildCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        fs_safe::inspect_existing_dir(&self.auth_dir)?;

        let mut payload =
            serde_json::to_string_pretty(creds).map_err(|err| CoreError::SerializeAuth {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic(
            &self.grok_build_path(),
            payload.as_bytes(),
            AUTH_WRITE_OPTIONS,
        )?;
        Ok(())
    }

    fn clear_grok_build(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.auth_dir)?.is_none() {
            return Ok(());
        }
        let path = self.grok_build_path();
        if fs_safe::inspect_regular_file_if_exists(&path, None)?.is_none() {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(CoreError::Io { path, source }),
        }
    }
}

/// In-memory `AuthStore` for fast hermetic unit tests.
#[derive(Debug, Default)]
pub struct MemoryAuthStore {
    gemini: RwLock<Option<GeminiCredentials>>,
    codex: RwLock<Option<CodexCredentials>>,
    ollama: RwLock<Option<OllamaCredentials>>,
    openrouter: RwLock<Option<OpenRouterCredentials>>,
    opencode_go: RwLock<Option<OpenCodeGoCredentials>>,
    grok_build: RwLock<Option<GrokBuildCredentials>>,
}

impl MemoryAuthStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_gemini_key(api_key: ApiKey) -> Self {
        Self {
            gemini: RwLock::new(Some(GeminiCredentials::new(api_key))),
            ..Self::default()
        }
    }

    pub fn with_codex_credentials(creds: CodexCredentials) -> Self {
        Self {
            codex: RwLock::new(Some(creds)),
            ..Self::default()
        }
    }

    pub fn with_ollama_key(api_key: SecretString) -> Self {
        Self {
            ollama: RwLock::new(Some(OllamaCredentials::new(api_key))),
            ..Self::default()
        }
    }

    pub fn with_ollama_credentials(creds: OllamaCredentials) -> Self {
        Self {
            ollama: RwLock::new(Some(creds)),
            ..Self::default()
        }
    }

    pub fn with_openrouter_key(api_key: SecretString) -> Self {
        Self {
            openrouter: RwLock::new(Some(OpenRouterCredentials::new(api_key))),
            ..Self::default()
        }
    }

    pub fn with_openrouter_credentials(creds: OpenRouterCredentials) -> Self {
        Self {
            openrouter: RwLock::new(Some(creds)),
            ..Self::default()
        }
    }

    pub fn with_grok_build_key(api_key: SecretString) -> Self {
        Self {
            grok_build: RwLock::new(Some(GrokBuildCredentials::new(api_key))),
            ..Self::default()
        }
    }

    pub fn with_grok_build_credentials(creds: GrokBuildCredentials) -> Self {
        Self {
            grok_build: RwLock::new(Some(creds)),
            ..Self::default()
        }
    }
}

impl AuthStore for MemoryAuthStore {
    fn auth_dir(&self) -> Option<&Path> {
        None
    }

    fn load_gemini(&self) -> Result<Option<GeminiCredentials>, CoreError> {
        let guard = self.gemini.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_gemini(&self, creds: &GeminiCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.gemini.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn clear_gemini(&self) -> Result<(), CoreError> {
        let mut guard = self.gemini.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    fn load_codex(&self) -> Result<Option<CodexCredentials>, CoreError> {
        let guard = self.codex.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_codex(&self, creds: &CodexCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.codex.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn compare_and_save_codex(
        &self,
        expected: &CodexCredentials,
        replacement: &CodexCredentials,
    ) -> Result<bool, CoreError> {
        let mut guard = self.codex.write().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref() != Some(expected) {
            return Ok(false);
        }
        replacement.validate()?;
        *guard = Some(replacement.clone());
        Ok(true)
    }

    fn clear_codex(&self) -> Result<(), CoreError> {
        let mut guard = self.codex.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    fn load_ollama(&self) -> Result<Option<OllamaCredentials>, CoreError> {
        let guard = self.ollama.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_ollama(&self, creds: &OllamaCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.ollama.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn clear_ollama(&self) -> Result<(), CoreError> {
        let mut guard = self.ollama.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    fn load_openrouter(&self) -> Result<Option<OpenRouterCredentials>, CoreError> {
        let guard = self.openrouter.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_openrouter(&self, creds: &OpenRouterCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.openrouter.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn clear_openrouter(&self) -> Result<(), CoreError> {
        let mut guard = self.openrouter.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    fn load_opencode_go(&self) -> Result<Option<OpenCodeGoCredentials>, CoreError> {
        let guard = self.opencode_go.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_opencode_go(&self, creds: &OpenCodeGoCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.opencode_go.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn clear_opencode_go(&self) -> Result<(), CoreError> {
        let mut guard = self.opencode_go.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }

    fn load_grok_build(&self) -> Result<Option<GrokBuildCredentials>, CoreError> {
        let guard = self.grok_build.read().unwrap_or_else(|e| e.into_inner());
        Ok(guard.clone())
    }

    fn save_grok_build(&self, creds: &GrokBuildCredentials) -> Result<(), CoreError> {
        creds.validate()?;
        let mut guard = self.grok_build.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(creds.clone());
        Ok(())
    }

    fn clear_grok_build(&self) -> Result<(), CoreError> {
        let mut guard = self.grok_build.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
