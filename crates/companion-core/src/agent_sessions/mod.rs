use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs;
use std::fs::File;
use std::fs::TryLockError;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{
    AgentMode, AgentProviderId, CoreError, MAX_AGENT_MODEL_LEN, validate_agent_token,
};
use crate::fs_safe::{
    self, AtomicWriteOptions, OpenRegularMode, ParentDirPolicy, SymlinkPolicy, TargetFilePolicy,
};

pub const AGENT_SESSIONS_SCHEMA_VERSION: u32 = 1;
pub const AGENT_SESSIONS_FILENAME: &str = "agent-sessions.json";
pub const AGENT_SESSIONS_LOCK_FILENAME: &str = ".agent-sessions.lock";
pub const MAX_AGENT_SESSIONS_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_AGENT_SESSIONS_ENTRIES: usize = 1024;
pub const MAX_AGENT_SESSION_KEY_BYTES: usize = 4096;
pub const MAX_EXTERNAL_SESSION_ID_BYTES: usize = 256;
pub const MAX_AGENT_CWD_BYTES: usize = 4096;

const SESSIONS_WRITE_OPTIONS: AtomicWriteOptions = AtomicWriteOptions {
    file_mode: 0o600,
    dir_mode: 0o700,
    parent_policy: ParentDirPolicy::RejectSymlinkAndTighten,
    target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
};

/// Derives `<runtime_data_dir>/agent-sessions.json`, rejecting invalid/traversal/NUL paths.
pub fn agent_sessions_path(runtime_data_dir: &Path) -> Result<PathBuf, CoreError> {
    fs_safe::validate_path(runtime_data_dir)?;
    Ok(runtime_data_dir.join(AGENT_SESSIONS_FILENAME))
}

/// Derives `<runtime_data_dir>/.agent-sessions.lock`, rejecting invalid/traversal/NUL paths.
pub fn agent_sessions_lock_path(runtime_data_dir: &Path) -> Result<PathBuf, CoreError> {
    fs_safe::validate_path(runtime_data_dir)?;
    Ok(runtime_data_dir.join(AGENT_SESSIONS_LOCK_FILENAME))
}

fn validate_session_key(session_key: &str) -> Result<(), CoreError> {
    if session_key.trim().is_empty() {
        return Err(CoreError::InvalidField {
            field: "session_key".to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    if session_key.len() > MAX_AGENT_SESSION_KEY_BYTES {
        return Err(CoreError::InvalidField {
            field: "session_key".to_string(),
            reason: format!("exceeds maximum length of {MAX_AGENT_SESSION_KEY_BYTES} bytes"),
        });
    }
    if session_key.chars().any(char::is_control) {
        return Err(CoreError::InvalidField {
            field: "session_key".to_string(),
            reason: "must not contain control characters".to_string(),
        });
    }
    fs_safe::validate_path(Path::new(session_key))?;
    Ok(())
}

fn validate_cwd(cwd: &Path) -> Result<(), CoreError> {
    fs_safe::validate_path(cwd)?;
    let Some(cwd_str) = cwd.to_str() else {
        return Err(CoreError::InvalidPath {
            reason: "cwd must be valid UTF-8".to_string(),
        });
    };
    if cwd_str.len() > MAX_AGENT_CWD_BYTES {
        return Err(CoreError::InvalidPath {
            reason: format!("cwd exceeds maximum length of {MAX_AGENT_CWD_BYTES} bytes"),
        });
    }
    if cwd_str.chars().any(char::is_control) {
        return Err(CoreError::InvalidPath {
            reason: "cwd must not contain control characters".to_string(),
        });
    }
    Ok(())
}

/// Charter C1-compliant opaque session binding persisted inside `agent-sessions.json`.
///
/// Intentionally stores ONLY binding and operational metadata (`external_session_id`, `cwd`,
/// `updated_at_ms`, `last_model`, `last_mode`) — zero prompts, responses, task descriptions,
/// or conversation titles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionEntry {
    pub external_session_id: String,
    pub cwd: PathBuf,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    pub last_mode: AgentMode,
}

impl AgentSessionEntry {
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_agent_token(
            &self.external_session_id,
            "external_session_id",
            MAX_EXTERNAL_SESSION_ID_BYTES,
        )?;
        validate_cwd(&self.cwd)?;
        if let Some(ref model) = self.last_model {
            validate_agent_token(model, "last_model", MAX_AGENT_MODEL_LEN)?;
        }
        Ok(())
    }
}

/// On-disk index inside `<runtime_data_dir>/agent-sessions.json` keyed by
/// `(AgentProviderId, session_key)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionsIndex {
    pub schema_version: u32,
    #[serde(default)]
    pub sessions: BTreeMap<AgentProviderId, BTreeMap<String, AgentSessionEntry>>,
}

impl Default for AgentSessionsIndex {
    fn default() -> Self {
        Self {
            schema_version: AGENT_SESSIONS_SCHEMA_VERSION,
            sessions: BTreeMap::new(),
        }
    }
}

impl AgentSessionsIndex {
    pub fn len(&self) -> usize {
        self.sessions.values().map(BTreeMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, agent: AgentProviderId, session_key: &str) -> Option<&AgentSessionEntry> {
        self.sessions.get(&agent)?.get(session_key)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != AGENT_SESSIONS_SCHEMA_VERSION {
            return Err(CoreError::InvalidField {
                field: "schema_version".to_string(),
                reason: format!(
                    "unsupported agent-sessions schema version {} (supported: {AGENT_SESSIONS_SCHEMA_VERSION})",
                    self.schema_version
                ),
            });
        }
        let mut total = 0usize;
        for entries in self.sessions.values() {
            for (session_key, entry) in entries {
                total = total.saturating_add(1);
                if total > MAX_AGENT_SESSIONS_ENTRIES {
                    return Err(CoreError::InvalidField {
                        field: "sessions".to_string(),
                        reason: format!(
                            "agent-sessions index exceeds maximum of {MAX_AGENT_SESSIONS_ENTRIES} entries"
                        ),
                    });
                }
                validate_session_key(session_key)?;
                entry.validate()?;
            }
        }
        Ok(())
    }

    pub fn from_json_str(raw: &str, path: &Path) -> Result<Self, CoreError> {
        let version_probe: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseConfig {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;
        if let Some(found) = version_probe
            .as_object()
            .and_then(|obj| obj.get("schema_version"))
            .and_then(serde_json::Value::as_u64)
            && found != u64::from(AGENT_SESSIONS_SCHEMA_VERSION)
        {
            return Err(CoreError::InvalidField {
                field: "schema_version".to_string(),
                reason: format!(
                    "unsupported agent-sessions schema version {found} (supported: {AGENT_SESSIONS_SCHEMA_VERSION})"
                ),
            });
        }

        let index: Self = serde_json::from_str(raw).map_err(|err| CoreError::ParseConfig {
            path: path.to_path_buf(),
            line: err.line(),
            column: err.column(),
        })?;
        index.validate()?;
        Ok(index)
    }

    pub fn upsert(
        &mut self,
        agent: AgentProviderId,
        session_key: impl Into<String>,
        entry: AgentSessionEntry,
    ) -> Result<(), CoreError> {
        let session_key = session_key.into();
        validate_session_key(&session_key)?;
        entry.validate()?;

        self.sessions
            .entry(agent)
            .or_default()
            .insert(session_key, entry);

        while self.len() > MAX_AGENT_SESSIONS_ENTRIES {
            let oldest = self
                .sessions
                .iter()
                .flat_map(|(a, map)| {
                    map.iter()
                        .map(move |(k, v)| (v.updated_at_ms, *a, k.clone()))
                })
                .min();
            let Some((_, old_agent, old_key)) = oldest else {
                break;
            };
            self.remove(old_agent, &old_key);
        }
        Ok(())
    }

    pub fn remove(
        &mut self,
        agent: AgentProviderId,
        session_key: &str,
    ) -> Option<AgentSessionEntry> {
        let removed = self.sessions.get_mut(&agent)?.remove(session_key);
        if self.sessions.get(&agent).is_some_and(BTreeMap::is_empty) {
            self.sessions.remove(&agent);
        }
        removed
    }
}

/// Exclusive cross-process advisory lock over `<runtime_data_dir>/.agent-sessions.lock` (`0600`)
/// serializing read-modify-write updates to `agent-sessions.json` across Antigravity App and `agy` CLI.
///
/// `Drop` explicitly unlocks the open file description before closing the descriptor and never
/// unlinks the lock file (preventing classic flock-unlink inode races).
#[derive(Debug)]
pub struct AgentSessionsLock {
    file: File,
    path: PathBuf,
}

impl AgentSessionsLock {
    pub fn acquire(runtime_data_dir: &Path) -> Result<Self, CoreError> {
        let (file, lock_path) = open_sessions_lock_file(runtime_data_dir)?;
        file.lock().map_err(|source| CoreError::Io {
            path: lock_path.clone(),
            source,
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn try_acquire(runtime_data_dir: &Path) -> Result<Option<Self>, CoreError> {
        let (file, lock_path) = open_sessions_lock_file(runtime_data_dir)?;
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

impl Drop for AgentSessionsLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_sessions_lock_file(runtime_data_dir: &Path) -> Result<(File, PathBuf), CoreError> {
    fs_safe::validate_path(runtime_data_dir)?;
    fs_safe::inspect_existing_dir(runtime_data_dir)?;
    fs_safe::ensure_dir_no_symlink(runtime_data_dir, 0o700)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let normalized = fs_safe::normalize_path(runtime_data_dir);
        fs::set_permissions(&normalized, fs::Permissions::from_mode(0o700)).map_err(|source| {
            CoreError::Io {
                path: normalized,
                source,
            }
        })?;
    }

    let lock_path = runtime_data_dir.join(AGENT_SESSIONS_LOCK_FILENAME);
    let (file, _meta) =
        fs_safe::open_verified_regular_file_0600(&lock_path, OpenRegularMode::ReadWriteCreate)?;
    Ok((file, lock_path))
}

/// Fail-closed atomic store for `<runtime_data_dir>/agent-sessions.json` (`0600` file, `0700` dir).
#[derive(Debug, Clone)]
pub struct AgentSessionStore {
    runtime_data_dir: PathBuf,
}

impl AgentSessionStore {
    pub fn new(runtime_data_dir: PathBuf) -> Result<Self, CoreError> {
        fs_safe::validate_path(&runtime_data_dir)?;
        Ok(Self { runtime_data_dir })
    }

    pub fn runtime_data_dir(&self) -> &Path {
        &self.runtime_data_dir
    }

    pub fn path(&self) -> PathBuf {
        self.runtime_data_dir.join(AGENT_SESSIONS_FILENAME)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.runtime_data_dir.join(AGENT_SESSIONS_LOCK_FILENAME)
    }

    pub fn load_all(&self) -> Result<AgentSessionsIndex, CoreError> {
        if fs_safe::inspect_existing_dir(&self.runtime_data_dir)?.is_none() {
            return Ok(AgentSessionsIndex::default());
        }
        let path = self.path();
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AGENT_SESSIONS_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok(AgentSessionsIndex::default());
        };
        AgentSessionsIndex::from_json_str(&raw, &path)
    }

    pub fn get(
        &self,
        agent: AgentProviderId,
        session_key: &str,
    ) -> Result<Option<AgentSessionEntry>, CoreError> {
        validate_session_key(session_key)?;
        let index = self.load_all()?;
        Ok(index.get(agent, session_key).cloned())
    }

    pub fn upsert(
        &self,
        agent: AgentProviderId,
        session_key: &str,
        entry: AgentSessionEntry,
    ) -> Result<(), CoreError> {
        validate_session_key(session_key)?;
        entry.validate()?;

        let _lock = AgentSessionsLock::acquire(&self.runtime_data_dir)?;
        let mut index = self.load_all()?;
        index.upsert(agent, session_key, entry)?;
        self.save_locked(&index)
    }

    pub fn remove(&self, agent: AgentProviderId, session_key: &str) -> Result<bool, CoreError> {
        validate_session_key(session_key)?;
        if fs_safe::inspect_existing_dir(&self.runtime_data_dir)?.is_none() {
            return Ok(false);
        }
        let _lock = AgentSessionsLock::acquire(&self.runtime_data_dir)?;
        let mut index = self.load_all()?;
        if index.remove(agent, session_key).is_none() {
            return Ok(false);
        }
        self.save_locked(&index)?;
        Ok(true)
    }

    fn save_locked(&self, index: &AgentSessionsIndex) -> Result<(), CoreError> {
        index.validate()?;
        let mut payload =
            serde_json::to_string_pretty(index).map_err(|err| CoreError::SerializeConfig {
                reason: err.to_string(),
            })?;
        payload.push('\n');
        fs_safe::write_atomic(&self.path(), payload.as_bytes(), SESSIONS_WRITE_OPTIONS)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
