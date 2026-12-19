use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use companion_core::fs_safe::{
    self, AtomicWriteOptions, ParentDirPolicy, SymlinkPolicy, TargetFilePolicy,
};
use companion_core::{AgentProviderId, validate_grok_build_api_key};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::claude::resolve_claude_binary;
use super::codex::resolve_codex_binary;
use super::grok_build::{
    ensure_grok_runtime_dir, is_supported_node_version, materialize_runner_script,
    parse_node_version, resolve_grok_sdk, resolve_node_binary, resolve_npm_binary,
};
use super::process_tree::{configure_process_group, terminate_process_tree};
use super::{
    AgentHarnessRuntimeStatus, AgentProvidersStatus, AgentRunError, AgentRuntimeEnv,
    redact_email_hint, sanitize_error_text, scrub_child_env,
};

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_PROBE_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_CODEX_AUTH_JSON_BYTES: u64 = 256 * 1024;

const PACKAGE_JSON_WRITE_OPTIONS: AtomicWriteOptions = AtomicWriteOptions {
    file_mode: 0o600,
    dir_mode: 0o700,
    parent_policy: ParentDirPolicy::RejectSymlinkAndTighten,
    target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular,
};

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub async fn probe_all_agents(
    grok_api_key_configured: bool,
    grok_api_key_hint: Option<&str>,
    data_dir: &Path,
) -> AgentProvidersStatus {
    let env = AgentRuntimeEnv::from_process();
    probe_all_agents_with_env(grok_api_key_configured, grok_api_key_hint, data_dir, &env).await
}

pub async fn probe_all_agents_with_env(
    grok_api_key_configured: bool,
    grok_api_key_hint: Option<&str>,
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> AgentProvidersStatus {
    let (codex, claude, mut grok_build) = tokio::join!(
        probe_codex(env),
        probe_claude(env),
        probe_grok_build_runtime(data_dir, env)
    );

    grok_build.authenticated = grok_api_key_configured;
    if grok_api_key_configured {
        grok_build.auth_source = Some("grok_build_key".to_string());
        grok_build.account_hint = grok_api_key_hint.map(str::to_string);
        grok_build.plan_hint = Some("grok-build".to_string());
    }

    AgentProvidersStatus {
        codex,
        claude,
        grok_build,
        checked_at_ms: now_epoch_ms(),
    }
}

pub async fn probe_agent(
    provider: AgentProviderId,
    grok_api_key: Option<&str>,
    data_dir: &Path,
) -> AgentHarnessRuntimeStatus {
    let env = AgentRuntimeEnv::from_process();
    probe_agent_with_env(provider, grok_api_key, data_dir, &env).await
}

pub async fn probe_agent_with_env(
    provider: AgentProviderId,
    grok_api_key: Option<&str>,
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> AgentHarnessRuntimeStatus {
    match provider {
        AgentProviderId::Codex => probe_codex(env).await,
        AgentProviderId::Claude => probe_claude(env).await,
        AgentProviderId::GrokBuild => probe_grok_build_live(grok_api_key, data_dir, env).await,
    }
}

pub async fn login_agent_cli_with_env(
    provider: AgentProviderId,
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> Result<AgentHarnessRuntimeStatus, AgentRunError> {
    let (binary, args, name, hint) = match provider {
        AgentProviderId::Codex => (
            resolve_codex_binary(env),
            &["login"][..],
            "codex",
            "Install Codex CLI (@openai/codex) and ensure `codex` is on PATH",
        ),
        AgentProviderId::Claude => (
            resolve_claude_binary(env),
            &["auth", "login"][..],
            "claude",
            "Install Claude Code CLI and ensure `claude` is on PATH",
        ),
        AgentProviderId::GrokBuild => {
            return Err(AgentRunError::InvalidInput(
                "Grok Build uses an API key rather than CLI sign-in".to_string(),
            ));
        }
    };

    let binary = binary.ok_or_else(|| AgentRunError::BinaryNotFound {
        binary: name.to_string(),
        hint: hint.to_string(),
    })?;

    let login_timeout = env.timeout_override.unwrap_or(DEFAULT_LOGIN_TIMEOUT);
    let outcome = run_bounded_command(&binary, args, None, None, login_timeout, env).await;

    let mut status = probe_agent_with_env(provider, None, data_dir, env).await;
    match outcome {
        Ok(out) => {
            if !status.authenticated && !out.success && status.error.is_none() {
                let raw = format!("{} {}", out.stderr, out.stdout);
                let msg = sanitize_error_text(&raw, &[], 300);
                if !msg.is_empty() && msg != "unknown error" {
                    status.error = Some(msg);
                }
            }
            Ok(status)
        }
        Err(err) if err.starts_with("timed out after ") => Err(AgentRunError::Timeout {
            timeout_secs: login_timeout.as_secs(),
        }),
        Err(err) => {
            if !status.authenticated && status.error.is_none() {
                status.error = Some(sanitize_error_text(&err, &[], 300));
            }
            Err(AgentRunError::ProcessFailed {
                message: sanitize_error_text(&err, &[], 300),
                external_session_id: None,
            })
        }
    }
}

pub async fn setup_grok_build_runtime(
    data_dir: &Path,
) -> Result<AgentHarnessRuntimeStatus, AgentRunError> {
    let env = AgentRuntimeEnv::from_process();
    setup_grok_build_runtime_with_env(data_dir, &env).await
}

pub async fn setup_grok_build_runtime_with_env(
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> Result<AgentHarnessRuntimeStatus, AgentRunError> {
    fs_safe::validate_path(data_dir)?;
    fs_safe::inspect_existing_dir(data_dir)?;

    if resolve_grok_sdk(data_dir, env).is_some() {
        return Ok(probe_grok_build_runtime(data_dir, env).await);
    }

    let node_status = probe_node_runtime(env).await;
    if !node_status.node_ok {
        return Err(AgentRunError::RuntimeNotReady(
            node_status.error.unwrap_or_else(|| {
                "Node.js >= 22.13 is required before installing @cursor/sdk".to_string()
            }),
        ));
    }

    let npm_bin = resolve_npm_binary(env).ok_or_else(|| AgentRunError::BinaryNotFound {
        binary: "npm".to_string(),
        hint: "Install npm alongside Node.js >= 22.13".to_string(),
    })?;

    let runtime_dir = ensure_grok_runtime_dir(data_dir)?;
    let pkg_json = runtime_dir.join("package.json");
    if fs_safe::inspect_regular_file_if_exists(&pkg_json, Some(64 * 1024))?.is_none() {
        fs_safe::write_atomic(
            &pkg_json,
            br#"{"name":"agy-companion-grok-build-runtime","private":true}
"#,
            PACKAGE_JSON_WRITE_OPTIONS,
        )?;
    }

    let setup_timeout = env.timeout_override.unwrap_or(DEFAULT_SETUP_TIMEOUT);
    let out = run_bounded_command(
        &npm_bin,
        &["install", "--no-audit", "--no-fund", "@cursor/sdk"],
        Some(&runtime_dir),
        None,
        setup_timeout,
        env,
    )
    .await
    .map_err(|err| {
        AgentRunError::RuntimeNotReady(format!("npm install @cursor/sdk failed: {err}"))
    })?;

    if !out.success {
        let detail = sanitize_error_text(
            if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            },
            &[],
            400,
        );
        return Err(AgentRunError::RuntimeNotReady(format!(
            "npm install @cursor/sdk exited with failure: {detail}"
        )));
    }

    Ok(probe_grok_build_runtime(data_dir, env).await)
}

async fn probe_codex(env: &AgentRuntimeEnv) -> AgentHarnessRuntimeStatus {
    let Some(codex_bin) = resolve_codex_binary(env) else {
        return AgentHarnessRuntimeStatus {
            cli_found: false,
            error: Some("codex CLI not found on PATH".to_string()),
            ..Default::default()
        };
    };

    let probe_timeout = env.timeout_override.unwrap_or(DEFAULT_PROBE_TIMEOUT);
    let (ver_res, login_res) = tokio::join!(
        run_bounded_command(&codex_bin, &["--version"], None, None, probe_timeout, env),
        run_bounded_command(
            &codex_bin,
            &["login", "status"],
            None,
            None,
            probe_timeout,
            env
        ),
    );

    let cli_version = ver_res
        .ok()
        .filter(|o| o.success)
        .and_then(|o| parse_cli_version(&o.stdout, "codex-cli"));

    let mut authenticated = false;
    let mut auth_source: Option<String> = None;
    let mut error: Option<String> = None;

    match login_res {
        Ok(out) => {
            let combined = format!("{} {}", out.stdout, out.stderr);
            let lower = combined.to_ascii_lowercase();
            if out.success && lower.contains("logged in") {
                authenticated = true;
                if lower.contains("chatgpt") {
                    auth_source = Some("chatgpt_oauth".to_string());
                } else if lower.contains("api key") || lower.contains("api_key") {
                    auth_source = Some("api_key".to_string());
                } else {
                    auth_source = Some("codex_cli".to_string());
                }
            } else if !out.success {
                let msg = sanitize_error_text(&combined, &[], 200);
                if !msg.is_empty() && msg != "unknown error" {
                    error = Some(msg);
                }
            }
        }
        Err(err) => {
            error = Some(err);
        }
    }

    let (file_auth_mode, account_hint, plan_hint) =
        read_codex_auth_metadata(env.effective_home().as_deref());
    if auth_source.is_none() && authenticated {
        auth_source = file_auth_mode;
    }

    AgentHarnessRuntimeStatus {
        cli_found: true,
        cli_version,
        authenticated,
        auth_source,
        account_hint,
        plan_hint,
        runtime_ready: authenticated,
        error,
    }
}

fn read_codex_auth_metadata(
    home_dir: Option<&Path>,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some(home) = home_dir else {
        return (None, None, None);
    };
    let auth_path = home.join(".codex").join("auth.json");
    let Ok(Some((raw, _))) = fs_safe::read_regular_file_utf8_bounded(
        &auth_path,
        MAX_CODEX_AUTH_JSON_BYTES,
        SymlinkPolicy::Reject,
    ) else {
        return (None, None, None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return (None, None, None);
    };

    let auth_mode = val
        .get("auth_mode")
        .and_then(Value::as_str)
        .and_then(|mode| match mode.trim().to_ascii_lowercase().as_str() {
            "chatgpt" | "chatgpt_oauth" => Some("chatgpt_oauth".to_string()),
            "apikey" | "api_key" => Some("api_key".to_string()),
            _ => None,
        });

    let id_token = val
        .get("tokens")
        .and_then(|t| t.get("id_token"))
        .and_then(Value::as_str);

    let (email_hint, plan_hint) = id_token
        .and_then(decode_jwt_non_secret_claims)
        .unwrap_or((None, None));

    (auth_mode, email_hint, plan_hint)
}

fn decode_jwt_non_secret_claims(jwt: &str) -> Option<(Option<String>, Option<String>)> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;

    let email_hint = claims
        .get("email")
        .and_then(Value::as_str)
        .and_then(redact_email_hint);

    let plan_hint = claims
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Some((email_hint, plan_hint))
}

async fn probe_claude(env: &AgentRuntimeEnv) -> AgentHarnessRuntimeStatus {
    let Some(claude_bin) = resolve_claude_binary(env) else {
        return AgentHarnessRuntimeStatus {
            cli_found: false,
            error: Some("claude CLI not found on PATH".to_string()),
            ..Default::default()
        };
    };

    let probe_timeout = env.timeout_override.unwrap_or(DEFAULT_PROBE_TIMEOUT);
    let (ver_res, auth_res) = tokio::join!(
        run_bounded_command(&claude_bin, &["--version"], None, None, probe_timeout, env),
        run_bounded_command(
            &claude_bin,
            &["auth", "status", "--json"],
            None,
            None,
            probe_timeout,
            env
        ),
    );

    let cli_version = ver_res
        .ok()
        .filter(|o| o.success)
        .and_then(|o| parse_claude_version(&o.stdout));

    let mut authenticated = false;
    let mut auth_source: Option<String> = None;
    let mut account_hint: Option<String> = None;
    let mut plan_hint: Option<String> = None;
    let mut error: Option<String> = None;

    match auth_res {
        Ok(out) => {
            if let Ok(val) = serde_json::from_str::<Value>(out.stdout.trim()) {
                authenticated = val
                    .get("loggedIn")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if authenticated {
                    let method = val
                        .get("authMethod")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "none");
                    auth_source = method.map(|m| match m {
                        "claudeai" | "oauth" => "claude_subscription".to_string(),
                        other => other.to_string(),
                    });
                    plan_hint = val
                        .get("subscriptionType")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    account_hint = val
                        .get("email")
                        .and_then(Value::as_str)
                        .and_then(redact_email_hint)
                        .or_else(|| {
                            val.get("orgName")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        });
                }
            } else if !out.success {
                let msg = sanitize_error_text(&format!("{} {}", out.stdout, out.stderr), &[], 200);
                if !msg.is_empty() && msg != "unknown error" {
                    error = Some(msg);
                }
            }
        }
        Err(err) => {
            error = Some(err);
        }
    }

    AgentHarnessRuntimeStatus {
        cli_found: true,
        cli_version,
        authenticated,
        auth_source,
        account_hint,
        plan_hint,
        runtime_ready: authenticated,
        error,
    }
}

struct NodeProbeResult {
    cli_found: bool,
    cli_version: Option<String>,
    node_ok: bool,
    error: Option<String>,
}

async fn probe_node_runtime(env: &AgentRuntimeEnv) -> NodeProbeResult {
    let Some(node_bin) = resolve_node_binary(env) else {
        return NodeProbeResult {
            cli_found: false,
            cli_version: None,
            node_ok: false,
            error: Some("Node.js >= 22.13 not found on PATH".to_string()),
        };
    };

    let probe_timeout = env.timeout_override.unwrap_or(DEFAULT_PROBE_TIMEOUT);
    match run_bounded_command(&node_bin, &["--version"], None, None, probe_timeout, env).await {
        Ok(out) if out.success => {
            let trimmed = out.stdout.trim();
            if let Some(ver) = parse_node_version(trimmed) {
                let cli_version = Some(format!("node {}.{}.{}", ver.0, ver.1, ver.2));
                if is_supported_node_version(ver) {
                    NodeProbeResult {
                        cli_found: true,
                        cli_version,
                        node_ok: true,
                        error: None,
                    }
                } else {
                    NodeProbeResult {
                        cli_found: true,
                        cli_version,
                        node_ok: false,
                        error: Some(format!(
                            "Node.js >= 22.13 is required for Grok Build (found {trimmed})"
                        )),
                    }
                }
            } else {
                NodeProbeResult {
                    cli_found: true,
                    cli_version: Some(trimmed.to_string()),
                    node_ok: false,
                    error: Some(format!("unable to parse Node.js version '{trimmed}'")),
                }
            }
        }
        Ok(out) => NodeProbeResult {
            cli_found: true,
            cli_version: None,
            node_ok: false,
            error: Some(sanitize_error_text(&out.stderr, &[], 200)),
        },
        Err(err) => NodeProbeResult {
            cli_found: true,
            cli_version: None,
            node_ok: false,
            error: Some(err),
        },
    }
}

async fn probe_grok_build_runtime(
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> AgentHarnessRuntimeStatus {
    let node = probe_node_runtime(env).await;
    let sdk = resolve_grok_sdk(data_dir, env);
    let sdk_found = sdk.is_some();
    let runtime_ready = node.node_ok && sdk_found;

    let error = if node.error.is_some() {
        node.error
    } else if !sdk_found {
        Some("@cursor/sdk runtime is not installed".to_string())
    } else {
        None
    };

    AgentHarnessRuntimeStatus {
        cli_found: node.cli_found,
        cli_version: node.cli_version,
        authenticated: false,
        auth_source: None,
        account_hint: None,
        plan_hint: None,
        runtime_ready,
        error,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunnerProbePayload<'a> {
    action: &'static str,
    api_key: &'a str,
    sdk_entry: String,
}

async fn probe_grok_build_live(
    grok_api_key: Option<&str>,
    data_dir: &Path,
    env: &AgentRuntimeEnv,
) -> AgentHarnessRuntimeStatus {
    let mut status = probe_grok_build_runtime(data_dir, env).await;

    let Some(raw_key) = grok_api_key.map(str::trim).filter(|s| !s.is_empty()) else {
        return status;
    };

    let clean_key = match validate_grok_build_api_key(raw_key) {
        Ok(clean) => clean,
        Err(err) => {
            status.authenticated = false;
            status.error = Some(err.to_string());
            return status;
        }
    };

    let Some(node_bin) = resolve_node_binary(env) else {
        status.authenticated = false;
        return status;
    };
    let Some(sdk) = resolve_grok_sdk(data_dir, env) else {
        status.authenticated = false;
        return status;
    };
    if !status.runtime_ready {
        status.authenticated = false;
        return status;
    }

    let runner_path = match materialize_runner_script(data_dir) {
        Ok(path) => path,
        Err(err) => {
            status.authenticated = false;
            status.error = Some(err.to_string());
            return status;
        }
    };

    let payload = RunnerProbePayload {
        action: "probe",
        api_key: &clean_key,
        sdk_entry: sdk.entry_file.to_string_lossy().into_owned(),
    };
    let Ok(mut payload_line) = serde_json::to_string(&payload) else {
        status.error = Some("failed to serialize grok-build probe request".to_string());
        return status;
    };
    payload_line.push('\n');

    let probe_timeout = env.timeout_override.unwrap_or(DEFAULT_PROBE_TIMEOUT);
    let runner_arg = runner_path.to_string_lossy().into_owned();

    let mut cmd = Command::new(&node_bin);
    cmd.arg(&runner_arg)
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

    let out = execute_bounded_cmd(cmd, Some(payload_line.as_bytes()), probe_timeout).await;
    match out {
        Ok(res) => {
            let mut parsed_probe: Option<Value> = None;
            let mut parsed_error: Option<String> = None;
            for line in res.stdout.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    match v.get("type").and_then(Value::as_str).unwrap_or("") {
                        "probe_result" => parsed_probe = Some(v),
                        "error" => {
                            parsed_error =
                                v.get("message").and_then(Value::as_str).map(str::to_string);
                        }
                        _ => {}
                    }
                }
            }

            if let Some(probe_val) = parsed_probe
                && probe_val
                    .get("ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                status.authenticated = true;
                status.auth_source = Some("grok_build_key".to_string());
                status.plan_hint = Some("grok-build".to_string());
                status.account_hint = probe_val
                    .get("userEmail")
                    .and_then(Value::as_str)
                    .and_then(redact_email_hint)
                    .or_else(|| companion_core::api_key_hint(Some(&clean_key)));
                status.error = None;
            } else {
                status.authenticated = false;
                let raw_err = parsed_error
                    .or_else(|| {
                        if !res.stderr.trim().is_empty() {
                            Some(res.stderr)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| "Grok Build authentication probe failed".to_string());
                status.error = Some(sanitize_error_text(&raw_err, &[&clean_key], 300));
            }
        }
        Err(err) => {
            status.authenticated = false;
            status.error = Some(sanitize_error_text(&err, &[&clean_key], 300));
        }
    }

    status
}

struct CommandCapture {
    success: bool,
    stdout: String,
    stderr: String,
}

async fn run_bounded_command(
    program: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    env: &AgentRuntimeEnv,
) -> Result<CommandCapture, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    scrub_child_env(&mut cmd, env);
    if let Some(ref path_env) = env.path_env {
        cmd.env("PATH", path_env);
    }
    configure_process_group(&mut cmd);

    execute_bounded_cmd(cmd, stdin_bytes, timeout).await
}

async fn execute_bounded_cmd(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<CommandCapture, String> {
    let mut child = cmd.spawn().map_err(|err| format!("spawn failed: {err}"))?;
    let child_pid = child.id();

    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let Some(mut out) = stdout else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = (&mut out)
            .take(MAX_PROBE_OUTPUT_BYTES as u64)
            .read_to_end(&mut buf)
            .await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let stderr_task = tokio::spawn(async move {
        let Some(mut err) = stderr else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = (&mut err)
            .take(MAX_PROBE_OUTPUT_BYTES as u64)
            .read_to_end(&mut buf)
            .await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout_str = stdout_task.await.unwrap_or_default();
            let stderr_str = stderr_task.await.unwrap_or_default();
            Ok(CommandCapture {
                success: status.success(),
                stdout: stdout_str,
                stderr: stderr_str,
            })
        }
        Ok(Err(err)) => {
            terminate_process_tree(child_pid).await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            Err(format!("wait failed: {err}"))
        }
        Err(_) => {
            terminate_process_tree(child_pid).await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            Err(format!("timed out after {}s", timeout.as_secs()))
        }
    }
}

fn parse_cli_version(raw: &str, prefix: &str) -> Option<String> {
    let first_line = raw.lines().find(|l| !l.trim().is_empty())?.trim();
    let stripped = first_line.strip_prefix(prefix).unwrap_or(first_line).trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

fn parse_claude_version(raw: &str) -> Option<String> {
    let first_line = raw.lines().find(|l| !l.trim().is_empty())?.trim();
    let first_token = first_line.split_whitespace().next()?;
    if first_token.is_empty() {
        None
    } else {
        Some(first_token.to_string())
    }
}
