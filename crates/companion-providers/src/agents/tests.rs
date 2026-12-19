use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use companion_core::{AgentMode, AgentProviderId, SecretString};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};

use super::probe::{
    probe_agent_with_env, probe_all_agents_with_env, setup_grok_build_runtime_with_env,
};
use super::process_tree::{
    MAX_STDERR_BYTES, MAX_STREAM_LINE_BYTES, read_bounded_line, read_capped_stderr,
};
use super::{
    AgentHarnessRuntimeStatus, AgentProvidersStatus, AgentRunError, AgentRunRequest,
    AgentRuntimeEnv, redact_email_hint, run_agent_with_env, validate_agent_cwd,
    workspace_session_key,
};

#[cfg(unix)]
fn write_executable_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    fs::write(&path, body).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    path
}

#[test]
fn debug_redacts_prompt_and_grok_api_key() {
    let req = AgentRunRequest {
        agent: AgentProviderId::GrokBuild,
        prompt: "SECRET_USER_PROMPT_DO_NOT_LOG".to_string(),
        cwd: std::path::PathBuf::from("/tmp/repo"),
        mode: AgentMode::Plan,
        model: Some("grok-4.7".to_string()),
        reasoning_effort: Some("high".to_string()),
        resume_session_id: None,
        grok_api_key: Some(SecretString::new("grok_super_secret_token_9999")),
        data_dir: std::path::PathBuf::from("/tmp/data"),
    };
    let dbg = format!("{req:?}");
    assert!(!dbg.contains("SECRET_USER_PROMPT_DO_NOT_LOG"), "{dbg}");
    assert!(!dbg.contains("grok_super_secret_token_9999"), "{dbg}");
    assert!(dbg.contains("[REDACTED]"), "{dbg}");
    assert!(dbg.contains("prompt_bytes"), "{dbg}");
}

#[test]
fn runtime_status_round_trips_json() {
    let status = AgentProvidersStatus {
        codex: AgentHarnessRuntimeStatus {
            cli_found: true,
            cli_version: Some("0.149.1".to_string()),
            authenticated: true,
            auth_source: Some("chatgpt_oauth".to_string()),
            account_hint: Some("j***@example.com".to_string()),
            plan_hint: Some("pro".to_string()),
            runtime_ready: true,
            error: None,
        },
        claude: AgentHarnessRuntimeStatus::default(),
        grok_build: AgentHarnessRuntimeStatus {
            cli_found: true,
            cli_version: Some("node 24.16.0".to_string()),
            authenticated: false,
            auth_source: None,
            account_hint: None,
            plan_hint: None,
            runtime_ready: true,
            error: None,
        },
        checked_at_ms: 1_700_000_000_000,
    };

    let json = serde_json::to_string(&status).expect("serialize");
    let decoded: AgentProvidersStatus = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded, status);
}

#[test]
fn validate_agent_cwd_expands_home_canonicalizes_and_rejects_plugins_dir() {
    let tmp = TempDir::new().expect("temp");
    let home = tmp.path().join("home");
    let repo = home.join("workspace").join("repo");
    let plugins = home
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("agy-companion");
    fs::create_dir_all(&repo).expect("mkdir repo");
    fs::create_dir_all(&plugins).expect("mkdir plugins");
    let file = tmp.path().join("file.txt");
    fs::write(&file, "hi").expect("write file");

    let resolved = validate_agent_cwd("~/workspace/repo", Some(&home)).expect("expand ~");
    assert_eq!(resolved, fs::canonicalize(&repo).unwrap());

    assert!(matches!(
        validate_agent_cwd("", Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_agent_cwd("relative/path", Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_agent_cwd(&format!("{}/../repo", repo.display()), Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_agent_cwd(&file.to_string_lossy(), Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_agent_cwd("~/.gemini/config/plugins/agy-companion", Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_agent_cwd(&plugins.to_string_lossy(), Some(&home)),
        Err(AgentRunError::InvalidCwd(_))
    ));

    let key1 = workspace_session_key(&resolved);
    let key2 = workspace_session_key(&resolved);
    assert_eq!(key1, key2);
    assert!(key1.starts_with("workspace-"));
    assert_eq!(key1.len(), "workspace-".len() + 12);
}

#[test]
fn redact_email_hint_masks_local_part() {
    assert_eq!(
        redact_email_hint("alice@example.com").as_deref(),
        Some("a***@example.com")
    );
    assert_eq!(redact_email_hint("   "), None);
}

#[cfg(unix)]
#[tokio::test]
async fn codex_runner_fresh_and_resume_argv_stdin_usage_and_env_scrubbing() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    let log_dir = tmp.path().join("logs");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    let args_log = log_dir.join("args.json");
    let stdin_log = log_dir.join("stdin.txt");
    let env_log = log_dir.join("env.txt");
    let pwd_log = log_dir.join("pwd.txt");

    let script = format!(
        r#"#!/bin/sh
python3 -c '
import json, os, sys
open(sys.argv[1], "w").write(json.dumps(sys.argv[5:]))
open(sys.argv[2], "w").write(sys.stdin.read())
open(sys.argv[3], "w").write(json.dumps({{k: os.environ.get(k) for k in ["CLOUD_CODE_URL","GOOGLE_GEMINI_BASE_URL","GEMINI_API_KEY","AGY_COMPANION_TOKEN","ANTIGRAVITY_CSRF_TOKEN"]}}))
open(sys.argv[4], "w").write(os.getcwd())
' {args_log:?} {stdin_log:?} {env_log:?} {pwd_log:?} "$@"
printf '%s\n' '{{"type":"thread.started","thread_id":"thr_abc123"}}'
printf '%s\n' '{{"type":"item.started","item":{{"id":"it1","type":"command_execution"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"id":"it2","type":"agent_message","text":"Codex fixed it"}}}}'
printf '%s\n' '{{"type":"turn.completed","usage":{{"input_tokens":100,"cached_input_tokens":40,"output_tokens":25,"reasoning_tokens":7}}}}'
"#,
    );
    let codex_bin = write_executable_script(tmp.path(), "codex", &script);

    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        extra_env_before_scrub: vec![
            (
                OsString::from("CLOUD_CODE_URL"),
                OsString::from("http://127.0.0.1:24141"),
            ),
            (
                OsString::from("GOOGLE_GEMINI_BASE_URL"),
                OsString::from("http://127.0.0.1:24141"),
            ),
            (
                OsString::from("GEMINI_API_KEY"),
                OsString::from("agy-companion-local"),
            ),
            (
                OsString::from("AGY_COMPANION_TOKEN"),
                OsString::from("secret"),
            ),
            (
                OsString::from("ANTIGRAVITY_CSRF_TOKEN"),
                OsString::from("csrf"),
            ),
        ],
        ..Default::default()
    };

    let (tx, mut rx) = mpsc::channel(16);
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // 1) Fresh Plan mode
    let outcome = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::Codex,
            prompt: "inspect auth".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Plan,
            model: Some("gpt-5.4".to_string()),
            reasoning_effort: Some("high".to_string()),
            resume_session_id: None,
            grok_api_key: None,
            data_dir: data_dir.clone(),
        },
        Some(tx),
        cancel_rx.clone(),
        &env,
    )
    .await
    .expect("fresh plan");

    assert_eq!(outcome.text, "Codex fixed it");
    assert_eq!(outcome.external_session_id, "thr_abc123");
    assert_eq!(outcome.model.as_deref(), Some("gpt-5.4"));
    let usage = outcome.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.cached_tokens, Some(40));
    assert_eq!(usage.output_tokens, Some(25));
    assert_eq!(usage.reasoning_tokens, Some(7));

    let argv: Vec<String> = serde_json::from_str(&fs::read_to_string(&args_log).unwrap()).unwrap();
    let canonical_ws = fs::canonicalize(&workspace).unwrap();
    assert_eq!(
        argv,
        vec![
            "exec",
            "--json",
            "-C",
            &canonical_ws.to_string_lossy(),
            "--skip-git-repo-check",
            "-m",
            "gpt-5.4",
            "-c",
            "model_reasoning_effort=\"high\"",
            "-s",
            "read-only",
            "-c",
            "approval_policy=\"never\"",
            "-",
        ]
    );
    assert_eq!(fs::read_to_string(&stdin_log).unwrap(), "inspect auth");

    let scrubbed_env: Value = serde_json::from_str(&fs::read_to_string(&env_log).unwrap()).unwrap();
    for key in [
        "CLOUD_CODE_URL",
        "GOOGLE_GEMINI_BASE_URL",
        "GEMINI_API_KEY",
        "AGY_COMPANION_TOKEN",
        "ANTIGRAVITY_CSRF_TOKEN",
    ] {
        assert!(
            scrubbed_env[key].is_null(),
            "env var {key} leaked: {scrubbed_env}"
        );
    }

    let mut progress = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        progress.push(ev.summary);
    }
    assert!(!progress.is_empty());

    // 2) Fresh Agent mode
    run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::Codex,
            prompt: "apply edit".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Agent,
            model: None,
            reasoning_effort: None,
            resume_session_id: None,
            grok_api_key: None,
            data_dir: data_dir.clone(),
        },
        None,
        cancel_rx.clone(),
        &env,
    )
    .await
    .expect("fresh agent");

    let agent_argv: Vec<String> =
        serde_json::from_str(&fs::read_to_string(&args_log).unwrap()).unwrap();
    assert!(!agent_argv.contains(&"-s".to_string()));
    assert!(!agent_argv.contains(&"workspace-write".to_string()));
    assert!(agent_argv.contains(&"--approve-for-me".to_string()));

    // 3) Resume Agent mode (NO -s, NO -C, NO --approve-for-me, uses current_dir)
    run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::Codex,
            prompt: "follow up".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Agent,
            model: Some("gpt-5.4".to_string()),
            reasoning_effort: None,
            resume_session_id: Some("thr_abc123".to_string()),
            grok_api_key: None,
            data_dir,
        },
        None,
        cancel_rx,
        &env,
    )
    .await
    .expect("resume agent");

    let resume_argv: Vec<String> =
        serde_json::from_str(&fs::read_to_string(&args_log).unwrap()).unwrap();
    assert_eq!(
        resume_argv,
        vec![
            "exec",
            "resume",
            "--json",
            "--skip-git-repo-check",
            "-m",
            "gpt-5.4",
            "-c",
            "sandbox_mode=\"workspace-write\"",
            "-c",
            "approval_policy=\"on-request\"",
            "thr_abc123",
            "-",
        ]
    );
    assert!(!resume_argv.contains(&"-s".to_string()));
    assert!(!resume_argv.contains(&"-C".to_string()));
    assert!(!resume_argv.contains(&"--approve-for-me".to_string()));
    assert_eq!(
        fs::canonicalize(fs::read_to_string(&pwd_log).unwrap()).unwrap(),
        canonical_ws
    );
}

#[cfg(unix)]
#[tokio::test]
async fn claude_runner_plan_agent_resume_and_auto_rejection_fail_closed() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let args_log = tmp.path().join("claude_args.json");
    let stdin_log = tmp.path().join("claude_stdin.txt");

    let script = format!(
        r#"#!/bin/sh
python3 -c '
import json, sys
open(sys.argv[1], "w").write(json.dumps(sys.argv[3:]))
open(sys.argv[2], "w").write(sys.stdin.read())
' {args_log:?} {stdin_log:?} "$@"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"11111111-2222-3333-4444-555555555555","model":"claude-opus-4-6"}}'
printf '%s\n' '{{"type":"assistant","session_id":"11111111-2222-3333-4444-555555555555","message":{{"model":"claude-opus-4-6","content":[{{"type":"tool_use","name":"Read"}},{{"type":"text","text":"Working on it"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"duration_ms":321,"result":"All checks pass","session_id":"11111111-2222-3333-4444-555555555555","total_cost_usd":0.042,"usage":{{"input_tokens":50,"cache_read_input_tokens":20,"cache_creation_input_tokens":10,"output_tokens":30}}}}'
"#,
    );
    let claude_bin = write_executable_script(tmp.path(), "claude", &script);
    let env = AgentRuntimeEnv {
        claude_bin: Some(claude_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let out = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::Claude,
            prompt: "review diff".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Plan,
            model: Some("sonnet".to_string()),
            reasoning_effort: Some("high".to_string()),
            resume_session_id: Some("prev_sid".to_string()),
            grok_api_key: None,
            data_dir: data_dir.clone(),
        },
        None,
        cancel_rx.clone(),
        &env,
    )
    .await
    .expect("claude plan");

    assert_eq!(out.text, "All checks pass");
    assert_eq!(
        out.external_session_id,
        "11111111-2222-3333-4444-555555555555"
    );
    assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(out.duration_ms, 321);
    let usage = out.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(50));
    assert_eq!(usage.cached_tokens, Some(20));
    assert_eq!(usage.cache_write_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(30));
    assert_eq!(usage.cost_usd, Some(0.042));

    let argv: Vec<String> = serde_json::from_str(&fs::read_to_string(&args_log).unwrap()).unwrap();
    assert_eq!(
        argv,
        vec![
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompts",
            "none",
            "--permission-mode",
            "plan",
            "--model",
            "sonnet",
            "--effort",
            "high",
            "--resume",
            "prev_sid",
        ]
    );
    assert_eq!(fs::read_to_string(&stdin_log).unwrap(), "review diff");

    // Verify `auto` rejection fails closed without falling back to bypassPermissions
    let reject_script = r#"#!/bin/sh
printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"auto permission mode is disabled by organization policy","session_id":"sid_err"}'
"#;
    let reject_bin = write_executable_script(tmp.path(), "claude-reject", reject_script);
    let reject_env = AgentRuntimeEnv {
        claude_bin: Some(reject_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let err = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::Claude,
            prompt: "edit file".to_string(),
            cwd: workspace,
            mode: AgentMode::Agent,
            model: None,
            reasoning_effort: None,
            resume_session_id: None,
            grok_api_key: None,
            data_dir,
        },
        None,
        cancel_rx,
        &reject_env,
    )
    .await
    .expect_err("must fail closed on auto rejection");
    let msg = err.to_string();
    assert!(msg.contains("bypassPermissions"), "{msg}");
    assert!(msg.contains("--permission-mode auto"), "{msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn grok_build_runner_executes_with_real_node_or_mock_sdk_and_redacts_api_key() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    let sdk_dir = tmp.path().join("sdk");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&sdk_dir).unwrap();

    let call_log = tmp.path().join("sdk_calls.json");

    // Write a pure ESM mock `@cursor/sdk` entry that records calls and checks `store` is omitted!
    let mock_sdk = format!(
        r#"import fs from "node:fs";
const LOG = {call_log:?};
function record(entry) {{
  let prev = [];
  if (fs.existsSync(LOG)) prev = JSON.parse(fs.readFileSync(LOG, "utf8"));
  prev.push(entry);
  fs.writeFileSync(LOG, JSON.stringify(prev));
}}
export const Cursor = {{
  async me({{ apiKey }}) {{
    record({{ op: "me", hasKey: Boolean(apiKey) }});
    return {{ apiKeyName: "dev-key", userEmail: "dev@example.com", createdAt: "2026-01-01T00:00:00Z" }};
  }},
  models: {{
    async list({{ apiKey }}) {{
      record({{ op: "models.list", hasKey: Boolean(apiKey) }});
      return [{{
        id: "grok-4.7",
        aliases: [],
        parameters: [{{ id: "reasoning_effort", values: [{{ value: "low" }}, {{ value: "high" }}] }}]
      }}];
    }}
  }}
}};
export const Agent = {{
  async create(opts) {{
    record({{ op: "create", hasStore: Boolean(opts?.local?.store), cwd: opts?.local?.cwd, mode: opts?.mode, hasKey: Boolean(opts?.apiKey) }});
    return makeAgent("grok-agent-1", opts.apiKey);
  }},
  async resume(agentId, opts) {{
    record({{ op: "resume", agentId, hasStore: Boolean(opts?.local?.store), cwd: opts?.local?.cwd, mode: opts?.mode }});
    return makeAgent(agentId, opts.apiKey);
  }},
  async disposeLocalStores() {{}}
}};
function makeAgent(agentId, apiKey) {{
  return {{
    agentId,
    async send(prompt, opts) {{
      if (prompt.includes("TRIGGER_SECRET_ERROR")) {{
        throw new Error("boom with key " + apiKey);
      }}
      return {{
        async *stream() {{
          yield {{ type: "status", status: "RUNNING", message: "thinking" }};
          yield {{ type: "tool_call", name: "Read", status: "completed" }};
        }},
        async wait() {{
          return {{
            status: "finished",
            result: "Grok completed: " + prompt,
            model: opts.model,
            durationMs: 250,
            usage: {{ inputTokens: 120, outputTokens: 30, cacheReadTokens: 15, cacheWriteTokens: 5, reasoningTokens: 9 }}
          }};
        }}
      }};
    }},
    async getUsage() {{
      return {{ cost: {{ chargedCents: 12.5, rawCostCents: 15.0 }} }};
    }},
    close() {{}}
  }};
}}
"#
    );
    fs::write(sdk_dir.join("index.mjs"), mock_sdk).unwrap();

    // Only run this test with real `node` if node >= 22.13 is available on the machine;
    // otherwise skip gracefully to a mock node script.
    let base_env = AgentRuntimeEnv::from_process();
    let real_node = super::grok_build::resolve_node_binary(&base_env);
    let Some(node_bin) = real_node else {
        // Fallback: still verify AuthRequired when key is missing
        let (_tx, cancel_rx) = watch::channel(false);
        let err = run_agent_with_env(
            AgentRunRequest {
                agent: AgentProviderId::GrokBuild,
                prompt: "hi".to_string(),
                cwd: workspace,
                mode: AgentMode::Plan,
                model: None,
                reasoning_effort: None,
                resume_session_id: None,
                grok_api_key: None,
                data_dir,
            },
            None,
            cancel_rx,
            &base_env,
        )
        .await
        .expect_err("missing key");
        assert!(matches!(err, AgentRunError::AuthRequired(_)));
        return;
    };

    let env = AgentRuntimeEnv {
        node_bin: Some(node_bin),
        grok_sdk_dir: Some(sdk_dir),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    // Probe with API key -> Cursor.me + Cursor.models.list + email redaction
    let secret_key = "grok_test_secret_key_5555";
    let probe_res = probe_agent_with_env(
        AgentProviderId::GrokBuild,
        Some(secret_key),
        &data_dir,
        &env,
    )
    .await;
    assert!(probe_res.cli_found);
    assert!(probe_res.runtime_ready);
    assert!(probe_res.authenticated, "{probe_res:?}");
    assert_eq!(probe_res.auth_source.as_deref(), Some("grok_build_key"));
    assert_eq!(probe_res.account_hint.as_deref(), Some("d***@example.com"));

    // Run create
    let (ptx, mut prx) = mpsc::channel(16);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let out = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::GrokBuild,
            prompt: "hello grok".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Agent,
            model: Some("grok-4.7".to_string()),
            reasoning_effort: Some("high".to_string()),
            resume_session_id: None,
            grok_api_key: Some(SecretString::new(secret_key)),
            data_dir: data_dir.clone(),
        },
        Some(ptx),
        cancel_rx.clone(),
        &env,
    )
    .await
    .expect("grok run");

    assert_eq!(out.text, "Grok completed: hello grok");
    assert_eq!(out.external_session_id, "grok-agent-1");
    let usage = out.usage.expect("usage");
    assert_eq!(usage.input_tokens, Some(120));
    assert_eq!(usage.output_tokens, Some(30));
    assert_eq!(usage.cached_tokens, Some(15));
    assert_eq!(usage.cache_write_tokens, Some(5));
    assert_eq!(usage.reasoning_tokens, Some(9));
    assert_eq!(usage.cost_usd, Some(0.125));

    // Verify runner.mjs materialized with 0600 permissions
    let runner_path = data_dir
        .join("agent-runtimes")
        .join("grok-build")
        .join("runner.mjs");
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(&runner_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let mut progress_msgs = Vec::new();
    while let Ok(ev) = prx.try_recv() {
        progress_msgs.push(ev.summary);
    }
    assert!(
        progress_msgs
            .iter()
            .any(|s| s.contains("tool Read: completed"))
    );

    // Run resume
    let out2 = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::GrokBuild,
            prompt: "follow up".to_string(),
            cwd: workspace.clone(),
            mode: AgentMode::Plan,
            model: None,
            reasoning_effort: None,
            resume_session_id: Some("grok-agent-1".to_string()),
            grok_api_key: Some(SecretString::new(secret_key)),
            data_dir: data_dir.clone(),
        },
        None,
        cancel_rx.clone(),
        &env,
    )
    .await
    .expect("grok resume");
    assert_eq!(out2.external_session_id, "grok-agent-1");

    // Verify SDK received `hasStore: false` (C1!)
    let calls: Value = serde_json::from_str(&fs::read_to_string(&call_log).unwrap()).unwrap();
    let arr = calls.as_array().unwrap();
    assert!(
        arr.iter()
            .any(|c| c["op"] == "create" && c["hasStore"] == false)
    );
    assert!(
        arr.iter()
            .any(|c| c["op"] == "resume" && c["hasStore"] == false)
    );

    // Error must NEVER leak apiKey
    let err = run_agent_with_env(
        AgentRunRequest {
            agent: AgentProviderId::GrokBuild,
            prompt: "TRIGGER_SECRET_ERROR".to_string(),
            cwd: workspace,
            mode: AgentMode::Plan,
            model: None,
            reasoning_effort: None,
            resume_session_id: None,
            grok_api_key: Some(SecretString::new(secret_key)),
            data_dir,
        },
        None,
        cancel_rx,
        &env,
    )
    .await
    .expect_err("error expected");
    assert!(!err.to_string().contains(secret_key), "{err}");
    assert!(err.to_string().contains("[REDACTED]"), "{err}");
}

#[tokio::test]
async fn bounded_line_reader_and_stderr_cap_enforce_limits() {
    let huge = vec![b'x'; MAX_STREAM_LINE_BYTES + 128];
    let mut reader = tokio::io::BufReader::new(huge.as_slice());
    let err = read_bounded_line(&mut reader, MAX_STREAM_LINE_BYTES)
        .await
        .expect_err("oversized line must fail closed");
    assert!(matches!(err, AgentRunError::OutputLimitExceeded { .. }));

    let large_stderr = vec![b'e'; MAX_STDERR_BYTES + 500];
    let captured = read_capped_stderr(large_stderr.as_slice(), MAX_STDERR_BYTES).await;
    assert!(captured.starts_with("...[stderr truncated]..."));
    assert!(captured.len() <= MAX_STDERR_BYTES + 64);
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_terminates_process_tree_including_grandchild() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let pid_file = tmp.path().join("grandchild.pid");
    let script = format!(
        r#"#!/bin/sh
sleep 30 &
echo $! > {pid_file:?}
wait
"#,
    );
    let codex_bin = write_executable_script(tmp.path(), "codex", &script);
    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let (cancel_tx, cancel_rx) = watch::channel(false);
    let handle = tokio::spawn(async move {
        run_agent_with_env(
            AgentRunRequest {
                agent: AgentProviderId::Codex,
                prompt: "hang".to_string(),
                cwd: workspace,
                mode: AgentMode::Plan,
                model: None,
                reasoning_effort: None,
                resume_session_id: None,
                grok_api_key: None,
                data_dir,
            },
            None,
            cancel_rx,
            &env,
        )
        .await
    });

    // Wait for grandchild pid file to appear
    for _ in 0..40 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let grandchild_pid: u32 = fs::read_to_string(&pid_file)
        .expect("grandchild pid written")
        .trim()
        .parse()
        .expect("valid pid");

    cancel_tx.send(true).expect("send cancel");
    let res = handle.await.expect("join");
    assert!(matches!(res, Err(AgentRunError::Cancelled)), "{res:?}");

    // Confirm grandchild is dead
    let alive = std::process::Command::new("/bin/kill")
        .args(["-0", &grandchild_pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(!alive, "grandchild PID {grandchild_pid} survived cancel");
}

#[cfg(unix)]
#[tokio::test]
async fn probe_all_agents_reads_codex_claude_grok_and_setup_installs_sdk() {
    let tmp = TempDir::new().expect("temp");
    let home = tmp.path().join("home");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    // Fake ~/.codex/auth.json with non-secret JWT claim
    let jwt_payload = URL_SAFE_NO_PAD.encode(
        br#"{"email":"jack@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
    );
    let fake_jwt = format!("eyJhbGciOiJub25lIn0.{jwt_payload}.sig");
    fs::write(
        home.join(".codex/auth.json"),
        serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": { "id_token": fake_jwt, "access_token": "raw_secret_access" }
        })
        .to_string(),
    )
    .unwrap();

    let codex_bin = write_executable_script(
        tmp.path(),
        "codex",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "codex-cli 0.149.1"; exit 0; fi
if [ "$1" = "login" ]; then echo "Logged in using ChatGPT"; exit 0; fi
exit 1
"#,
    );
    let claude_bin = write_executable_script(
        tmp.path(),
        "claude",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "2.1.330 (Claude Code)"; exit 0; fi
if [ "$1" = "auth" ]; then
  echo '{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"max","email":"claire@example.com"}'
  exit 0
fi
exit 1
"#,
    );
    let node_bin = write_executable_script(
        tmp.path(),
        "node",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "v24.16.0"; exit 0; fi
exit 1
"#,
    );
    let npm_bin = write_executable_script(
        tmp.path(),
        "npm",
        r#"#!/bin/sh
mkdir -p "node_modules/@cursor/sdk"
echo 'export const Cursor = {}; export const Agent = {};' > "node_modules/@cursor/sdk/index.mjs"
exit 0
"#,
    );

    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        claude_bin: Some(claude_bin),
        node_bin: Some(node_bin),
        npm_bin: Some(npm_bin),
        home_dir: Some(home),
        ..Default::default()
    };

    let status = probe_all_agents_with_env(true, Some("grok...3581"), &data_dir, &env).await;
    assert!(status.codex.cli_found);
    assert_eq!(status.codex.cli_version.as_deref(), Some("0.149.1"));
    assert!(status.codex.authenticated);
    assert_eq!(status.codex.auth_source.as_deref(), Some("chatgpt_oauth"));
    assert_eq!(
        status.codex.account_hint.as_deref(),
        Some("j***@example.com")
    );
    assert_eq!(status.codex.plan_hint.as_deref(), Some("pro"));

    assert!(status.claude.cli_found);
    assert_eq!(status.claude.cli_version.as_deref(), Some("2.1.330"));
    assert!(status.claude.authenticated);
    assert_eq!(
        status.claude.auth_source.as_deref(),
        Some("claude_subscription")
    );
    assert_eq!(status.claude.plan_hint.as_deref(), Some("max"));
    assert_eq!(
        status.claude.account_hint.as_deref(),
        Some("c***@example.com")
    );

    assert!(status.grok_build.cli_found);
    assert_eq!(
        status.grok_build.cli_version.as_deref(),
        Some("node 24.16.0")
    );
    assert!(status.grok_build.authenticated);
    assert_eq!(
        status.grok_build.account_hint.as_deref(),
        Some("grok...3581")
    );
    assert!(!status.grok_build.runtime_ready);

    // Setup installs @cursor/sdk into <data_dir>/agent-runtimes/grok-build
    let after_setup = setup_grok_build_runtime_with_env(&data_dir, &env)
        .await
        .expect("setup sdk");
    assert!(after_setup.runtime_ready);
    assert!(
        data_dir
            .join("agent-runtimes/grok-build/node_modules/@cursor/sdk/index.mjs")
            .exists()
    );

    // Reject xai- key locally during live probe
    let xai_probe = probe_agent_with_env(
        AgentProviderId::GrokBuild,
        Some("xai-wrong-key"),
        &data_dir,
        &env,
    )
    .await;
    assert!(!xai_probe.authenticated);
    assert!(
        xai_probe
            .error
            .as_deref()
            .is_some_and(|e| e.contains("grok.com/dashboard/api-keys"))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropped_cancel_sender_does_not_busy_loop_or_bypass_timeout() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    // 1) Dropping cancel_tx must let a fast run complete cleanly (no spin in read loop)
    let ok_bin = write_executable_script(
        tmp.path(),
        "codex-ok",
        r#"#!/bin/sh
sleep 0.05
printf '%s\n' '{"type":"thread.started","thread_id":"thr_drop_ok"}'
printf '%s\n' '{"type":"item.completed","item":{"id":"1","type":"agent_message","text":"done"}}'
"#,
    );
    let ok_env = AgentRuntimeEnv {
        codex_bin: Some(ok_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        timeout_override: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    let (cancel_tx, cancel_rx) = watch::channel(false);
    drop(cancel_tx);
    let out = tokio::time::timeout(
        Duration::from_secs(2),
        run_agent_with_env(
            AgentRunRequest {
                agent: AgentProviderId::Codex,
                prompt: "quick".to_string(),
                cwd: workspace.clone(),
                mode: AgentMode::Plan,
                model: None,
                reasoning_effort: None,
                resume_session_id: None,
                grok_api_key: None,
                data_dir: data_dir.clone(),
            },
            None,
            cancel_rx,
            &ok_env,
        ),
    )
    .await
    .expect("must not hang")
    .expect("must complete cleanly");
    assert_eq!(out.text, "done");

    // 2) Dropping cancel_tx when stdout hits EOF early but process keeps sleeping must STILL
    //    trigger timeout in the child.wait() select! rather than bypassing timeout!
    let hang_bin = write_executable_script(
        tmp.path(),
        "codex-hang-after-eof",
        r#"#!/bin/sh
exec 1>&-
sleep 30
"#,
    );
    let hang_env = AgentRuntimeEnv {
        codex_bin: Some(hang_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        timeout_override: Some(Duration::from_millis(120)),
        ..Default::default()
    };
    let (cancel_tx2, cancel_rx2) = watch::channel(false);
    drop(cancel_tx2);
    let err = tokio::time::timeout(
        Duration::from_secs(2),
        run_agent_with_env(
            AgentRunRequest {
                agent: AgentProviderId::Codex,
                prompt: "hang".to_string(),
                cwd: workspace,
                mode: AgentMode::Plan,
                model: None,
                reasoning_effort: None,
                resume_session_id: None,
                grok_api_key: None,
                data_dir,
            },
            None,
            cancel_rx2,
            &hang_env,
        ),
    )
    .await
    .expect("timeout must not be bypassed")
    .expect_err("must time out");
    assert!(matches!(err, AgentRunError::Timeout { .. }), "{err:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn login_agent_cli_flips_auth_and_rejects_grok_build() {
    use super::probe::login_agent_cli_with_env;

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");
    let state_file = tmp.path().join("claude-logged-in");

    let claude_bin = write_executable_script(
        tmp.path(),
        "claude-login-ok",
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.330 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "ok" > "{}"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -f "{}" ]; then
    echo '{{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"pro"}}'
  else
    echo '{{"loggedIn":false,"authMethod":"none"}}'
  fi
  exit 0
fi
exit 1
"#,
            state_file.display(),
            state_file.display(),
        ),
    );
    let env = AgentRuntimeEnv {
        claude_bin: Some(claude_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let status = login_agent_cli_with_env(AgentProviderId::Claude, &data_dir, &env)
        .await
        .expect("login succeeds");
    assert!(status.cli_found);
    assert!(status.authenticated);
    assert_eq!(status.plan_hint.as_deref(), Some("pro"));

    let grok_err = login_agent_cli_with_env(AgentProviderId::GrokBuild, &data_dir, &env)
        .await
        .expect_err("grok-build must be rejected");
    assert!(
        matches!(grok_err, AgentRunError::InvalidInput(_)),
        "{grok_err:?}"
    );

    let fail_bin = write_executable_script(
        tmp.path(),
        "claude-login-fail",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.330 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "browser launch failed" >&2
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{"loggedIn":false,"authMethod":"none"}'
  exit 0
fi
exit 1
"#,
    );
    let fail_env = AgentRuntimeEnv {
        claude_bin: Some(fail_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let fail_status = login_agent_cli_with_env(AgentProviderId::Claude, &data_dir, &fail_env)
        .await
        .expect("non-zero login still returns re-probed status");
    assert!(!fail_status.authenticated);
    assert!(
        fail_status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("browser launch failed")),
        "{fail_status:?}"
    );
}
