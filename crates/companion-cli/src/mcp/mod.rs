use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::{
    AgentMode, AgentProviderId, AgentSessionEntry, AgentSessionStore, AuthStore, Config,
    FileAuthStore, GrokBuildCredentials,
};
use companion_providers::agents::probe::probe_all_agents_with_env;
use companion_providers::agents::process_tree::read_bounded_line;
use companion_providers::agents::{
    AgentProgressEvent, AgentRunRequest, AgentRuntimeEnv, AgentUsageMetrics,
    conversation_session_key, run_agent_with_env, validate_agent_cwd, workspace_session_key,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::daemon::resolve_runtime_data_dir;
use crate::{CliError, load_config_checked, precheck_existing_auth_dir, resolve_cli_config_path};

pub mod protocol;

#[cfg(test)]
mod tests;

const MAX_MCP_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(400);
const PROGRESS_MAX_CHARS: usize = 300;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateArgs {
    agent: AgentProviderId,
    prompt: String,
    cwd: String,
    #[serde(default)]
    mode: Option<AgentMode>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    new_session: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

struct LoadedDiskState {
    config: Config,
    grok_creds: Option<GrokBuildCredentials>,
    runtime_data_dir: PathBuf,
}

struct SessionFlightGuard {
    active_sessions: Arc<Mutex<HashSet<(AgentProviderId, String)>>>,
    key: (AgentProviderId, String),
}

impl SessionFlightGuard {
    fn try_acquire(
        active_sessions: Arc<Mutex<HashSet<(AgentProviderId, String)>>>,
        agent: AgentProviderId,
        session_key: String,
    ) -> Option<Self> {
        let key = (agent, session_key);
        {
            let mut guard = active_sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !guard.insert(key.clone()) {
                return None;
            }
        }
        Some(Self {
            active_sessions,
            key,
        })
    }
}

impl Drop for SessionFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&self.key);
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn canonical_request_id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| "null".to_string())
}

fn validate_session_token(field_name: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("{field_name} must be between 1 and 128 characters"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(format!(
            "{field_name} must contain only ASCII letters, digits, '.', '_', ':', or '-'"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_reasoning_effort(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "low" | "medium" | "high" | "xhigh" | "max" => Ok(lower),
        _ => Err(format!(
            "unsupported reasoning_effort '{raw}' (expected low, medium, high, xhigh, or max)"
        )),
    }
}

fn load_fresh_state_blocking(
    config_override: Option<&PathBuf>,
) -> Result<LoadedDiskState, CliError> {
    let config_path = resolve_cli_config_path(config_override.map(PathBuf::as_path))?;
    let config = load_config_checked(&config_path)?;
    precheck_existing_auth_dir(&config_path)?;
    let auth_store = FileAuthStore::for_config_path(&config_path)?;
    let grok_creds = auth_store.load_grok_build()?;
    let runtime_data_dir = resolve_runtime_data_dir(&config)?;
    Ok(LoadedDiskState {
        config,
        grok_creds,
        runtime_data_dir,
    })
}

async fn load_fresh_state(config_override: Option<PathBuf>) -> Result<LoadedDiskState, CliError> {
    tokio::task::spawn_blocking(move || load_fresh_state_blocking(config_override.as_ref()))
        .await
        .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?
}

/// Runs the JSON-RPC 2.0 MCP server over process stdin/stdout.
pub async fn run_mcp_stdio(config_override: Option<PathBuf>) -> Result<(), CliError> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_mcp_server(
        stdin,
        stdout,
        config_override,
        AgentRuntimeEnv::from_process(),
    )
    .await
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP server over arbitrary async streams.
pub async fn run_mcp_server<R, W>(
    mut reader: R,
    mut writer: W,
    config_override: Option<PathBuf>,
    runtime_env: AgentRuntimeEnv,
) -> Result<(), CliError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(128);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let Ok(mut line) = serde_json::to_string(&msg) else {
                continue;
            };
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let active_requests: Arc<tokio::sync::Mutex<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let active_sessions: Arc<Mutex<HashSet<(AgentProviderId, String)>>> =
        Arc::new(Mutex::new(HashSet::new()));
    let mut in_flight_tasks: JoinSet<()> = JoinSet::new();

    loop {
        while in_flight_tasks.try_join_next().is_some() {}

        let line = match read_bounded_line(&mut reader, MAX_MCP_MESSAGE_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!("MCP stdin read error: {err}");
                break;
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: protocol::IncomingJsonRpc = match serde_json::from_str(trimmed) {
            Ok(parsed) => parsed,
            Err(err) => {
                let _ = out_tx
                    .send(protocol::err_response(
                        Value::Null,
                        protocol::ERR_PARSE_ERROR,
                        format!("invalid JSON-RPC payload: {err}"),
                    ))
                    .await;
                continue;
            }
        };

        if req.jsonrpc != protocol::JSONRPC_VERSION {
            if let Some(id) = req.id {
                let _ = out_tx
                    .send(protocol::err_response(
                        id,
                        protocol::ERR_INVALID_REQUEST,
                        "unsupported jsonrpc version (expected '2.0')",
                    ))
                    .await;
            }
            continue;
        }

        match req.method.as_str() {
            "notifications/initialized" | "initialized" => {
                // Notification; no response required.
            }
            "notifications/cancelled" => {
                if let Some(target_id) = req.params.get("requestId") {
                    let key = canonical_request_id_key(target_id);
                    let guard = active_requests.lock().await;
                    if let Some(cancel_tx) = guard.get(&key) {
                        let _ = cancel_tx.send(true);
                    }
                }
            }
            "initialize" => {
                if let Some(id) = req.id {
                    let requested = req.params.get("protocolVersion").and_then(Value::as_str);
                    let _ = out_tx
                        .send(protocol::ok_response(
                            id,
                            protocol::initialize_result(requested),
                        ))
                        .await;
                }
            }
            "ping" => {
                if let Some(id) = req.id {
                    let _ = out_tx.send(protocol::ok_response(id, json!({}))).await;
                }
            }
            "tools/list" => {
                if let Some(id) = req.id {
                    let _ = out_tx
                        .send(protocol::ok_response(id, protocol::tools_list_result()))
                        .await;
                }
            }
            "tools/call" => {
                let Some(id) = req.id else {
                    continue;
                };
                let key = canonical_request_id_key(&id);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                {
                    let mut guard = active_requests.lock().await;
                    if guard.contains_key(&key) {
                        drop(guard);
                        let _ = out_tx
                            .send(protocol::err_response(
                                id,
                                protocol::ERR_INVALID_REQUEST,
                                "duplicate in-flight request id",
                            ))
                            .await;
                        continue;
                    }
                    guard.insert(key.clone(), cancel_tx);
                }

                let out_tx_clone = out_tx.clone();
                let active_requests_clone = Arc::clone(&active_requests);
                let active_sessions_clone = Arc::clone(&active_sessions);
                let config_override_clone = config_override.clone();
                let runtime_env_clone = runtime_env.clone();
                let params = req.params;

                in_flight_tasks.spawn(async move {
                    let response = handle_tools_call(
                        id,
                        params,
                        config_override_clone,
                        runtime_env_clone,
                        active_sessions_clone,
                        out_tx_clone.clone(),
                        cancel_rx,
                    )
                    .await;
                    {
                        let mut guard = active_requests_clone.lock().await;
                        guard.remove(&key);
                    }
                    let _ = out_tx_clone.send(response).await;
                });
            }
            other => {
                if let Some(id) = req.id {
                    let _ = out_tx
                        .send(protocol::err_response(
                            id,
                            protocol::ERR_METHOD_NOT_FOUND,
                            format!("method not found: {other}"),
                        ))
                        .await;
                }
            }
        }
    }

    // Stdin EOF: cancel all active runs and wait briefly for child process trees to exit.
    {
        let guard = active_requests.lock().await;
        for cancel_tx in guard.values() {
            let _ = cancel_tx.send(true);
        }
    }

    let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while in_flight_tasks.join_next().await.is_some() {}
    })
    .await;

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn handle_tools_call(
    id: Value,
    params: Value,
    config_override: Option<PathBuf>,
    runtime_env: AgentRuntimeEnv,
    active_sessions: Arc<Mutex<HashSet<(AgentProviderId, String)>>>,
    out_tx: mpsc::Sender<Value>,
    cancel_rx: watch::Receiver<bool>,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return protocol::err_response(id, protocol::ERR_INVALID_PARAMS, "missing tool name");
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let progress_token = params
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .filter(|v| !v.is_null())
        .cloned();

    match name {
        "delegate" => {
            let args: DelegateArgs = match serde_json::from_value(arguments) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return protocol::err_response(
                        id,
                        protocol::ERR_INVALID_PARAMS,
                        format!("invalid arguments for `delegate`: {err}"),
                    );
                }
            };
            let result = execute_delegate(
                args,
                config_override,
                runtime_env,
                active_sessions,
                progress_token,
                out_tx,
                cancel_rx,
            )
            .await;
            protocol::ok_response(id, result)
        }
        "agents_status" => {
            if let Err(err) = serde_json::from_value::<EmptyArgs>(arguments) {
                return protocol::err_response(
                    id,
                    protocol::ERR_INVALID_PARAMS,
                    format!("invalid arguments for `agents_status`: {err}"),
                );
            }
            let result = execute_agents_status(config_override, runtime_env).await;
            protocol::ok_response(id, result)
        }
        other => protocol::err_response(
            id,
            protocol::ERR_INVALID_PARAMS,
            format!("unknown tool '{other}'"),
        ),
    }
}

async fn execute_agents_status(
    config_override: Option<PathBuf>,
    runtime_env: AgentRuntimeEnv,
) -> Value {
    let state = match load_fresh_state(config_override).await {
        Ok(s) => s,
        Err(err) => {
            return protocol::tool_text_result(
                format!("Failed to load Antigravity Companion configuration: {err}"),
                true,
            );
        }
    };

    let grok_configured = state.grok_creds.is_some();
    let grok_hint = state
        .grok_creds
        .as_ref()
        .and_then(GrokBuildCredentials::api_key_hint);

    let runtime = probe_all_agents_with_env(
        grok_configured,
        grok_hint.as_deref(),
        &state.runtime_data_dir,
        &runtime_env,
    )
    .await;

    let report = json!({
        "checked_at_ms": runtime.checked_at_ms,
        "providers": {
            "codex": {
                "enabled": state.config.agent_providers.codex.enabled,
                "default_mode": state.config.agent_providers.codex.default_mode,
                "default_model": state.config.agent_providers.codex.default_model,
                "default_effort": state.config.agent_providers.codex.default_effort,
                "runtime": runtime.codex,
            },
            "claude": {
                "enabled": state.config.agent_providers.claude.enabled,
                "default_mode": state.config.agent_providers.claude.default_mode,
                "default_model": state.config.agent_providers.claude.default_model,
                "default_effort": state.config.agent_providers.claude.default_effort,
                "runtime": runtime.claude,
            },
            "grok-build": {
                "enabled": state.config.agent_providers.grok_build.enabled,
                "default_mode": state.config.agent_providers.grok_build.default_mode,
                "default_model": state.config.agent_providers.grok_build.default_model,
                "default_effort": state.config.agent_providers.grok_build.default_effort,
                "runtime": runtime.grok_build,
            }
        }
    });

    let pretty = serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string());
    protocol::tool_text_result(pretty, false)
}

async fn execute_delegate(
    args: DelegateArgs,
    config_override: Option<PathBuf>,
    runtime_env: AgentRuntimeEnv,
    active_sessions: Arc<Mutex<HashSet<(AgentProviderId, String)>>>,
    progress_token: Option<Value>,
    out_tx: mpsc::Sender<Value>,
    cancel_rx: watch::Receiver<bool>,
) -> Value {
    if args.prompt.trim().is_empty() {
        return protocol::tool_text_result("prompt must not be empty.".to_string(), true);
    }

    let state = match load_fresh_state(config_override).await {
        Ok(s) => s,
        Err(err) => {
            return protocol::tool_text_result(
                format!("Failed to load Antigravity Companion configuration: {err}"),
                true,
            );
        }
    };

    let harness_cfg = state.config.agent_providers.get(args.agent).clone();
    if !harness_cfg.enabled {
        return protocol::tool_text_result(
            format!(
                "{} agent provider is disabled in Antigravity Companion. Enable it in Settings -> Agent providers.",
                args.agent.display_name()
            ),
            true,
        );
    }

    if args.agent == AgentProviderId::GrokBuild && state.grok_creds.is_none() {
        return protocol::tool_text_result(
            "Grok Build API key is not configured in Antigravity Companion. Add your grok_... key in Settings -> Agent providers."
                .to_string(),
            true,
        );
    }

    let canonical_cwd = match validate_agent_cwd(&args.cwd, runtime_env.effective_home().as_deref())
    {
        Ok(p) => p,
        Err(err) => return protocol::tool_text_result(err.to_string(), true),
    };

    let validated_conv_id = match args.conversation_id {
        Some(ref raw_cid) => match validate_session_token("conversation_id", raw_cid) {
            Ok(valid) => Some(valid),
            Err(msg) => return protocol::tool_text_result(msg, true),
        },
        None => None,
    };
    let validated_session_id = match args.session_id {
        Some(ref raw_sid) => match validate_session_token("session_id", raw_sid) {
            Ok(valid) => Some(valid),
            Err(msg) => return protocol::tool_text_result(msg, true),
        },
        None => None,
    };

    let session_key = match (
        validated_conv_id.as_deref(),
        validated_session_id.as_deref(),
    ) {
        (Some(cid), Some(sid)) => {
            format!("{}-{sid}", conversation_session_key(cid, &canonical_cwd))
        }
        (Some(cid), None) => conversation_session_key(cid, &canonical_cwd),
        (None, Some(sid)) => sid.to_string(),
        (None, None) => workspace_session_key(&canonical_cwd),
    };

    let _flight_guard = match SessionFlightGuard::try_acquire(
        active_sessions,
        args.agent,
        session_key.clone(),
    ) {
        Some(g) => g,
        None => {
            let name = args.agent.display_name();
            let message = match (validated_conv_id.is_some(), validated_session_id.is_some()) {
                (true, _) => format!(
                    "{name} cannot start right now: a {name} task is already running for this conversation (session '{session_key}'). Wait for it to finish, or pass a distinct session_id to run an independent parallel thread."
                ),
                (false, false) => format!(
                    "{name} cannot start right now: another {name} task is already running in this workspace (shared session '{session_key}'). Wait for the active run to finish, or pass conversation_id (from <user_information>) or a distinct session_id to run an independent session."
                ),
                (false, true) => format!(
                    "{name} cannot start right now: session '{session_key}' is already running. Wait for it to finish or pass a different session_id."
                ),
            };
            return protocol::tool_text_result(message, true);
        }
    };

    let effective_mode = args.mode.unwrap_or(harness_cfg.default_mode);
    let effective_model = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| harness_cfg.default_model.clone());
    let effective_effort = match args.reasoning_effort {
        Some(ref raw_effort) => match validate_reasoning_effort(raw_effort) {
            Ok(valid) => Some(valid),
            Err(msg) => return protocol::tool_text_result(msg, true),
        },
        None => harness_cfg.default_effort.clone(),
    };

    let store = match AgentSessionStore::new(state.runtime_data_dir.clone()) {
        Ok(s) => s,
        Err(err) => {
            return protocol::tool_text_result(
                format!("Failed to open sub-agent session store: {err}"),
                true,
            );
        }
    };

    let resume_session_id = if args.new_session {
        None
    } else {
        let store_clone = store.clone();
        let key_clone = session_key.clone();
        let agent = args.agent;
        let existing =
            match tokio::task::spawn_blocking(move || store_clone.get(agent, &key_clone)).await {
                Ok(Ok(entry)) => entry,
                Ok(Err(err)) => {
                    return protocol::tool_text_result(
                        format!("Failed to read sub-agent session binding: {err}"),
                        true,
                    );
                }
                Err(err) => {
                    return protocol::tool_text_result(
                        format!("Failed to read sub-agent session binding: {err}"),
                        true,
                    );
                }
            };

        if let Some(entry) = existing {
            if entry.cwd != canonical_cwd {
                return protocol::tool_text_result(
                    format!(
                        "Session '{session_key}' is bound to '{}'; pass a different session_id or new_session=true to use '{}'.",
                        entry.cwd.display(),
                        canonical_cwd.display()
                    ),
                    true,
                );
            }
            Some(entry.external_session_id)
        } else {
            None
        }
    };

    let (progress_tx, progress_task) = if let Some(token) = progress_token {
        let (ptx, mut prx) = mpsc::channel::<AgentProgressEvent>(32);
        let out_clone = out_tx.clone();
        let handle = tokio::spawn(async move {
            let mut seq: u64 = 0;
            let mut last_sent: Option<Instant> = None;
            while let Some(ev) = prx.recv().await {
                let now = Instant::now();
                if let Some(prev) = last_sent
                    && now.duration_since(prev) < PROGRESS_MIN_INTERVAL
                {
                    continue;
                }
                last_sent = Some(now);
                seq = seq.saturating_add(1);
                let clean: String = ev.summary.chars().take(PROGRESS_MAX_CHARS).collect();
                let _ = out_clone
                    .send(protocol::progress_notification(&token, seq, &clean))
                    .await;
            }
        });
        (Some(ptx), Some(handle))
    } else {
        (None, None)
    };

    let req = AgentRunRequest {
        agent: args.agent,
        prompt: args.prompt,
        cwd: canonical_cwd.clone(),
        mode: effective_mode,
        model: effective_model.clone(),
        reasoning_effort: effective_effort,
        resume_session_id,
        grok_api_key: state.grok_creds.map(|c| c.api_key),
        data_dir: state.runtime_data_dir.clone(),
    };

    let run_res = run_agent_with_env(req, progress_tx, cancel_rx, &runtime_env).await;

    if let Some(handle) = progress_task {
        let _ = handle.await;
    }

    match run_res {
        Ok(outcome) => {
            let persisted_model = outcome.model.clone().or(effective_model);
            let entry = AgentSessionEntry {
                external_session_id: outcome.external_session_id,
                cwd: canonical_cwd,
                updated_at_ms: now_epoch_ms(),
                last_model: persisted_model,
                last_mode: effective_mode,
            };
            let key_clone = session_key.clone();
            let agent = args.agent;
            if let Err(err) =
                tokio::task::spawn_blocking(move || store.upsert(agent, &key_clone, entry))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
            {
                tracing::warn!("failed to persist agent session binding: {err}");
            }

            let short_session = shorten_session_label(&session_key);
            let secs = (outcome.duration_ms as f64) / 1000.0;
            let usage_str = format_usage_footer(outcome.usage.as_ref());
            let body = if outcome.text.trim().is_empty() {
                format!("({} returned no text.)", args.agent.display_name())
            } else {
                outcome.text
            };
            let footer = format!(
                "[{} · session {short_session} · {secs:.1}s{usage_str}]",
                args.agent.display_name()
            );
            protocol::tool_text_result(format!("{body}\n\n{footer}"), false)
        }
        Err(err) => protocol::tool_text_result(
            format!("{} delegate failed: {err}", args.agent.display_name()),
            true,
        ),
    }
}

fn shorten_session_label(session_key: &str) -> String {
    const MAX_LEN: usize = 20;
    if session_key.chars().count() <= MAX_LEN {
        session_key.to_string()
    } else {
        let prefix: String = session_key.chars().take(MAX_LEN - 1).collect();
        format!("{prefix}…")
    }
}

fn format_usage_footer(usage: Option<&AgentUsageMetrics>) -> String {
    let Some(u) = usage else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(inp) = u.input_tokens {
        parts.push(format!("in {inp}"));
    }
    if let Some(out) = u.output_tokens {
        parts.push(format!("out {out}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", parts.join(", "))
    }
}
