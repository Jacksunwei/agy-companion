use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use companion_core::fs_safe::{self, FsError};
use companion_core::{
    AgentMode, AgentProviderId, CoreError, MAX_AGENT_EFFORT_LEN, MAX_AGENT_MODEL_LEN,
    MAX_EXTERNAL_SESSION_ID_BYTES, SecretString,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{mpsc, watch};

pub mod claude;
pub mod codex;
pub mod grok_build;
pub mod probe;
pub mod process_tree;

#[cfg(test)]
mod tests;

pub use probe::{probe_agent, probe_all_agents, setup_grok_build_runtime};

pub const DEFAULT_AGENT_RUN_TIMEOUT_SECS: u64 = 1800;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentHarnessRuntimeStatus {
    pub cli_found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_hint: Option<String>,
    pub runtime_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentProvidersStatus {
    pub codex: AgentHarnessRuntimeStatus,
    pub claude: AgentHarnessRuntimeStatus,
    pub grok_build: AgentHarnessRuntimeStatus,
    pub checked_at_ms: u64,
}

impl AgentProvidersStatus {
    pub fn get(&self, id: AgentProviderId) -> &AgentHarnessRuntimeStatus {
        match id {
            AgentProviderId::Codex => &self.codex,
            AgentProviderId::Claude => &self.claude,
            AgentProviderId::GrokBuild => &self.grok_build,
        }
    }
}

/// Strictly numeric usage telemetry returned by sub-agent harness runners.
/// Charter `C1`: contains ZERO prompt, response, or conversation text.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AgentUsageMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRunOutcome {
    pub text: String,
    pub external_session_id: String,
    pub model: Option<String>,
    pub duration_ms: u64,
    pub usage: Option<AgentUsageMetrics>,
}

#[derive(Clone)]
pub struct AgentRunRequest {
    pub agent: AgentProviderId,
    pub prompt: String,
    pub cwd: PathBuf,
    pub mode: AgentMode,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub resume_session_id: Option<String>,
    pub grok_api_key: Option<SecretString>,
    pub data_dir: PathBuf,
}

impl fmt::Debug for AgentRunRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentRunRequest")
            .field("agent", &self.agent)
            .field("prompt_bytes", &self.prompt.len())
            .field("cwd", &self.cwd)
            .field("mode", &self.mode)
            .field("model", &self.model)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("resume_session_id", &self.resume_session_id)
            .field(
                "grok_api_key",
                &self.grok_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("data_dir", &self.data_dir)
            .finish()
    }
}

/// Ephemeral progress update streamed to MCP `notifications/progress` (never persisted or logged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProgressEvent {
    pub summary: String,
}

#[derive(Debug, Error)]
pub enum AgentRunError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    InvalidCwd(String),
    #[error("{binary} CLI/runtime not found ({hint})")]
    BinaryNotFound { binary: String, hint: String },
    #[error("{0}")]
    RuntimeNotReady(String),
    #[error("{0}")]
    AuthRequired(String),
    #[error("sub-agent run cancelled")]
    Cancelled,
    #[error("sub-agent run timed out after {timeout_secs}s")]
    Timeout { timeout_secs: u64 },
    #[error("sub-agent stream line exceeded maximum size of {max_bytes} bytes")]
    OutputLimitExceeded { max_bytes: usize },
    #[error("{message}")]
    ProcessFailed {
        message: String,
        external_session_id: Option<String>,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Injectable environment / executable locations for deterministic tests without global `env::set_var`.
#[derive(Debug, Clone, Default)]
pub struct AgentRuntimeEnv {
    pub codex_bin: Option<PathBuf>,
    pub claude_bin: Option<PathBuf>,
    pub node_bin: Option<PathBuf>,
    pub npm_bin: Option<PathBuf>,
    pub grok_sdk_dir: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub path_env: Option<OsString>,
    pub timeout_override: Option<Duration>,
    /// Extra env keys/values injected prior to scrubbing (for unit testing `scrub_child_env`).
    pub extra_env_before_scrub: Vec<(OsString, OsString)>,
}

impl AgentRuntimeEnv {
    pub fn from_process() -> Self {
        Self {
            codex_bin: None,
            claude_bin: None,
            node_bin: None,
            npm_bin: None,
            grok_sdk_dir: std::env::var_os("AGY_COMPANION_GROK_SDK_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            home_dir: fs_safe::default_home_dir(),
            path_env: std::env::var_os("PATH"),
            timeout_override: None,
            extra_env_before_scrub: Vec::new(),
        }
    }

    pub fn effective_home(&self) -> Option<PathBuf> {
        self.home_dir.clone().or_else(fs_safe::default_home_dir)
    }

    pub fn effective_path_env(&self) -> Option<OsString> {
        self.path_env.clone().or_else(|| std::env::var_os("PATH"))
    }
}

/// Runs a sub-agent harness using process environment discovery.
pub async fn run_agent(
    req: AgentRunRequest,
    progress_tx: Option<mpsc::Sender<AgentProgressEvent>>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<AgentRunOutcome, AgentRunError> {
    let env = AgentRuntimeEnv::from_process();
    run_agent_with_env(req, progress_tx, cancel_rx, &env).await
}

/// Runs a sub-agent harness with explicit environment/path overrides.
pub async fn run_agent_with_env(
    mut req: AgentRunRequest,
    progress_tx: Option<mpsc::Sender<AgentProgressEvent>>,
    cancel_rx: watch::Receiver<bool>,
    env: &AgentRuntimeEnv,
) -> Result<AgentRunOutcome, AgentRunError> {
    validate_run_request(&req)?;
    let home = env.effective_home();
    let canonical_cwd = validate_agent_cwd_path(&req.cwd, home.as_deref())?;
    req.cwd = canonical_cwd;

    match req.agent {
        AgentProviderId::Codex => codex::run_codex(req, progress_tx, cancel_rx, env).await,
        AgentProviderId::Claude => claude::run_claude(req, progress_tx, cancel_rx, env).await,
        AgentProviderId::GrokBuild => {
            grok_build::run_grok_build(req, progress_tx, cancel_rx, env).await
        }
    }
}

fn validate_run_request(req: &AgentRunRequest) -> Result<(), AgentRunError> {
    if req.prompt.trim().is_empty() {
        return Err(AgentRunError::InvalidInput(
            "prompt must not be empty".to_string(),
        ));
    }
    if let Some(ref model) = req.model {
        validate_safe_cli_token(model, "model", MAX_AGENT_MODEL_LEN)?;
    }
    if let Some(ref effort) = req.reasoning_effort {
        validate_safe_cli_token(effort, "reasoning_effort", MAX_AGENT_EFFORT_LEN)?;
    }
    if let Some(ref sid) = req.resume_session_id {
        validate_safe_cli_token(sid, "resume_session_id", MAX_EXTERNAL_SESSION_ID_BYTES)?;
    }
    fs_safe::validate_path(&req.data_dir)?;
    Ok(())
}

pub(crate) fn validate_safe_cli_token(
    raw: &str,
    field: &str,
    max_len: usize,
) -> Result<(), AgentRunError> {
    if raw.is_empty() {
        return Err(AgentRunError::InvalidInput(format!(
            "{field} must not be empty"
        )));
    }
    if raw.len() > max_len {
        return Err(AgentRunError::InvalidInput(format!(
            "{field} exceeds maximum length of {max_len} bytes"
        )));
    }
    if raw.starts_with('-') {
        return Err(AgentRunError::InvalidInput(format!(
            "{field} must not start with '-'"
        )));
    }
    if !raw.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(AgentRunError::InvalidInput(format!(
            "{field} must contain only printable ASCII characters without whitespace or control characters"
        )));
    }
    Ok(())
}

/// Expands `~` / `~/...`, validates the path via `fs_safe`, confirms it is an existing
/// directory, canonicalizes it, and rejects directories inside `~/.gemini/config/plugins/`.
pub fn validate_agent_cwd(
    raw_cwd: &str,
    home_dir: Option<&Path>,
) -> Result<PathBuf, AgentRunError> {
    let trimmed = raw_cwd.trim();
    if trimmed.is_empty() {
        return Err(AgentRunError::InvalidCwd(
            "cwd must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(AgentRunError::InvalidCwd(
            "cwd must not contain NUL bytes".to_string(),
        ));
    }

    let expanded = if trimmed == "~" {
        home_dir
            .ok_or_else(|| {
                AgentRunError::InvalidCwd(
                    "cannot expand '~' in cwd because home directory is unavailable".to_string(),
                )
            })?
            .to_path_buf()
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = home_dir.ok_or_else(|| {
            AgentRunError::InvalidCwd(
                "cannot expand '~/' in cwd because home directory is unavailable".to_string(),
            )
        })?;
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    };

    validate_agent_cwd_path(&expanded, home_dir)
}

pub fn validate_agent_cwd_path(
    cwd: &Path,
    home_dir: Option<&Path>,
) -> Result<PathBuf, AgentRunError> {
    fs_safe::validate_path(cwd).map_err(|err| AgentRunError::InvalidCwd(err.to_string()))?;
    if !cwd.is_absolute() {
        return Err(AgentRunError::InvalidCwd(format!(
            "cwd must be an absolute path (or start with '~/'): {}",
            cwd.display()
        )));
    }

    let meta = fs::metadata(cwd).map_err(|err| {
        AgentRunError::InvalidCwd(format!(
            "workspace directory '{}' is inaccessible: {err}",
            cwd.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(AgentRunError::InvalidCwd(format!(
            "workspace path '{}' is not a directory",
            cwd.display()
        )));
    }

    let canonical = fs::canonicalize(cwd).map_err(|err| {
        AgentRunError::InvalidCwd(format!(
            "failed to canonicalize workspace directory '{}': {err}",
            cwd.display()
        ))
    })?;

    if is_inside_plugins_dir(&canonical, home_dir) {
        return Err(AgentRunError::InvalidCwd(format!(
            "refusing to run sub-agent inside Antigravity plugins directory '{}'; pass your project workspace directory instead",
            canonical.display()
        )));
    }

    Ok(canonical)
}

fn is_inside_plugins_dir(canonical_cwd: &Path, home_dir: Option<&Path>) -> bool {
    let Some(home) = home_dir else {
        return false;
    };
    let plugins_dir = home.join(".gemini").join("config").join("plugins");
    if canonical_cwd == plugins_dir || canonical_cwd.starts_with(&plugins_dir) {
        return true;
    }
    if let Ok(canonical_plugins) = fs::canonicalize(&plugins_dir)
        && (canonical_cwd == canonical_plugins || canonical_cwd.starts_with(&canonical_plugins))
    {
        return true;
    }
    false
}

/// Computes the deterministic per-workspace session key `workspace-<sha256_prefix_12>`.
pub fn workspace_session_key(canonical_cwd: &Path) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        canonical_cwd.to_string_lossy().as_bytes(),
    );
    let mut hex = String::with_capacity(12);
    for byte in &digest.as_ref()[..6] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("workspace-{hex}")
}

/// Computes the deterministic per-conversation, per-workspace session key `conv-<sha256_prefix_12>`.
pub fn conversation_session_key(conversation_id: &str, canonical_cwd: &Path) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(conversation_id.as_bytes());
    ctx.update(b"\0");
    ctx.update(canonical_cwd.to_string_lossy().as_bytes());
    let digest = ctx.finish();
    let mut hex = String::with_capacity(12);
    for byte in &digest.as_ref()[..6] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("conv-{hex}")
}

/// Scrubs Companion proxy overrides and Companion/Antigravity internal env vars from
/// every spawned child process (`codex`, `claude`, `node`, `npm`).
pub fn scrub_child_env(cmd: &mut tokio::process::Command, env: &AgentRuntimeEnv) {
    for (k, v) in &env.extra_env_before_scrub {
        cmd.env(k, v);
    }

    let mut keys_to_remove: BTreeSet<OsString> = BTreeSet::new();
    for fixed in [
        "CLOUD_CODE_URL",
        "GOOGLE_GEMINI_BASE_URL",
        "GEMINI_API_KEY",
        "GROK_BUILD_API_KEY",
        "CURSOR_API_KEY",
    ] {
        keys_to_remove.insert(OsString::from(fixed));
    }

    for (k, _) in std::env::vars_os() {
        if should_scrub_env_key(&k) {
            keys_to_remove.insert(k);
        }
    }
    for (k, _) in &env.extra_env_before_scrub {
        if should_scrub_env_key(k) {
            keys_to_remove.insert(k.clone());
        }
    }

    for key in keys_to_remove {
        cmd.env_remove(key);
    }
}

fn should_scrub_env_key(key: &OsStr) -> bool {
    let lossy = key.to_string_lossy();
    let upper = lossy.to_ascii_uppercase();
    upper == "CLOUD_CODE_URL"
        || upper == "GOOGLE_GEMINI_BASE_URL"
        || upper == "GEMINI_API_KEY"
        || upper == "GROK_BUILD_API_KEY"
        || upper == "CURSOR_API_KEY"
        || upper.starts_with("AGY_COMPANION_")
        || upper.starts_with("ANTIGRAVITY_")
}

/// Redacts an email address to `<first_char>***@<domain>` so raw PII is never exposed.
pub fn redact_email_hint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((local, domain)) = trimmed.split_once('@') {
        let domain = domain.trim();
        let first = local.trim().chars().next();
        if let Some(ch) = first
            && !domain.is_empty()
        {
            return Some(format!("{ch}***@{domain}"));
        }
    }
    let masked = companion_core::mask_account_id(trimmed);
    if masked.is_empty() {
        None
    } else {
        Some(masked)
    }
}

pub(crate) fn truncate_progress_summary(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        return Some(collapsed);
    }
    let mut out: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    Some(out)
}

pub(crate) fn resolve_executable(
    explicit: Option<&PathBuf>,
    names: &[&str],
    fallback_paths: &[PathBuf],
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = explicit
        && is_executable_file(path)
    {
        return Some(path.clone());
    }

    if let Some(path_val) = path_env {
        for dir in std::env::split_paths(path_val) {
            for name in names {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    for candidate in fallback_paths {
        if is_executable_file(candidate) {
            return Some(candidate.clone());
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) async fn emit_progress(
    tx: &Option<mpsc::Sender<AgentProgressEvent>>,
    summary: Option<String>,
) {
    let Some(sender) = tx else {
        return;
    };
    let Some(summary) = summary.and_then(|s| truncate_progress_summary(&s, 300)) else {
        return;
    };
    let _ = sender.try_send(AgentProgressEvent { summary });
}

pub(crate) async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        if cancel_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

pub(crate) fn sanitize_error_text(raw: &str, secrets: &[&str], max_chars: usize) -> String {
    let mut sanitized = raw.trim().to_string();
    for secret in secrets {
        if !secret.is_empty() && secret.len() >= 4 {
            sanitized = sanitized.replace(secret, "[REDACTED]");
        }
    }
    truncate_progress_summary(&sanitized, max_chars).unwrap_or_else(|| "unknown error".to_string())
}
