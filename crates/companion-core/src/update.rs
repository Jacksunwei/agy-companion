use std::cmp::Ordering;
use std::fmt;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode, SymlinkPolicy};

pub const UPDATE_STATE_SCHEMA_VERSION: u32 = 2;
pub const UPDATE_STATE_FILENAME: &str = "update-state.json";
pub const UPDATE_STATE_LOCK_FILENAME: &str = "update-state.lock";
pub const UPDATE_CHECK_LOCK_FILENAME: &str = "update-check.lock";
pub const MAX_UPDATE_STATE_BYTES: u64 = 64 * 1024;
pub const MAX_ETAG_BYTES: usize = 256;
pub const INSTALL_CHANNEL_ENV_VAR: &str = "AGY_COMPANION_INSTALL_CHANNEL";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InstallChannel {
    Npx,
    Uvx,
    #[default]
    Direct,
    Local,
}

impl InstallChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Npx => "npx",
            Self::Uvx => "uvx",
            Self::Direct => "direct",
            Self::Local => "local",
        }
    }

    pub const fn preferred_upgrade_runners(self) -> &'static [Self] {
        match self {
            Self::Npx => &[Self::Npx],
            Self::Uvx => &[Self::Uvx],
            Self::Direct | Self::Local => &[Self::Npx, Self::Uvx],
        }
    }

    pub const fn supports_one_click(self) -> bool {
        !self.preferred_upgrade_runners().is_empty()
    }

    pub const fn fallback_command(self) -> &'static str {
        match self {
            Self::Npx | Self::Direct | Self::Local => "npx -y agy-companion@latest install",
            Self::Uvx => "uvx --refresh agy-companion install",
        }
    }
}

impl fmt::Display for InstallChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for InstallChannel {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("npx") {
            Ok(Self::Npx)
        } else if trimmed.eq_ignore_ascii_case("uvx") {
            Ok(Self::Uvx)
        } else if trimmed.eq_ignore_ascii_case("direct") {
            Ok(Self::Direct)
        } else if trimmed.eq_ignore_ascii_case("local") {
            Ok(Self::Local)
        } else {
            Err(CoreError::InvalidField {
                field: "install_channel".to_string(),
                reason: format!(
                    "unsupported install channel '{s}' (expected npx, uvx, direct, or local)"
                ),
            })
        }
    }
}

fn normalize_path_hint(raw: &str) -> String {
    raw.replace('\\', "/").to_ascii_lowercase()
}

fn has_local_cargo_target_hint(normalized: &str) -> bool {
    let segments: Vec<&str> = normalized.split('/').collect();
    segments
        .windows(2)
        .any(|w| w[0] == "target" && matches!(w[1], "debug" | "release"))
}

fn has_uvx_archive_hint(raw: &str) -> bool {
    let normalized = normalize_path_hint(raw);
    normalized.starts_with("uv/archive-v")
        || normalized.contains("/uv/archive-v")
        || normalized.starts_with("uv/cache/archive-v")
        || normalized.contains("/uv/cache/archive-v")
}

fn has_npx_path_hint(normalized: &str) -> bool {
    normalized
        .split('/')
        .any(|segment| segment == "_npx" || segment == "node_modules")
}

/// Infers the runtime install channel when `update-state.json` is absent.
///
/// Precedence:
/// 1. Explicit valid `env_channel` (`AGY_COMPANION_INSTALL_CHANNEL`)
/// 2. `Local` if `current_exe` resides under `target/{debug,release}`
/// 3. `Uvx` if `current_exe` or `virtual_env` contains `uv/archive-v` or `uv/cache/archive-v`
/// 4. `Npx` if `current_exe` contains `_npx`/`node_modules` or non-empty `npm_execpath`
/// 5. `Direct` fallback (never blindly defaults to `Npx`)
pub fn infer_runtime_install_channel(
    env_channel: Option<&str>,
    current_exe: Option<&Path>,
    virtual_env: Option<&str>,
    npm_execpath: Option<&str>,
) -> InstallChannel {
    if let Some(raw) = env_channel
        && let Ok(channel) = raw.parse::<InstallChannel>()
    {
        return channel;
    }

    let exe_str = current_exe.map(|p| p.to_string_lossy());
    let exe_norm = exe_str.as_deref().map(normalize_path_hint);

    if exe_norm.as_deref().is_some_and(has_local_cargo_target_hint) {
        return InstallChannel::Local;
    }

    if exe_str.as_deref().is_some_and(has_uvx_archive_hint)
        || virtual_env.is_some_and(has_uvx_archive_hint)
    {
        return InstallChannel::Uvx;
    }

    if exe_norm.as_deref().is_some_and(has_npx_path_hint)
        || npm_execpath.is_some_and(|v| !v.trim().is_empty())
    {
        return InstallChannel::Npx;
    }

    InstallChannel::Direct
}

/// Validates and trims an HTTP `ETag` header value for safe `If-None-Match` persistence.
///
/// Rejects empty values, any control character (`< 0x20` or `0x7F`), non-ASCII bytes,
/// and values exceeding `MAX_ETAG_BYTES` (256 bytes).
pub fn sanitize_etag(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ETAG_BYTES
        || !trimmed.bytes().all(|b| (0x20..=0x7E).contains(&b))
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleaseIdent {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PrereleaseIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PrereleaseIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(n) => write!(f, "{n}"),
            Self::AlphaNumeric(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: Vec<PrereleaseIdent>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let invalid = || CoreError::InvalidField {
            field: "version".to_string(),
            reason: format!(
                "invalid SemVer version '{raw}' (expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-prerelease)"
            ),
        };

        if raw.is_empty() || !raw.is_ascii() {
            return Err(invalid());
        }

        let (core, pre_raw) = match raw.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (raw, None),
        };

        let mut core_parts = core.split('.');
        let major_s = core_parts.next().ok_or_else(invalid)?;
        let minor_s = core_parts.next().ok_or_else(invalid)?;
        let patch_s = core_parts.next().ok_or_else(invalid)?;
        if core_parts.next().is_some() {
            return Err(invalid());
        }

        let major = parse_strict_numeric_ident(major_s).ok_or_else(invalid)?;
        let minor = parse_strict_numeric_ident(minor_s).ok_or_else(invalid)?;
        let patch = parse_strict_numeric_ident(patch_s).ok_or_else(invalid)?;

        let mut prerelease = Vec::new();
        if let Some(pre) = pre_raw {
            if pre.is_empty() {
                return Err(invalid());
            }
            for ident in pre.split('.') {
                if ident.is_empty()
                    || !ident
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(invalid());
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    let num = parse_strict_numeric_ident(ident).ok_or_else(invalid)?;
                    prerelease.push(PrereleaseIdent::Numeric(num));
                } else {
                    prerelease.push(PrereleaseIdent::AlphaNumeric(ident.to_string()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }

    pub fn prerelease(&self) -> &[PrereleaseIdent] {
        &self.prerelease
    }
}

fn parse_strict_numeric_ident(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse::<u64>().ok()
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| {
                // Per SemVer 2.0.0: a normal version has higher precedence than a pre-release
                // version with the same MAJOR.MINOR.PATCH (false < true).
                self.prerelease.is_empty().cmp(&other.prerelease.is_empty())
            })
            .then_with(|| self.prerelease.cmp(&other.prerelease))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for SemVer {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (idx, ident) in self.prerelease.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{ident}")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeOutcome {
    Upgrading,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LastUpgradeRecord {
    pub target_version: String,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    pub outcome: UpgradeOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckBackoffKind {
    TransientOffline,
    UpstreamError,
    RateLimited,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateStateV1 {
    schema_version: u32,
    install_channel: InstallChannel,
    #[serde(default)]
    checked_at_ms: Option<u64>,
    #[serde(default)]
    latest_version: Option<String>,
    #[serde(default)]
    last_upgrade: Option<LastUpgradeRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateState {
    pub schema_version: u32,
    pub install_channel: InstallChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag_channel: Option<InstallChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_kind: Option<CheckBackoffKind>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub consecutive_errors: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_upgrade: Option<LastUpgradeRecord>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self::new(InstallChannel::default())
    }
}

impl UpdateState {
    pub fn new(install_channel: InstallChannel) -> Self {
        Self {
            schema_version: UPDATE_STATE_SCHEMA_VERSION,
            install_channel,
            checked_at_ms: None,
            next_due_at_ms: None,
            latest_version: None,
            etag: None,
            etag_channel: None,
            last_attempt_at_ms: None,
            backoff_until_ms: None,
            backoff_kind: None,
            consecutive_errors: 0,
            last_check_error: None,
            last_upgrade: None,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != UPDATE_STATE_SCHEMA_VERSION {
            return Err(CoreError::InvalidField {
                field: "schema_version".to_string(),
                reason: format!(
                    "unsupported update-state schema version {} (supported: {UPDATE_STATE_SCHEMA_VERSION})",
                    self.schema_version
                ),
            });
        }
        if let Some(ref etag) = self.etag
            && sanitize_etag(etag).as_deref() != Some(etag.as_str())
        {
            return Err(CoreError::InvalidField {
                field: "etag".to_string(),
                reason: format!(
                    "etag must be 1..={MAX_ETAG_BYTES} trimmed printable ASCII bytes without control characters"
                ),
            });
        }
        Ok(())
    }
}

pub fn update_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_STATE_FILENAME)
}

pub fn update_state_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_STATE_LOCK_FILENAME)
}

pub fn update_check_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_CHECK_LOCK_FILENAME)
}

pub fn load_update_state(path: &Path) -> Result<Option<UpdateState>, CoreError> {
    let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_UPDATE_STATE_BYTES,
        SymlinkPolicy::Reject,
    )?
    else {
        return Ok(None);
    };

    let value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|err| CoreError::ParseConfig {
            path: path.to_path_buf(),
            line: err.line(),
            column: err.column(),
        })?;

    let schema_version = value
        .as_object()
        .and_then(|obj| obj.get("schema_version"))
        .and_then(serde_json::Value::as_u64);

    let state = match schema_version {
        Some(1) => {
            let v1: UpdateStateV1 =
                serde_json::from_str(&raw).map_err(|err| CoreError::ParseConfig {
                    path: path.to_path_buf(),
                    line: err.line(),
                    column: err.column(),
                })?;
            debug_assert_eq!(v1.schema_version, 1);
            UpdateState {
                schema_version: UPDATE_STATE_SCHEMA_VERSION,
                install_channel: v1.install_channel,
                checked_at_ms: v1.checked_at_ms,
                next_due_at_ms: None,
                latest_version: v1.latest_version,
                etag: None,
                etag_channel: None,
                last_attempt_at_ms: None,
                backoff_until_ms: None,
                backoff_kind: None,
                consecutive_errors: 0,
                last_check_error: None,
                last_upgrade: v1.last_upgrade,
            }
        }
        Some(v) if v == u64::from(UPDATE_STATE_SCHEMA_VERSION) => {
            serde_json::from_str::<UpdateState>(&raw).map_err(|err| CoreError::ParseConfig {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?
        }
        Some(other) => {
            return Err(CoreError::InvalidField {
                field: "schema_version".to_string(),
                reason: format!(
                    "unsupported update-state schema version {other} (supported: 1 or {UPDATE_STATE_SCHEMA_VERSION})"
                ),
            });
        }
        None => {
            serde_json::from_str::<UpdateState>(&raw).map_err(|err| CoreError::ParseConfig {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?
        }
    };
    state.validate()?;
    Ok(Some(state))
}

/// Best-effort extraction of `install_channel` from an unreadable, future-version, or
/// partially corrupt `update-state.json` so rollback/recovery preserves the user's channel.
///
/// Always fails closed on `SymlinkRejected`, `NotRegularFile`, oversized files, and
/// path-validation errors per S6.
pub fn extract_install_channel_best_effort(
    path: &Path,
) -> Result<Option<InstallChannel>, CoreError> {
    let raw = match fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_UPDATE_STATE_BYTES,
        SymlinkPolicy::Reject,
    ) {
        Ok(Some((raw, _meta))) => raw,
        Ok(None) => return Ok(None),
        Err(FsError::InvalidUtf8 { .. }) => return Ok(None),
        Err(err) => return Err(CoreError::Fs(err)),
    };

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
        let parsed = value
            .as_object()
            .and_then(|obj| obj.get("install_channel"))
            .and_then(serde_json::Value::as_str)
            .and_then(|s| s.parse::<InstallChannel>().ok());
        return Ok(parsed);
    }

    Ok(extract_install_channel_lexical(&raw))
}

fn extract_install_channel_lexical(raw: &str) -> Option<InstallChannel> {
    const KEY: &str = "\"install_channel\"";
    let mut search_from = 0usize;
    while let Some(rel) = raw[search_from..].find(KEY) {
        let after_key = search_from + rel + KEY.len();
        let rest = raw[after_key..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val_part = after_colon.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(after_quote) = val_part.strip_prefix('"')
                && let Some(end_quote) = after_quote.find('"')
            {
                let candidate = &after_quote[..end_quote];
                if let Ok(channel) = candidate.parse::<InstallChannel>() {
                    return Some(channel);
                }
            }
        }
        search_from = after_key;
    }
    None
}

pub fn save_update_state(path: &Path, state: &UpdateState) -> Result<(), CoreError> {
    state.validate()?;
    let mut payload =
        serde_json::to_string_pretty(state).map_err(|err| CoreError::SerializeConfig {
            reason: err.to_string(),
        })?;
    payload.push('\n');
    fs_safe::write_atomic_secure(path, payload.as_bytes())?;
    Ok(())
}

/// Exclusive cross-process advisory lock over `<data_dir>/update-state.lock` (`0600`)
/// serializing atomic read-merge-write persistence of `update-state.json`.
///
/// `Drop` explicitly unlocks the open file description before closing the descriptor so
/// concurrently spawning child processes cannot keep the `flock(2)` lock held across
/// `fork()`/`exec()`. The lock file is intentionally never unlinked on drop to avoid
/// classic flock-unlink inode races.
#[derive(Debug)]
pub struct UpdateStateLock {
    file: File,
    path: PathBuf,
}

impl UpdateStateLock {
    pub fn acquire(data_dir: &Path) -> Result<Self, CoreError> {
        let (file, lock_path) = open_update_lock_file(data_dir, UPDATE_STATE_LOCK_FILENAME)?;
        file.lock().map_err(|source| CoreError::Io {
            path: lock_path.clone(),
            source,
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>, CoreError> {
        let (file, lock_path) = open_update_lock_file(data_dir, UPDATE_STATE_LOCK_FILENAME)?;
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

impl Drop for UpdateStateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Non-blocking cross-process advisory lock over `<data_dir>/update-check.lock` (`0600`)
/// deduplicating concurrent background registry checks across sibling Antigravity windows.
///
/// Always acquire `UpdateCheckLock` before `UpdateStateLock` when holding both.
/// `Drop` explicitly unlocks the open file description and never unlinks the lock file.
#[derive(Debug)]
pub struct UpdateCheckLock {
    file: File,
    path: PathBuf,
}

impl UpdateCheckLock {
    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>, CoreError> {
        let (file, lock_path) = open_update_lock_file(data_dir, UPDATE_CHECK_LOCK_FILENAME)?;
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

impl Drop for UpdateCheckLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_update_lock_file(data_dir: &Path, filename: &str) -> Result<(File, PathBuf), CoreError> {
    fs_safe::validate_path(data_dir)?;
    fs_safe::inspect_existing_dir(data_dir)?;
    fs_safe::ensure_dir_no_symlink(data_dir, 0o700)?;

    let lock_path = data_dir.join(filename);
    let (file, _meta) =
        fs_safe::open_verified_regular_file_0600(&lock_path, OpenRegularMode::ReadWriteCreate)?;
    Ok((file, lock_path))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::fs_safe::FsError;

    #[test]
    fn install_channel_helpers_serde_and_from_str() {
        assert_eq!(InstallChannel::default(), InstallChannel::Direct);
        assert_eq!(InstallChannel::Npx.as_str(), "npx");
        assert_eq!(InstallChannel::Uvx.as_str(), "uvx");
        assert_eq!(InstallChannel::Direct.as_str(), "direct");
        assert_eq!(InstallChannel::Local.as_str(), "local");
        assert_eq!(InstallChannel::Npx.to_string(), "npx");
        assert_eq!(InstallChannel::Uvx.to_string(), "uvx");
        assert_eq!(InstallChannel::Direct.to_string(), "direct");
        assert_eq!(InstallChannel::Local.to_string(), "local");

        assert_eq!(
            InstallChannel::Npx.preferred_upgrade_runners(),
            &[InstallChannel::Npx]
        );
        assert_eq!(
            InstallChannel::Uvx.preferred_upgrade_runners(),
            &[InstallChannel::Uvx]
        );
        assert_eq!(
            InstallChannel::Direct.preferred_upgrade_runners(),
            &[InstallChannel::Npx, InstallChannel::Uvx]
        );
        assert_eq!(
            InstallChannel::Local.preferred_upgrade_runners(),
            &[InstallChannel::Npx, InstallChannel::Uvx]
        );

        assert!(InstallChannel::Npx.supports_one_click());
        assert!(InstallChannel::Uvx.supports_one_click());
        assert!(InstallChannel::Direct.supports_one_click());
        assert!(InstallChannel::Local.supports_one_click());

        assert_eq!(
            InstallChannel::Npx.fallback_command(),
            "npx -y agy-companion@latest install"
        );
        assert_eq!(
            InstallChannel::Uvx.fallback_command(),
            "uvx --refresh agy-companion install"
        );
        assert_eq!(
            InstallChannel::Direct.fallback_command(),
            "npx -y agy-companion@latest install"
        );
        assert_eq!(
            InstallChannel::Local.fallback_command(),
            "npx -y agy-companion@latest install"
        );

        assert_eq!(
            "npx".parse::<InstallChannel>().unwrap(),
            InstallChannel::Npx
        );
        assert_eq!(
            "NPX".parse::<InstallChannel>().unwrap(),
            InstallChannel::Npx
        );
        assert_eq!(
            "  uvx  ".parse::<InstallChannel>().unwrap(),
            InstallChannel::Uvx
        );
        assert_eq!(
            "UvX".parse::<InstallChannel>().unwrap(),
            InstallChannel::Uvx
        );
        assert_eq!(
            "direct".parse::<InstallChannel>().unwrap(),
            InstallChannel::Direct
        );
        assert_eq!(
            "  DIRECT ".parse::<InstallChannel>().unwrap(),
            InstallChannel::Direct
        );
        assert_eq!(
            "local".parse::<InstallChannel>().unwrap(),
            InstallChannel::Local
        );
        assert_eq!(
            "LoCaL".parse::<InstallChannel>().unwrap(),
            InstallChannel::Local
        );
        for bad in ["", "   ", "brew", "cargo", "pip", "npm"] {
            assert!(
                bad.parse::<InstallChannel>().is_err(),
                "expected error for '{bad}'"
            );
        }

        for (variant, json) in [
            (InstallChannel::Npx, "\"npx\""),
            (InstallChannel::Uvx, "\"uvx\""),
            (InstallChannel::Direct, "\"direct\""),
            (InstallChannel::Local, "\"local\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<InstallChannel>(json).unwrap(),
                variant
            );
        }
        assert!(serde_json::from_str::<InstallChannel>("\"brew\"").is_err());
    }

    #[test]
    fn infer_runtime_install_channel_precedence_and_cross_platform_paths() {
        // 1. Explicit env_channel wins over everything else.
        assert_eq!(
            infer_runtime_install_channel(
                Some("uvx"),
                Some(Path::new("/repo/target/debug/agy-companion")),
                None,
                Some("/usr/local/lib/node_modules/npm/bin/npm-cli.js"),
            ),
            InstallChannel::Uvx
        );
        assert_eq!(
            infer_runtime_install_channel(Some("  LOCAL "), None, None, None),
            InstallChannel::Local
        );
        // Invalid env_channel is ignored and falls through.
        assert_eq!(
            infer_runtime_install_channel(
                Some("brew"),
                Some(Path::new("/repo/target/release/agy-companion")),
                None,
                None,
            ),
            InstallChannel::Local
        );

        // 2. Local cargo target/{debug,release} beats uvx/npx hints.
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new(
                    "/home/dev/agy-companion/target/debug/agy-companion"
                )),
                Some("/home/dev/.cache/uv/archive-v0/abc"),
                Some("/usr/bin/npm"),
            ),
            InstallChannel::Local
        );
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new(
                    r"C:\src\agy-companion\target\release\agy-companion.exe"
                )),
                None,
                None,
            ),
            InstallChannel::Local
        );
        // Unrelated substring like my-target/debug-tools does not falsely trigger Local.
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new("/opt/my-target/debug-tools/agy-companion")),
                None,
                None,
            ),
            InstallChannel::Direct
        );

        // 3. Uvx archive hints on exe or VIRTUAL_ENV.
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new(
                    "/home/u/.cache/uv/archive-v0/xyz/bin/agy-companion"
                )),
                None,
                Some("/usr/bin/npm"),
            ),
            InstallChannel::Uvx
        );
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new("/usr/local/bin/agy-companion")),
                Some(r"C:\Users\u\AppData\Local\uv\cache\archive-v0\xyz"),
                None,
            ),
            InstallChannel::Uvx
        );

        // 4. Npx path hints (_npx, node_modules) or non-empty npm_execpath.
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new(
                    "/home/u/.npm/_npx/1234/node_modules/.bin/agy-companion"
                )),
                None,
                None,
            ),
            InstallChannel::Npx
        );
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new(
                    r"C:\Users\u\AppData\Roaming\npm\node_modules\agy-companion\bin\agy-companion.exe"
                )),
                None,
                None,
            ),
            InstallChannel::Npx
        );
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new("/usr/local/bin/agy-companion")),
                None,
                Some("/usr/local/lib/node_modules/npm/bin/npm-cli.js"),
            ),
            InstallChannel::Npx
        );
        // Whitespace-only npm_execpath does not trigger Npx.
        assert_eq!(
            infer_runtime_install_channel(
                None,
                Some(Path::new("/usr/local/bin/agy-companion")),
                None,
                Some("   "),
            ),
            InstallChannel::Direct
        );

        // 5. Fallback to Direct.
        assert_eq!(
            infer_runtime_install_channel(None, None, None, None),
            InstallChannel::Direct
        );
    }

    #[test]
    fn sanitize_etag_enforces_ascii_printable_length_and_no_control_chars() {
        assert_eq!(sanitize_etag("\"abc123\""), Some("\"abc123\"".to_string()));
        assert_eq!(
            sanitize_etag("  W/\"v1-etag\"  "),
            Some("W/\"v1-etag\"".to_string())
        );
        let max_len = "a".repeat(MAX_ETAG_BYTES);
        assert_eq!(sanitize_etag(&max_len), Some(max_len));

        for bad in [
            "",
            "   ",
            "\"abc\"\r\nX-Inject: 1",
            "\"abc\"\n",
            "\"abc\"\0",
            "\"abc\"\t",
            "\"abc\"\x7f",
            "\"étag\"",
            &"a".repeat(MAX_ETAG_BYTES + 1),
        ] {
            assert_eq!(sanitize_etag(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn semver_ordering_and_prerelease_semantics() {
        let v_0_1_2: SemVer = "0.1.2".parse().unwrap();
        let v_0_1_3_dev_0: SemVer = "0.1.3-dev.0".parse().unwrap();
        let v_0_1_3_dev_2: SemVer = "0.1.3-dev.2".parse().unwrap();
        let v_0_1_3_dev_10: SemVer = "0.1.3-dev.10".parse().unwrap();
        let v_0_1_3: SemVer = "0.1.3".parse().unwrap();
        let v_0_2_0: SemVer = "0.2.0".parse().unwrap();
        let v_1_0_0_alpha: SemVer = "1.0.0-alpha".parse().unwrap();
        let v_1_0_0_alpha_1: SemVer = "1.0.0-alpha.1".parse().unwrap();
        let v_1_0_0_alpha_beta: SemVer = "1.0.0-alpha.beta".parse().unwrap();
        let v_1_0_0_beta: SemVer = "1.0.0-beta".parse().unwrap();
        let v_1_0_0_1: SemVer = "1.0.0-1".parse().unwrap();
        let v_1_0_0: SemVer = "1.0.0".parse().unwrap();

        assert!(!v_0_1_2.is_prerelease());
        assert!(v_0_1_3_dev_2.is_prerelease());
        assert!(!v_0_1_3.is_prerelease());

        // Core dev-build reminder invariants
        assert!(v_0_1_2 < v_0_1_3_dev_2);
        assert!(v_0_1_3_dev_2 < v_0_1_3);
        assert!(v_0_1_3_dev_0 < v_0_1_3_dev_2);
        assert!(v_0_1_3_dev_2 < v_0_1_3_dev_10);
        assert!(v_0_1_3_dev_10 < v_0_1_3);
        assert!(v_0_1_3 < v_0_2_0);

        // General SemVer 2.0.0 prerelease precedence
        assert!(v_1_0_0_1 < v_1_0_0_alpha);
        assert!(v_1_0_0_alpha < v_1_0_0_alpha_1);
        assert!(v_1_0_0_alpha_1 < v_1_0_0_alpha_beta);
        assert!(v_1_0_0_alpha_beta < v_1_0_0_beta);
        assert!(v_1_0_0_beta < v_1_0_0);

        // Display round-trip
        assert_eq!(v_0_1_3.to_string(), "0.1.3");
        assert_eq!(v_0_1_3_dev_2.to_string(), "0.1.3-dev.2");
        assert_eq!(v_1_0_0_alpha_1.to_string(), "1.0.0-alpha.1");
    }

    #[test]
    fn semver_rejects_invalid_inputs() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-dev.",
            "1.2.3-.dev",
            "1.2.3-dev..1",
            "1.2.3-dev.01",
            "1.2.3+build.1",
            "1.2.3 ",
            " 1.2.3",
            "1.2.3\n",
            "1.2.3-dev_1",
            "a.b.c",
        ] {
            assert!(
                SemVer::parse(bad).is_err(),
                "expected SemVer::parse to reject '{bad}'"
            );
        }
    }

    #[test]
    fn update_state_v2_round_trip_v1_migration_deny_unknown_fields_and_symlink_rejection() {
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        let path = update_state_path(&data_dir);
        assert_eq!(path, data_dir.join("update-state.json"));

        // Missing file returns Ok(None)
        assert_eq!(load_update_state(&path).expect("load missing"), None);

        let state = UpdateState {
            schema_version: UPDATE_STATE_SCHEMA_VERSION,
            install_channel: InstallChannel::Uvx,
            checked_at_ms: Some(1_760_000_000_000),
            next_due_at_ms: Some(1_760_003_600_000),
            latest_version: Some("0.2.0".to_string()),
            etag: Some("W/\"etag-1\"".to_string()),
            etag_channel: Some(InstallChannel::Uvx),
            last_attempt_at_ms: Some(1_760_000_000_000),
            backoff_until_ms: Some(1_760_000_900_000),
            backoff_kind: Some(CheckBackoffKind::TransientOffline),
            consecutive_errors: 2,
            last_check_error: Some("dns lookup failed".to_string()),
            last_upgrade: Some(LastUpgradeRecord {
                target_version: "0.2.0".to_string(),
                started_at_ms: 1_760_000_000_100,
                finished_at_ms: Some(1_760_000_005_000),
                outcome: UpgradeOutcome::Succeeded,
                error: None,
            }),
        };
        save_update_state(&path, &state).expect("save update state");
        let loaded = load_update_state(&path)
            .expect("load saved")
            .expect("some state");
        assert_eq!(loaded, state);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Transparent v1 -> v2 migration preserves all v1 fields with zero loss
        let v1_json = r#"{
            "schema_version": 1,
            "install_channel": "uvx",
            "checked_at_ms": 1760000000000,
            "latest_version": "0.2.0",
            "last_upgrade": {
                "target_version": "0.2.0",
                "started_at_ms": 1760000000100,
                "finished_at_ms": 1760000005000,
                "outcome": "succeeded"
            }
        }"#;
        fs::write(&path, v1_json).unwrap();
        let migrated = load_update_state(&path)
            .expect("migrate v1")
            .expect("some migrated");
        assert_eq!(migrated.schema_version, UPDATE_STATE_SCHEMA_VERSION);
        assert_eq!(migrated.install_channel, InstallChannel::Uvx);
        assert_eq!(migrated.checked_at_ms, Some(1_760_000_000_000));
        assert_eq!(migrated.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(migrated.next_due_at_ms, None);
        assert_eq!(migrated.etag, None);
        assert_eq!(migrated.etag_channel, None);
        assert_eq!(migrated.consecutive_errors, 0);
        assert_eq!(
            migrated.last_upgrade.as_ref().map(|u| u.outcome),
            Some(UpgradeOutcome::Succeeded)
        );

        // Reject unknown fields on v1, v2, and LastUpgradeRecord (no snooze/skip bloat either)
        for bad_json in [
            r#"{"schema_version":1,"install_channel":"npx","unexpected":true}"#,
            r#"{"schema_version":2,"install_channel":"npx","snooze_until_ms":123}"#,
            r#"{"schema_version":2,"install_channel":"npx","skipped_version":"0.2.0"}"#,
            r#"{"schema_version":2,"install_channel":"npx","last_upgrade":{"target_version":"0.2.0","started_at_ms":1,"outcome":"failed","extra":1}}"#,
        ] {
            fs::write(&path, bad_json).unwrap();
            assert!(
                matches!(load_update_state(&path), Err(CoreError::ParseConfig { .. })),
                "expected ParseConfig for {bad_json}"
            );
        }

        // Reject unsupported schema_version (e.g. 0 or future v3)
        for unsupported in [
            r#"{"schema_version":0,"install_channel":"npx"}"#,
            r#"{"schema_version":3,"install_channel":"npx"}"#,
        ] {
            fs::write(&path, unsupported).unwrap();
            assert!(
                matches!(
                    load_update_state(&path),
                    Err(CoreError::InvalidField { ref field, .. }) if field == "schema_version"
                ),
                "expected InvalidField(schema_version) for {unsupported}"
            );
        }

        // Reject invalid etag on disk (control chars / > 256 bytes)
        fs::write(
            &path,
            r#"{"schema_version":2,"install_channel":"direct","etag":"\"bad\"\r\nInject: 1"}"#,
        )
        .unwrap();
        assert!(matches!(
            load_update_state(&path),
            Err(CoreError::InvalidField { ref field, .. }) if field == "etag"
        ));

        // Reject oversized file (> 64 KiB)
        let big = vec![b' '; (MAX_UPDATE_STATE_BYTES as usize) + 1];
        fs::write(&path, big).unwrap();
        assert!(matches!(
            load_update_state(&path),
            Err(CoreError::Fs(FsError::SizeLimitExceeded { .. }))
        ));

        // Reject symlinked update-state.json on load and save
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = temp.path().join("real.json");
            fs::write(&real, r#"{"schema_version":2,"install_channel":"npx"}"#).unwrap();
            let link = data_dir.join("symlink-state.json");
            symlink(&real, &link).unwrap();
            assert!(matches!(
                load_update_state(&link),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
            assert!(matches!(
                save_update_state(&link, &UpdateState::default()),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
        }
    }

    #[test]
    fn extract_install_channel_best_effort_recovers_future_and_corrupt_and_fails_closed_on_symlinks()
     {
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let path = update_state_path(&data_dir);

        // Missing file -> Ok(None)
        assert_eq!(extract_install_channel_best_effort(&path).unwrap(), None);

        // Future schema v3 with unknown fields -> recovers channel cleanly
        fs::write(
            &path,
            r#"{"schema_version":3,"install_channel":"uvx","future_flag":true}"#,
        )
        .unwrap();
        assert_eq!(
            extract_install_channel_best_effort(&path).unwrap(),
            Some(InstallChannel::Uvx)
        );

        // Truncated / partially corrupt JSON -> lexical fallback recovers channel
        fs::write(
            &path,
            r#"{"schema_version":2, "install_channel" : "local", "checked_at_ms": 123"#,
        )
        .unwrap();
        assert_eq!(
            extract_install_channel_best_effort(&path).unwrap(),
            Some(InstallChannel::Local)
        );

        // Invalid UTF-8 bytes -> Ok(None) (corrupt file, not symlink/FIFO)
        fs::write(&path, [0xffu8, 0xfe, 0x00, 0x01]).unwrap();
        assert_eq!(extract_install_channel_best_effort(&path).unwrap(), None);

        // Oversized file -> fails closed
        let big = vec![b' '; (MAX_UPDATE_STATE_BYTES as usize) + 1];
        fs::write(&path, big).unwrap();
        assert!(matches!(
            extract_install_channel_best_effort(&path),
            Err(CoreError::Fs(FsError::SizeLimitExceeded { .. }))
        ));

        // Directory instead of regular file -> NotRegularFile fails closed
        let dir_as_file = data_dir.join("dir-state.json");
        fs::create_dir_all(&dir_as_file).unwrap();
        assert!(matches!(
            extract_install_channel_best_effort(&dir_as_file),
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));

        // Symlink -> SymlinkRejected fails closed
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = temp.path().join("real-channel.json");
            fs::write(&real, r#"{"schema_version":2,"install_channel":"uvx"}"#).unwrap();
            let link = data_dir.join("link-state.json");
            symlink(&real, &link).unwrap();
            assert!(matches!(
                extract_install_channel_best_effort(&link),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
        }
    }

    #[test]
    fn update_state_lock_and_check_lock_serialize_enforce_0600_and_reject_symlinks() {
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");

        // UpdateStateLock: exclusive acquisition blocks second thread until dropped and keeps file on disk.
        let lock1 = UpdateStateLock::acquire(&data_dir).expect("acquire state lock");
        let state_lock_path = lock1.path().to_path_buf();
        assert_eq!(state_lock_path, update_state_lock_path(&data_dir));
        assert!(
            UpdateStateLock::try_acquire(&data_dir)
                .expect("try_acquire contended")
                .is_none(),
            "held UpdateStateLock must reject non-blocking try_acquire"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&state_lock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let acquired_second = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&acquired_second);
        let dir_clone = data_dir.clone();
        let waiter = thread::spawn(move || {
            let _lock2 = UpdateStateLock::acquire(&dir_clone).expect("waiter acquire");
            flag.store(true, AtomicOrdering::SeqCst);
        });

        thread::sleep(Duration::from_millis(25));
        assert!(
            !acquired_second.load(AtomicOrdering::SeqCst),
            "waiter must remain blocked while lock1 is held"
        );
        drop(lock1);
        waiter.join().expect("waiter join");
        assert!(acquired_second.load(AtomicOrdering::SeqCst));
        assert!(
            state_lock_path.exists(),
            "UpdateStateLock must never unlink lock file on drop"
        );

        // UpdateCheckLock: non-blocking try_acquire returns None on contention, Some after drop.
        let check1 = UpdateCheckLock::try_acquire(&data_dir)
            .expect("try_acquire check1")
            .expect("acquired check1");
        let check_lock_path = check1.path().to_path_buf();
        assert_eq!(check_lock_path, update_check_lock_path(&data_dir));
        assert!(
            UpdateCheckLock::try_acquire(&data_dir)
                .expect("try_acquire check2 contended")
                .is_none(),
            "contended UpdateCheckLock must return Ok(None)"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&check_lock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(check1);
        assert!(
            check_lock_path.exists(),
            "UpdateCheckLock must never unlink lock file on drop"
        );
        assert!(
            UpdateCheckLock::try_acquire(&data_dir)
                .expect("reacquire check lock")
                .is_some()
        );

        // Symlinked data_dir or symlinked lock file fails closed.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_dir = temp.path().join("sym-data");
            symlink(&data_dir, &sym_dir).unwrap();
            assert!(matches!(
                UpdateStateLock::acquire(&sym_dir),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
            assert!(matches!(
                UpdateCheckLock::try_acquire(&sym_dir),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));

            let victim_dir = temp.path().join("victim-lock-dir");
            fs::create_dir_all(&victim_dir).unwrap();
            let target = temp.path().join("target-file");
            fs::write(&target, "sentinel").unwrap();
            symlink(&target, victim_dir.join(UPDATE_STATE_LOCK_FILENAME)).unwrap();
            symlink(&target, victim_dir.join(UPDATE_CHECK_LOCK_FILENAME)).unwrap();
            assert!(matches!(
                UpdateStateLock::acquire(&victim_dir),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
            assert!(matches!(
                UpdateCheckLock::try_acquire(&victim_dir),
                Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
            ));
        }
    }
}
