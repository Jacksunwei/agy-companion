use std::fs;
use std::path::Path;
use std::time::Duration;

use companion_core::{AgentProviderId, AuthStore, Config, FileAuthStore, GrokBuildCredentials};
use companion_providers::agents::AgentRuntimeEnv;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::run_mcp_server;

#[cfg(unix)]
fn write_executable_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    fs::write(&path, body).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    path
}

fn write_test_config(tmp: &TempDir, mutate: impl FnOnce(&mut Config)) -> std::path::PathBuf {
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config {
        usage_dir: Some(tmp.path().join("data").join("usage")),
        ..Config::default()
    };
    mutate(&mut cfg);
    cfg.save_secure(&cfg_path).expect("save config");
    cfg_path
}

async fn send_msg(writer: &mut tokio::io::DuplexStream, msg: &Value) {
    let mut line = serde_json::to_string(msg).expect("serialize");
    line.push('\n');
    writer.write_all(line.as_bytes()).await.expect("write");
    writer.flush().await.expect("flush");
}

async fn read_msg<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("read timeout")
        .expect("read line");
    assert!(n > 0, "unexpected EOF waiting for MCP response");
    serde_json::from_str(line.trim()).expect("valid JSON-RPC response")
}

#[tokio::test]
async fn mcp_initialize_ping_and_tools_list() {
    let tmp = TempDir::new().expect("temp");
    let cfg_path = write_test_config(&tmp, |_| {});

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path),
        AgentRuntimeEnv {
            home_dir: Some(tmp.path().to_path_buf()),
            ..Default::default()
        },
    ));

    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }
        }),
    )
    .await;
    let init_resp = read_msg(&mut rx).await;
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(
        init_resp["result"]["serverInfo"]["name"],
        "agy-companion-agent"
    );

    send_msg(
        &mut tx,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    send_msg(
        &mut tx,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    )
    .await;
    let ping_resp = read_msg(&mut rx).await;
    assert_eq!(ping_resp["id"], 2);
    assert_eq!(ping_resp["result"], json!({}));

    send_msg(
        &mut tx,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    )
    .await;
    let tools_resp = read_msg(&mut rx).await;
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["delegate", "agents_status"]);

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_delegate_live_reload_session_resume_mismatch_and_c1_hygiene() {
    let tmp = TempDir::new().expect("temp");
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();

    // Start with codex disabled
    let cfg_path = write_test_config(&tmp, |cfg| {
        cfg.agent_providers.codex.enabled = false;
    });

    let invocations_log = tmp.path().join("invocations.log");
    let codex_script = format!(
        r#"#!/bin/sh
echo "$*" >> {invocations_log:?}
printf '%s\n' '{{"type":"thread.started","thread_id":"thr_session_01"}}'
printf '%s\n' '{{"type":"item.started","item":{{"id":"1","type":"command_execution"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"id":"2","type":"agent_message","text":"SECRET_SUBAGENT_REPLY_TEXT"}}}}'
printf '%s\n' '{{"type":"turn.completed","usage":{{"input_tokens":500,"output_tokens":42}}}}'
"#,
    );
    let codex_bin = write_executable_script(tmp.path(), "codex", &codex_script);

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path.clone()),
        env,
    ));

    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    // 1) Disabled provider returns actionable error
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "SECRET_PROMPT_ALPHA",
                    "cwd": repo_a.to_string_lossy()
                }
            }
        }),
    )
    .await;
    let resp1 = read_msg(&mut rx).await;
    assert_eq!(resp1["result"]["isError"], true);
    let err_text = resp1["result"]["content"][0]["text"].as_str().unwrap();
    assert!(err_text.contains("disabled"), "{err_text}");
    assert!(
        err_text.contains("Settings -> Agent providers"),
        "{err_text}"
    );

    // 2) Enable codex on disk WITHOUT restarting MCP server -> live reload picks it up
    let mut reloaded = Config::load_or_default(&cfg_path).unwrap();
    reloaded.agent_providers.codex.enabled = true;
    reloaded.save_secure(&cfg_path).unwrap();

    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "_meta": { "progressToken": "tok-11" },
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "SECRET_PROMPT_BETA",
                    "cwd": repo_a.to_string_lossy(),
                    "session_id": "custom-sess"
                }
            }
        }),
    )
    .await;

    // Drain optional progress notifications until response id=11 arrives
    let mut saw_progress = false;
    let resp2 = loop {
        let msg = read_msg(&mut rx).await;
        if msg.get("method").and_then(Value::as_str) == Some("notifications/progress") {
            assert_eq!(msg["params"]["progressToken"], "tok-11");
            saw_progress = true;
            continue;
        }
        break msg;
    };
    assert!(saw_progress, "expected progress notification");
    assert_eq!(resp2["id"], 11);
    assert!(resp2["result"].get("isError").is_none(), "{resp2}");
    let text2 = resp2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text2.contains("SECRET_SUBAGENT_REPLY_TEXT"), "{text2}");
    assert!(text2.contains("Codex CLI · session custom-sess"), "{text2}");
    assert!(text2.contains("in 500, out 42"), "{text2}");

    // C1 check: agent-sessions.json must NEVER contain prompts or replies
    let sessions_raw =
        fs::read_to_string(tmp.path().join("data/agent-sessions.json")).expect("sessions json");
    assert!(
        !sessions_raw.contains("SECRET_PROMPT_BETA"),
        "{sessions_raw}"
    );
    assert!(
        !sessions_raw.contains("SECRET_SUBAGENT_REPLY_TEXT"),
        "{sessions_raw}"
    );
    assert!(sessions_raw.contains("thr_session_01"), "{sessions_raw}");

    // 3) Follow-up in same repo_a resumes thr_session_01
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "follow up",
                    "cwd": repo_a.to_string_lossy(),
                    "session_id": "custom-sess"
                }
            }
        }),
    )
    .await;
    let resp3 = read_msg(&mut rx).await;
    assert!(resp3["result"].get("isError").is_none(), "{resp3}");

    // 4) Same session_id in DIFFERENT repo_b must fail closed
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "wrong dir",
                    "cwd": repo_b.to_string_lossy(),
                    "session_id": "custom-sess"
                }
            }
        }),
    )
    .await;
    let resp4 = read_msg(&mut rx).await;
    assert_eq!(resp4["result"]["isError"], true);
    let err4 = resp4["result"]["content"][0]["text"].as_str().unwrap();
    assert!(err4.contains("bound to"), "{err4}");

    // 5) With new_session=true in repo_b, starts fresh
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "fresh in b",
                    "cwd": repo_b.to_string_lossy(),
                    "session_id": "custom-sess",
                    "new_session": true
                }
            }
        }),
    )
    .await;
    let resp5 = read_msg(&mut rx).await;
    assert!(resp5["result"].get("isError").is_none(), "{resp5}");

    let log_lines: Vec<String> = fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(log_lines.len(), 3);
    assert!(!log_lines[0].contains("resume"));
    assert!(log_lines[1].contains("exec resume"));
    assert!(log_lines[1].contains("thr_session_01"));
    assert!(!log_lines[2].contains("resume"));

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_agents_status_reports_fresh_state_without_secrets() {
    let tmp = TempDir::new().expect("temp");
    let cfg_path = write_test_config(&tmp, |cfg| {
        cfg.agent_providers.claude.enabled = true;
        cfg.agent_providers.grok_build.enabled = true;
    });
    let secret = "grok_secret_do_not_expose_8888";
    let auth_store = FileAuthStore::for_config_path(&cfg_path).unwrap();
    auth_store
        .save_grok_build(&GrokBuildCredentials::parse(secret).unwrap())
        .unwrap();

    let claude_bin = write_executable_script(
        tmp.path(),
        "claude",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "2.1.330 (Claude Code)"; exit 0; fi
if [ "$1" = "auth" ]; then echo '{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"pro"}'; exit 0; fi
exit 1
"#,
    );

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let env = AgentRuntimeEnv {
        claude_bin: Some(claude_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path),
        env,
    ));

    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "agents_status", "arguments": {} }
        }),
    )
    .await;
    let resp = read_msg(&mut rx).await;
    assert_eq!(resp["id"], 20);
    assert!(resp["result"].get("isError").is_none());
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains(secret), "{text}");
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["providers"]["claude"]["enabled"], true);
    assert_eq!(
        parsed["providers"]["claude"]["runtime"]["authenticated"],
        true
    );
    assert_eq!(parsed["providers"]["grok-build"]["enabled"], true);
    assert_eq!(
        parsed["providers"]["grok-build"]["runtime"]["authenticated"],
        true
    );
    assert_eq!(
        parsed["providers"]["grok-build"]["runtime"]["account_hint"],
        "grok...8888"
    );

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_notifications_cancelled_and_concurrent_same_session_rejection() {
    let tmp = TempDir::new().expect("temp");
    let workspace = tmp.path().join("repo");
    fs::create_dir_all(&workspace).unwrap();

    let cfg_path = write_test_config(&tmp, |cfg| {
        cfg.agent_providers.codex.enabled = true;
    });

    let started_flag = tmp.path().join("started");
    let codex_bin = write_executable_script(
        tmp.path(),
        "codex",
        &format!(
            r#"#!/bin/sh
touch {started_flag:?}
sleep 30
"#
        ),
    );

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path),
        env,
    ));

    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    // Start long-running request id=30
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "slow job",
                    "cwd": workspace.to_string_lossy(),
                    "session_id": "shared-sess"
                }
            }
        }),
    )
    .await;

    for _ in 0..40 {
        if started_flag.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(started_flag.exists());

    // Overlapping call id=31 on the SAME session must fail immediately
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "overlap",
                    "cwd": workspace.to_string_lossy(),
                    "session_id": "shared-sess"
                }
            }
        }),
    )
    .await;
    let overlap_resp = read_msg(&mut rx).await;
    assert_eq!(overlap_resp["id"], 31);
    assert_eq!(overlap_resp["result"]["isError"], true);
    assert!(
        overlap_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("already running")
    );

    // Cancel id=30
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 30 }
        }),
    )
    .await;
    let cancel_resp = read_msg(&mut rx).await;
    assert_eq!(cancel_resp["id"], 30);
    assert_eq!(cancel_resp["result"]["isError"], true);
    assert!(
        cancel_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );

    let _ = AgentProviderId::Codex;

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_duplicate_in_flight_request_id_returns_invalid_request_without_cancelling_first() {
    let tmp = TempDir::new().expect("temp");
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();

    let cfg_path = write_test_config(&tmp, |cfg| {
        cfg.agent_providers.codex.enabled = true;
    });

    let started_flag = tmp.path().join("started_dup");
    let codex_bin = write_executable_script(
        tmp.path(),
        "codex",
        &format!(
            r#"#!/bin/sh
touch {started_flag:?}
sleep 30
"#
        ),
    );

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path),
        env,
    ));

    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    // First in-flight call with id=40
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "first job",
                    "cwd": repo_a.to_string_lossy()
                }
            }
        }),
    )
    .await;

    for _ in 0..40 {
        if started_flag.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(started_flag.exists());

    // Duplicate in-flight id=40 on a DIFFERENT workspace must fail with -32600 (ERR_INVALID_REQUEST)
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "duplicate id",
                    "cwd": repo_b.to_string_lossy()
                }
            }
        }),
    )
    .await;

    let dup_resp = read_msg(&mut rx).await;
    assert_eq!(dup_resp["id"], 40);
    assert_eq!(dup_resp["error"]["code"], -32600);
    assert!(
        dup_resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("duplicate in-flight request id"),
        "{dup_resp}"
    );

    // First request id=40 must still be registered in active_requests and cancellable
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 40 }
        }),
    )
    .await;

    let cancel_resp = read_msg(&mut rx).await;
    assert_eq!(cancel_resp["id"], 40);
    assert_eq!(cancel_resp["result"]["isError"], true);
    assert!(
        cancel_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cancelled"),
        "{cancel_resp}"
    );

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_conversation_id_isolates_sessions_and_clarifies_flight_collisions() {
    let tmp = TempDir::new().expect("temp");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).expect("repo");
    let cfg_path = write_test_config(&tmp, |cfg| {
        cfg.agent_providers.codex.enabled = true;
    });
    let started_flag = tmp.path().join("codex-started");
    let release_flag = tmp.path().join("codex-release");

    let codex_bin = write_executable_script(
        tmp.path(),
        "fake-codex-conv",
        &format!(
            r#"#!/bin/sh
cat >/dev/null
tid="tid-$(date +%s%N)-$$"
if [ "$2" = "resume" ]; then
  echo '{{"type":"thread.started","thread_id":"resumed"}}'
  echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"resumed-ok"}}}}'
  exit 0
fi
: > "{started}"
i=0
while [ ! -f "{release}" ] && [ "$i" -lt 100 ]; do
  sleep 0.02
  i=$((i + 1))
done
echo '{{"type":"thread.started","thread_id":"'"$tid"'"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"fresh-ok"}}}}'
"#,
            started = started_flag.display(),
            release = release_flag.display(),
        ),
    );

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let server_handle = tokio::spawn(run_mcp_server(
        BufReader::new(server_in),
        server_out,
        Some(cfg_path),
        AgentRuntimeEnv {
            codex_bin: Some(codex_bin),
            home_dir: Some(tmp.path().to_path_buf()),
            ..Default::default()
        },
    ));
    let mut tx = client_in;
    let mut rx = BufReader::new(client_out);

    // 1. Start call in conv-alpha (blocks until release_flag is created)
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "task A",
                    "cwd": repo.to_string_lossy(),
                    "conversation_id": "conv-alpha"
                }
            }
        }),
    )
    .await;
    for _ in 0..100 {
        if started_flag.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started_flag.exists());

    // 2. Concurrent call in same conv-alpha collides with clear conversation-scoped message
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "task A2",
                    "cwd": repo.to_string_lossy(),
                    "conversation_id": "conv-alpha"
                }
            }
        }),
    )
    .await;
    let collision = read_msg(&mut rx).await;
    assert_eq!(collision["id"], 2);
    assert_eq!(collision["result"]["isError"], true);
    let collision_text = collision["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        collision_text.contains("cannot start right now")
            && collision_text.contains("already running for this conversation"),
        "{collision_text}"
    );

    // 3. Concurrent call in conv-beta (different conversation_id, same cwd) succeeds in parallel
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "task B",
                    "cwd": repo.to_string_lossy(),
                    "conversation_id": "conv-beta"
                }
            }
        }),
    )
    .await;
    fs::write(&release_flag, b"go").expect("release");

    let r_a = read_msg(&mut rx).await;
    let r_b = read_msg(&mut rx).await;
    assert_ne!(r_a["result"]["isError"], true, "{r_a}");
    assert_ne!(r_b["result"]["isError"], true, "{r_b}");

    // 4. Follow-up in conv-alpha resumes cleanly
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "follow up A",
                    "cwd": repo.to_string_lossy(),
                    "conversation_id": "conv-alpha"
                }
            }
        }),
    )
    .await;
    let r_resume = read_msg(&mut rx).await;
    assert_eq!(r_resume["id"], 4);
    assert!(
        r_resume["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("resumed-ok"),
        "{r_resume}"
    );

    // 5. Same conv-alpha + explicit session_id starts a distinct parallel thread (fresh-ok)
    send_msg(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "parallel A",
                    "cwd": repo.to_string_lossy(),
                    "conversation_id": "conv-alpha",
                    "session_id": "worker-1"
                }
            }
        }),
    )
    .await;
    let r_parallel = read_msg(&mut rx).await;
    assert_eq!(r_parallel["id"], 5);
    assert!(
        r_parallel["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("fresh-ok"),
        "{r_parallel}"
    );

    drop(tx);
    server_handle.await.expect("join").expect("clean exit");
}
