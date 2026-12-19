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

pub fn resolve_codex_binary(env: &AgentRuntimeEnv) -> Option<PathBuf> {
    let mut fallbacks = vec![
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
    ];
    if let Some(home) = env.effective_home() {
        fallbacks.push(home.join(".local/bin/codex"));
    }
    #[cfg(windows)]
    let names = &["codex.exe", "codex.cmd", "codex"];
    #[cfg(not(windows))]
    let names = &["codex"];

    super::resolve_executable(
        env.codex_bin.as_ref(),
        names,
        &fallbacks,
        env.effective_path_env().as_deref(),
    )
}

pub fn build_codex_args(req: &AgentRunRequest) -> Vec<String> {
    let mut args = vec!["exec".to_string()];

    if req.resume_session_id.is_some() {
        args.push("resume".to_string());
    }

    args.push("--json".to_string());

    if req.resume_session_id.is_none() {
        args.push("-C".to_string());
        args.push(req.cwd.to_string_lossy().into_owned());
    }

    args.push("--skip-git-repo-check".to_string());

    if let Some(ref model) = req.model {
        args.push("-m".to_string());
        args.push(model.clone());
    }

    if let Some(ref effort) = req.reasoning_effort {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort=\"{effort}\""));
    }

    if req.resume_session_id.is_some() {
        match req.mode {
            AgentMode::Plan => {
                args.push("-c".to_string());
                args.push("sandbox_mode=\"read-only\"".to_string());
                args.push("-c".to_string());
                args.push("approval_policy=\"never\"".to_string());
            }
            AgentMode::Agent => {
                args.push("-c".to_string());
                args.push("sandbox_mode=\"workspace-write\"".to_string());
                args.push("-c".to_string());
                args.push("approval_policy=\"on-request\"".to_string());
            }
        }
        if let Some(ref tid) = req.resume_session_id {
            args.push(tid.clone());
        }
    } else {
        match req.mode {
            AgentMode::Plan => {
                args.push("-s".to_string());
                args.push("read-only".to_string());
                args.push("-c".to_string());
                args.push("approval_policy=\"never\"".to_string());
            }
            AgentMode::Agent => {
                args.push("--approve-for-me".to_string());
            }
        }
    }

    args.push("-".to_string());
    args
}

pub async fn run_codex(
    req: AgentRunRequest,
    progress_tx: Option<mpsc::Sender<AgentProgressEvent>>,
    mut cancel_rx: watch::Receiver<bool>,
    env: &AgentRuntimeEnv,
) -> Result<AgentRunOutcome, AgentRunError> {
    if *cancel_rx.borrow() {
        return Err(AgentRunError::Cancelled);
    }

    let binary = resolve_codex_binary(env).ok_or_else(|| AgentRunError::BinaryNotFound {
        binary: "codex".to_string(),
        hint:
            "Install Codex CLI (`npm i -g @openai/codex` or Homebrew) and ensure `codex` is on PATH"
                .to_string(),
    })?;

    let args = build_codex_args(&req);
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
        // Write prompt and close stdin immediately so codex receives EOF.
        let _ = stdin.write_all(&prompt_bytes).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture codex stdout".to_string(),
            external_session_id: None,
        })?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AgentRunError::ProcessFailed {
            message: "failed to capture codex stderr".to_string(),
            external_session_id: None,
        })?;

    let stderr_task = tokio::spawn(read_capped_stderr(stderr, MAX_STDERR_BYTES));
    let mut reader = BufReader::new(stdout);

    let timeout = env
        .timeout_override
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_AGENT_RUN_TIMEOUT_SECS));
    let deadline = tokio::time::Instant::now() + timeout;

    let mut thread_id = req.resume_session_id.clone();
    let mut messages: Vec<String> = Vec::new();
    let mut usage: Option<AgentUsageMetrics> = None;
    let mut stream_error: Option<String> = None;
    let mut detected_model: Option<String> = req.model.clone();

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

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "thread.started" => {
                if let Some(tid) = val.get("thread_id").and_then(Value::as_str) {
                    let tid = tid.trim();
                    if !tid.is_empty() {
                        thread_id = Some(tid.to_string());
                    }
                }
                emit_progress(&progress_tx, Some("started Codex session".to_string())).await;
            }
            "turn.started" => {
                if let Some(model) = val.get("model").and_then(Value::as_str)
                    && !model.trim().is_empty()
                {
                    detected_model = Some(model.trim().to_string());
                }
                emit_progress(&progress_tx, Some("Codex turn started".to_string())).await;
            }
            "item.started" => {
                let item_type = val
                    .get("item")
                    .and_then(|i| i.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("step");
                emit_progress(&progress_tx, Some(format!("running {item_type}"))).await;
            }
            "item.completed" => {
                if let Some(item) = val.get("item") {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if item_type == "agent_message" {
                        if let Some(text) = extract_codex_message_text(item) {
                            emit_progress(&progress_tx, Some(format!("assistant: {text}"))).await;
                            messages.push(text);
                        }
                    } else if !item_type.is_empty() {
                        emit_progress(&progress_tx, Some(format!("completed {item_type}"))).await;
                    }
                }
            }
            "turn.completed" => {
                if let Some(u) = val.get("usage") {
                    usage = Some(parse_codex_usage(u));
                }
            }
            "turn.failed" | "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("Codex turn failed");
                stream_error = Some(msg.to_string());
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
    let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);

    if let Some(err_msg) = stream_error {
        return Err(AgentRunError::ProcessFailed {
            message: sanitize_error_text(&err_msg, &[], 500),
            external_session_id: thread_id,
        });
    }

    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        let detail = if stderr_text.trim().is_empty() {
            format!("codex exited with status {code}")
        } else {
            format!(
                "codex exited with status {code}: {}",
                sanitize_error_text(&stderr_text, &[], 400)
            )
        };
        return Err(AgentRunError::ProcessFailed {
            message: detail,
            external_session_id: thread_id,
        });
    }

    let external_session_id = thread_id.ok_or_else(|| AgentRunError::ProcessFailed {
        message: "codex did not emit a thread_id".to_string(),
        external_session_id: None,
    })?;
    validate_safe_cli_token(
        &external_session_id,
        "external_session_id",
        MAX_EXTERNAL_SESSION_ID_BYTES,
    )?;

    Ok(AgentRunOutcome {
        text: messages.join("\n\n"),
        external_session_id,
        model: detected_model,
        duration_ms,
        usage,
    })
}

fn extract_codex_message_text(item: &Value) -> Option<String> {
    if let Some(text) = item.get("text").and_then(Value::as_str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(content) = item.get("content").and_then(Value::as_array) {
        let parts: Vec<&str> = content
            .iter()
            .filter_map(|block| {
                let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(kind, "text" | "output_text" | "") {
                    block.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn parse_codex_usage(u: &Value) -> AgentUsageMetrics {
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64);
    let cached_tokens = u
        .get("cached_input_tokens")
        .or_else(|| u.get("cached_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("reasoning_tokens")
        .or_else(|| {
            u.get("output_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
        })
        .and_then(Value::as_u64);

    AgentUsageMetrics {
        input_tokens,
        cached_tokens,
        cache_write_tokens: None,
        output_tokens,
        reasoning_tokens,
        cost_usd: None,
    }
}
