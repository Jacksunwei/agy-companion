use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use companion_core::{AgentMode, MAX_EXTERNAL_SESSION_ID_BYTES};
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

pub fn resolve_claude_binary(env: &AgentRuntimeEnv) -> Option<PathBuf> {
    let mut fallbacks = Vec::new();
    if let Some(home) = env.effective_home() {
        fallbacks.push(home.join(".local/bin/claude"));
    }
    fallbacks.push(PathBuf::from("/opt/homebrew/bin/claude"));
    fallbacks.push(PathBuf::from("/usr/local/bin/claude"));

    #[cfg(windows)]
    let names = &["claude.exe", "claude.cmd", "claude"];
    #[cfg(not(windows))]
    let names = &["claude"];

    super::resolve_executable(
        env.claude_bin.as_ref(),
        names,
        &fallbacks,
        env.effective_path_env().as_deref(),
    )
}

pub fn build_claude_args(req: &AgentRunRequest) -> Vec<String> {
    let permission_mode = match req.mode {
        AgentMode::Plan => "plan",
        AgentMode::Agent => "auto",
    };

    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--permission-prompts".to_string(),
        "none".to_string(),
        "--permission-mode".to_string(),
        permission_mode.to_string(),
    ];

    if let Some(ref model) = req.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }

    if let Some(ref effort) = req.reasoning_effort {
        args.push("--effort".to_string());
        args.push(effort.clone());
    }

    if let Some(ref sid) = req.resume_session_id {
        args.push("--resume".to_string());
        args.push(sid.clone());
    }

    args
}

pub async fn run_claude(
    req: AgentRunRequest,
    progress_tx: Option<mpsc::Sender<AgentProgressEvent>>,
    mut cancel_rx: watch::Receiver<bool>,
    env: &AgentRuntimeEnv,
) -> Result<AgentRunOutcome, AgentRunError> {
    if *cancel_rx.borrow() {
        return Err(AgentRunError::Cancelled);
    }

    let binary = resolve_claude_binary(env).ok_or_else(|| AgentRunError::BinaryNotFound {
        binary: "claude".to_string(),
        hint: "Install Claude Code CLI and ensure `claude` is on PATH".to_string(),
    })?;

    let args = build_claude_args(&req);
    let mut cmd = Command::new(&binary);
    cmd.args(&args)
        .current_dir(&req.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_child_env(&mut cmd, env);
    if let Some(ref path_env) = env.path_env {
        cmd.env("PATH", path_env);
    }
    configure_process_group(&mut cmd);

    let started_at = Instant::now();
    let mut child = cmd.spawn()?;
    let child_pid = child.id();

    if let Some(mut stdin) = child.stdin.take() {
        let prompt_bytes = req.prompt.as_bytes().to_vec();
        let _ = stdin.write_all(&prompt_bytes).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture claude stdout".to_string(),
            external_session_id: None,
        })?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture claude stderr".to_string(),
            external_session_id: None,
        })?;

    let stderr_task = tokio::spawn(read_capped_stderr(stderr, MAX_STDERR_BYTES));
    let mut reader = BufReader::new(stdout);

    let timeout = env
        .timeout_override
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_AGENT_RUN_TIMEOUT_SECS));
    let deadline = tokio::time::Instant::now() + timeout;

    let mut session_id = req.resume_session_id.clone();
    let mut detected_model: Option<String> = req.model.clone();
    let mut assistant_texts: Vec<String> = Vec::new();
    let mut result_text: Option<String> = None;
    let mut result_duration_ms: Option<u64> = None;
    let mut usage: Option<AgentUsageMetrics> = None;
    let mut result_error: Option<String> = None;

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

        if let Some(sid) = val.get("session_id").and_then(Value::as_str)
            && !sid.trim().is_empty()
        {
            session_id = Some(sid.trim().to_string());
        }

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "system" => {
                if let Some(model) = val.get("model").and_then(Value::as_str)
                    && !model.trim().is_empty()
                {
                    detected_model = Some(model.trim().to_string());
                }
                emit_progress(
                    &progress_tx,
                    Some("started Claude Code session".to_string()),
                )
                .await;
            }
            "assistant" => {
                if let Some(msg) = val.get("message") {
                    if let Some(model) = msg.get("model").and_then(Value::as_str)
                        && !model.trim().is_empty()
                    {
                        detected_model = Some(model.trim().to_string());
                    }
                    if let Some(content) = msg.get("content").and_then(Value::as_array) {
                        for block in content {
                            let block_type =
                                block.get("type").and_then(Value::as_str).unwrap_or("");
                            match block_type {
                                "text" => {
                                    if let Some(text) = block.get("text").and_then(Value::as_str)
                                        && !text.trim().is_empty()
                                    {
                                        let clean = text.trim().to_string();
                                        emit_progress(
                                            &progress_tx,
                                            Some(format!("assistant: {clean}")),
                                        )
                                        .await;
                                        assistant_texts.push(clean);
                                    }
                                }
                                "tool_use" => {
                                    let name =
                                        block.get("name").and_then(Value::as_str).unwrap_or("tool");
                                    emit_progress(&progress_tx, Some(format!("tool {name}"))).await;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            "result" => {
                if let Some(ms) = val.get("duration_ms").and_then(Value::as_u64) {
                    result_duration_ms = Some(ms);
                }
                usage = parse_claude_usage(&val);

                let is_error = val
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || val
                        .get("subtype")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.starts_with("error"));

                let res_str = val
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                if is_error {
                    let err_detail = res_str
                        .or_else(|| {
                            val.get("errors")
                                .and_then(Value::as_array)
                                .and_then(|arr| arr.first())
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .or_else(|| val.get("error").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_else(|| "Claude Code run failed".to_string());
                    result_error = Some(err_detail);
                } else {
                    result_text = res_str;
                }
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

    if let Some(err_msg) = result_error {
        return Err(AgentRunError::ProcessFailed {
            message: format_claude_failure(&err_msg, req.mode),
            external_session_id: session_id,
        });
    }

    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        let raw = if stderr_text.trim().is_empty() {
            format!("claude exited with status {code}")
        } else {
            format!(
                "claude exited with status {code}: {}",
                sanitize_error_text(&stderr_text, &[], 400)
            )
        };
        return Err(AgentRunError::ProcessFailed {
            message: format_claude_failure(&raw, req.mode),
            external_session_id: session_id,
        });
    }

    let external_session_id = session_id.ok_or_else(|| AgentRunError::ProcessFailed {
        message: "claude did not emit a session_id".to_string(),
        external_session_id: None,
    })?;
    validate_safe_cli_token(
        &external_session_id,
        "external_session_id",
        MAX_EXTERNAL_SESSION_ID_BYTES,
    )?;

    let text = result_text.unwrap_or_else(|| assistant_texts.join("\n\n"));

    Ok(AgentRunOutcome {
        text,
        external_session_id,
        model: detected_model,
        duration_ms: result_duration_ms.unwrap_or(elapsed_ms),
        usage,
    })
}

fn format_claude_failure(raw: &str, mode: AgentMode) -> String {
    let clean = sanitize_error_text(raw, &[], 500);
    let lower = clean.to_ascii_lowercase();
    if mode == AgentMode::Agent
        && (lower.contains("auto")
            || lower.contains("permission-mode")
            || lower.contains("permission mode"))
        && (lower.contains("not available")
            || lower.contains("unsupported")
            || lower.contains("disabled")
            || lower.contains("policy")
            || lower.contains("plan"))
    {
        return format!(
            "Claude Code rejected `--permission-mode auto` ({clean}). Companion never silently downgrades to `bypassPermissions`; retry with `mode=\"plan\"` or check your Claude Code plan/organization policy."
        );
    }
    clean
}

fn parse_claude_usage(val: &Value) -> Option<AgentUsageMetrics> {
    let u = val.get("usage");
    let cost_usd = val.get("total_cost_usd").and_then(Value::as_f64);
    if u.is_none() && cost_usd.is_none() {
        return None;
    }

    let input_tokens = u
        .and_then(|obj| obj.get("input_tokens"))
        .and_then(Value::as_u64);
    let cached_tokens = u
        .and_then(|obj| obj.get("cache_read_input_tokens"))
        .and_then(Value::as_u64);
    let cache_write_tokens = u
        .and_then(|obj| obj.get("cache_creation_input_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = u
        .and_then(|obj| obj.get("output_tokens"))
        .and_then(Value::as_u64);

    Some(AgentUsageMetrics {
        input_tokens,
        cached_tokens,
        cache_write_tokens,
        output_tokens,
        reasoning_tokens: None,
        cost_usd,
    })
}
