use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use companion_core::MAX_EXTERNAL_SESSION_ID_BYTES;
use companion_core::fs_safe::{self, AtomicWriteOptions, ParentDirPolicy, TargetFilePolicy};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use super::process_tree::{
    MAX_STDERR_BYTES, MAX_STREAM_LINE_BYTES, configure_process_group, read_bounded_line,
    read_capped_stderr, terminate_process_tree,
};
use super::{
    AgentProgressEvent, AgentRunError, AgentRunOutcome, AgentRunRequest, AgentRuntimeEnv,
    AgentUsageMetrics, DEFAULT_AGENT_RUN_TIMEOUT_SECS, emit_progress, sanitize_error_text,
    scrub_child_env, validate_safe_cli_token, wait_cancelled,
};

pub const EMBEDDED_GROK_BUILD_RUNNER: &str = include_str!("grok_build_runner.mjs");
pub const MIN_NODE_VERSION: (u64, u64) = (22, 13);

const RUNNER_WRITE_OPTIONS: AtomicWriteOptions = AtomicWriteOptions {
    file_mode: 0o600,
    dir_mode: 0o700,
    parent_policy: ParentDirPolicy::RejectSymlinkAndTighten,
    target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGrokSdk {
    pub package_dir: PathBuf,
    pub entry_file: PathBuf,
    pub node_modules_dir: Option<PathBuf>,
}

pub fn resolve_node_binary(env: &AgentRuntimeEnv) -> Option<PathBuf> {
    let fallbacks = vec![
        PathBuf::from("/opt/homebrew/opt/node@24/bin/node"),
        PathBuf::from("/opt/homebrew/bin/node"),
        PathBuf::from("/usr/local/bin/node"),
    ];
    #[cfg(windows)]
    let names = &["node.exe", "node"];
    #[cfg(not(windows))]
    let names = &["node"];

    super::resolve_executable(
        env.node_bin.as_ref(),
        names,
        &fallbacks,
        env.effective_path_env().as_deref(),
    )
}

pub fn resolve_npm_binary(env: &AgentRuntimeEnv) -> Option<PathBuf> {
    let fallbacks = vec![
        PathBuf::from("/opt/homebrew/opt/node@24/bin/npm"),
        PathBuf::from("/opt/homebrew/bin/npm"),
        PathBuf::from("/usr/local/bin/npm"),
    ];
    #[cfg(windows)]
    let names = &["npm.cmd", "npm.exe", "npm"];
    #[cfg(not(windows))]
    let names = &["npm"];

    super::resolve_executable(
        env.npm_bin.as_ref(),
        names,
        &fallbacks,
        env.effective_path_env().as_deref(),
    )
}

pub fn parse_node_version(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch_raw = parts.next().unwrap_or("0");
    let patch_digits: String = patch_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let patch = if patch_digits.is_empty() {
        0
    } else {
        patch_digits.parse::<u64>().ok()?
    };
    Some((major, minor, patch))
}

pub fn is_supported_node_version(ver: (u64, u64, u64)) -> bool {
    ver.0 > MIN_NODE_VERSION.0 || (ver.0 == MIN_NODE_VERSION.0 && ver.1 >= MIN_NODE_VERSION.1)
}

pub fn resolve_grok_sdk(data_dir: &Path, env: &AgentRuntimeEnv) -> Option<ResolvedGrokSdk> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref override_dir) = env.grok_sdk_dir {
        candidates.push(override_dir.join("node_modules/@cursor/sdk"));
        candidates.push(override_dir.clone());
    }
    candidates.push(
        data_dir
            .join("agent-runtimes")
            .join("grok-build")
            .join("node_modules")
            .join("@cursor")
            .join("sdk"),
    );
    if let Some(home) = env.effective_home() {
        candidates.push(
            home.join(".local")
                .join("share")
                .join("grok-build-agent")
                .join("node_modules")
                .join("@cursor")
                .join("sdk"),
        );
    }

    for pkg_dir in candidates {
        if let Some(resolved) = inspect_sdk_package_dir(&pkg_dir) {
            return Some(resolved);
        }
    }
    None
}

fn inspect_sdk_package_dir(pkg_dir: &Path) -> Option<ResolvedGrokSdk> {
    let Ok(meta) = std::fs::metadata(pkg_dir) else {
        return None;
    };
    if !meta.is_dir() {
        return None;
    }

    for rel in ["dist/esm/index.js", "index.mjs", "index.js"] {
        let entry = pkg_dir.join(rel);
        if std::fs::metadata(&entry).is_ok_and(|m| m.is_file()) {
            let node_modules_dir = pkg_dir
                .parent()
                .and_then(|cursor_dir| cursor_dir.parent())
                .filter(|nm| nm.file_name().and_then(|n| n.to_str()) == Some("node_modules"))
                .map(Path::to_path_buf);
            return Some(ResolvedGrokSdk {
                package_dir: pkg_dir.to_path_buf(),
                entry_file: entry,
                node_modules_dir,
            });
        }
    }
    None
}

pub fn ensure_grok_runtime_dir(data_dir: &Path) -> Result<PathBuf, AgentRunError> {
    fs_safe::validate_path(data_dir)?;
    fs_safe::ensure_dir_no_symlink(data_dir, 0o700)?;
    let runtimes_dir = data_dir.join("agent-runtimes");
    fs_safe::ensure_dir_no_symlink(&runtimes_dir, 0o700)?;
    let grok_dir = runtimes_dir.join("grok-build");
    fs_safe::ensure_dir_no_symlink(&grok_dir, 0o700)?;
    Ok(grok_dir)
}

pub fn materialize_runner_script(data_dir: &Path) -> Result<PathBuf, AgentRunError> {
    let grok_dir = ensure_grok_runtime_dir(data_dir)?;
    let runner_path = grok_dir.join("runner.mjs");
    fs_safe::write_atomic(
        &runner_path,
        EMBEDDED_GROK_BUILD_RUNNER.as_bytes(),
        RUNNER_WRITE_OPTIONS,
    )?;
    Ok(runner_path)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunnerRunPayload<'a> {
    action: &'static str,
    api_key: &'a str,
    sdk_entry: String,
    cwd: String,
    mode: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    prompt: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_agent_id: Option<&'a str>,
}

pub async fn run_grok_build(
    req: AgentRunRequest,
    progress_tx: Option<mpsc::Sender<AgentProgressEvent>>,
    mut cancel_rx: watch::Receiver<bool>,
    env: &AgentRuntimeEnv,
) -> Result<AgentRunOutcome, AgentRunError> {
    if *cancel_rx.borrow() {
        return Err(AgentRunError::Cancelled);
    }

    let api_key = req
        .grok_api_key
        .as_ref()
        .map(|s| s.expose().trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentRunError::AuthRequired(
                "Grok Build API key is not configured; add your grok_... key in Settings -> Agent providers.".to_string(),
            )
        })?;

    let node_bin = resolve_node_binary(env).ok_or_else(|| AgentRunError::BinaryNotFound {
        binary: "node".to_string(),
        hint: "Install Node.js >= 22.13 for Grok Build".to_string(),
    })?;

    let sdk = resolve_grok_sdk(&req.data_dir, env).ok_or_else(|| {
        AgentRunError::RuntimeNotReady(
            "Grok Build runtime (@cursor/sdk) is not installed; install it from Settings -> Agent providers.".to_string(),
        )
    })?;

    let runner_path = materialize_runner_script(&req.data_dir)?;

    let mut cmd = Command::new(&node_bin);
    cmd.arg(&runner_path)
        .current_dir(&req.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_child_env(&mut cmd, env);
    if let Some(ref path_env) = env.path_env {
        cmd.env("PATH", path_env);
    }
    if let Some(ref nm_dir) = sdk.node_modules_dir {
        cmd.env("NODE_PATH", nm_dir);
    }
    configure_process_group(&mut cmd);

    let started_at = Instant::now();
    let mut child = cmd.spawn()?;
    let child_pid = child.id();

    let payload = RunnerRunPayload {
        action: "run",
        api_key: &api_key,
        sdk_entry: sdk.entry_file.to_string_lossy().into_owned(),
        cwd: req.cwd.to_string_lossy().into_owned(),
        mode: req.mode.as_str(),
        model: req.model.as_deref(),
        reasoning_effort: req.reasoning_effort.as_deref(),
        prompt: &req.prompt,
        resume_agent_id: req.resume_session_id.as_deref(),
    };
    let mut payload_line =
        serde_json::to_string(&payload).map_err(|err| AgentRunError::ProcessFailed {
            message: format!("failed to serialize grok-build runner request: {err}"),
            external_session_id: None,
        })?;
    payload_line.push('\n');

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload_line.as_bytes()).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture grok-build runner stdout".to_string(),
            external_session_id: None,
        })?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture grok-build runner stderr".to_string(),
            external_session_id: None,
        })?;

    let stderr_task = tokio::spawn(read_capped_stderr(stderr, MAX_STDERR_BYTES));
    let mut reader = BufReader::new(stdout);

    let timeout = env
        .timeout_override
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_AGENT_RUN_TIMEOUT_SECS));
    let deadline = tokio::time::Instant::now() + timeout;

    let mut runner_error: Option<String> = None;
    let mut result_event: Option<Value> = None;

    loop {
        let line_opt = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => {
                terminate_process_tree(child_pid).await;
                let _ = child.wait().await;
                let _ = stderr_task.await;
                return Err(AgentRunError::Cancelled);
            }
            _ = tokio::time::sleep_until(deadline) => {
                terminate_process_tree(child_pid).await;
                let _ = child.wait().await;
                let _ = stderr_task.await;
                return Err(AgentRunError::Timeout { timeout_secs: timeout.as_secs() });
            }
            read_res = read_bounded_line(&mut reader, MAX_STREAM_LINE_BYTES) => {
                match read_res {
                    Ok(line) => line,
                    Err(err) => {
                        terminate_process_tree(child_pid).await;
                        let _ = child.wait().await;
                        let _ = stderr_task.await;
                        return Err(err);
                    }
                }
            }
        };

        let Some(line) = line_opt else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        match val.get("type").and_then(Value::as_str).unwrap_or("") {
            "progress" => {
                if let Some(summary) = val.get("summary").and_then(Value::as_str) {
                    emit_progress(&progress_tx, Some(summary.to_string())).await;
                }
            }
            "result" => {
                result_event = Some(val);
            }
            "error" => {
                let msg = val
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Grok Build runner failed");
                runner_error = Some(msg.to_string());
            }
            _ => {}
        }
    }

    let status = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => {
            terminate_process_tree(child_pid).await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(AgentRunError::Cancelled);
        }
        _ = tokio::time::sleep_until(deadline) => {
            terminate_process_tree(child_pid).await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(AgentRunError::Timeout { timeout_secs: timeout.as_secs() });
        }
        status_res = child.wait() => status_res?,
    };

    let stderr_text = stderr_task.await.unwrap_or_default();
    let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);

    if let Some(err_msg) = runner_error {
        return Err(AgentRunError::ProcessFailed {
            message: sanitize_error_text(&err_msg, &[&api_key], 500),
            external_session_id: req.resume_session_id,
        });
    }

    let Some(res) = result_event else {
        let code = status
            .code()
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        let detail = if stderr_text.trim().is_empty() {
            format!("grok-build runner exited with status {code} without result")
        } else {
            format!(
                "grok-build runner exited with status {code}: {}",
                sanitize_error_text(&stderr_text, &[&api_key], 400)
            )
        };
        return Err(AgentRunError::ProcessFailed {
            message: detail,
            external_session_id: req.resume_session_id,
        });
    };

    let run_status = res
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let agent_id = res
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(req.resume_session_id);

    if run_status != "finished" {
        let err_msg = res
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Grok Build run ended with status {run_status}"));
        return Err(AgentRunError::ProcessFailed {
            message: sanitize_error_text(&err_msg, &[&api_key], 500),
            external_session_id: agent_id,
        });
    }

    let external_session_id = agent_id.ok_or_else(|| AgentRunError::ProcessFailed {
        message: "grok-build runner did not emit an agentId".to_string(),
        external_session_id: None,
    })?;
    validate_safe_cli_token(
        &external_session_id,
        "external_session_id",
        MAX_EXTERNAL_SESSION_ID_BYTES,
    )?;

    let text = res
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let model = res
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(req.model);
    let duration_ms = res
        .get("durationMs")
        .and_then(Value::as_u64)
        .unwrap_or(elapsed_ms);
    let usage = parse_grok_usage(&res);

    Ok(AgentRunOutcome {
        text,
        external_session_id,
        model,
        duration_ms,
        usage,
    })
}

fn parse_grok_usage(res: &Value) -> Option<AgentUsageMetrics> {
    let u = res.get("usage").filter(|v| !v.is_null());
    let cost_usd = res.get("costUsd").and_then(Value::as_f64);
    if u.is_none() && cost_usd.is_none() {
        return None;
    }

    let input_tokens = u
        .and_then(|obj| obj.get("inputTokens"))
        .and_then(Value::as_u64);
    let cached_tokens = u
        .and_then(|obj| obj.get("cacheReadTokens"))
        .and_then(Value::as_u64);
    let cache_write_tokens = u
        .and_then(|obj| obj.get("cacheWriteTokens"))
        .and_then(Value::as_u64);
    let output_tokens = u
        .and_then(|obj| obj.get("outputTokens"))
        .and_then(Value::as_u64);
    let reasoning_tokens = u
        .and_then(|obj| obj.get("reasoningTokens"))
        .and_then(Value::as_u64);

    Some(AgentUsageMetrics {
        input_tokens,
        cached_tokens,
        cache_write_tokens,
        output_tokens,
        reasoning_tokens,
        cost_usd,
    })
}
