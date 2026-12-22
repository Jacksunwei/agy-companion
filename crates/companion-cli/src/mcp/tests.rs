use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use companion_core::codex_quota::CodexQuotaStore;
use companion_core::{
    AuthStore, CodexAuthMode, CodexCredentials, CodexRateLimitWindow, CodexRateLimitsSnapshot,
    CodexSignInBinding, Config, FileAuthStore, OpenCodeGoCredentials, OpenRouterCredentials,
    OpenRouterModelPriceRecord, OpenRouterQuotaStore, SecretString,
};
use companion_proxy::bridge::{
    FindModelsOutput, HEADER_CLIENT_HOOK_ACTIVE, HEADER_CLIENT_LS_ADDRESS, HEADER_TOOLS_HASH,
    ProviderStatusOutput,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::fallback::{FallbackCallError, FallbackOptions, handle_mcp_fallback_sync_with_options};
use super::forwarder::{McpLoopOptions, run_mcp_with_io};
use super::pid::{McpPidGuard, McpPidInfo, mcp_pid_filename, read_mcp_pid};
use super::upgrade::{build_mcp_upgrade_command, canonicalize_config_before_chdir};

async fn read_json_lines<R: tokio::io::AsyncRead + Unpin>(reader: R) -> Vec<Value> {
    let mut lines = BufReader::new(reader).lines();
    let mut out = Vec::new();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line).expect("stdout line must be valid JSON"));
    }
    out
}

#[tokio::test]
async fn mcp_initialize_server_discover_and_ping_work_offline() {
    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("config.json");
    let bridge_ro_path = temp.path().join("bridge-ro.json");

    let (stdin_tx, stdin_rx) = tokio::io::duplex(8192);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);

    let driver = tokio::spawn(async move {
        let mut tx = stdin_tx;
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover"}),
            json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":4,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}),
        ] {
            let line = format!("{req}\n");
            tx.write_all(line.as_bytes()).await.expect("write stdin");
        }
        tx.shutdown().await.expect("shutdown stdin");
    });

    run_mcp_with_io(
        stdin_rx,
        stdout_tx,
        McpLoopOptions {
            config_path,
            config_override: None,
            bridge_ro_path,
            resume_initialized: false,
            poll_interval: Duration::from_millis(50),
            upgrade_watcher: None,
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp loop exit");
    driver.await.expect("driver");

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(
        responses.len(),
        5,
        "notification produces no reply: {responses:?}"
    );

    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["error"]["code"], -32601);

    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        responses[1]["result"]["capabilities"]["tools"]["listChanged"],
        true
    );
    assert_eq!(
        responses[1]["result"]["serverInfo"]["name"],
        "agy-companion"
    );

    assert_eq!(responses[2]["id"], 3);
    assert_eq!(responses[2]["result"]["protocolVersion"], "2024-11-05");

    assert_eq!(responses[3]["id"], 4);
    assert_eq!(responses[3]["result"], json!({}));

    assert_eq!(responses[4]["id"], 5);
    let tools = responses[4]["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 2);
}

#[tokio::test]
async fn mcp_resume_initialized_emits_immediate_tools_list_changed() {
    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("config.json");
    let bridge_ro_path = temp.path().join("bridge-ro.json");

    let (mut stdin_tx, stdin_rx) = tokio::io::duplex(1024);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);
    stdin_tx.shutdown().await.expect("eof");

    run_mcp_with_io(
        stdin_rx,
        stdout_tx,
        McpLoopOptions {
            config_path,
            config_override: None,
            bridge_ro_path,
            resume_initialized: true,
            poll_interval: Duration::from_millis(50),
            upgrade_watcher: None,
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp loop exit");

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(responses.len(), 1);
    assert_eq!(
        responses[0],
        json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"})
    );
}

#[derive(Clone)]
struct MockBridgeState {
    bridge_ro_path: std::path::PathBuf,
    expected_token: Arc<std::sync::Mutex<String>>,
    tools_hash: Arc<std::sync::Mutex<String>>,
    requests: Arc<AtomicUsize>,
    saw_hook_header: Arc<AtomicBool>,
    rotate_on_401: Arc<AtomicBool>,
    port: u16,
}

async fn mock_bridge_handler(
    State(state): State<MockBridgeState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    if headers.contains_key(HEADER_CLIENT_HOOK_ACTIVE) {
        state.saw_hook_header.store(true, Ordering::SeqCst);
    }
    let _ = headers.get(HEADER_CLIENT_LS_ADDRESS);

    let auth_ok = {
        let token = state.expected_token.lock().unwrap().clone();
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(&format!("Bearer {token}"))
    };
    if !auth_ok {
        if state.rotate_on_401.swap(false, Ordering::SeqCst) {
            let new_token = "rotated_token_64chars_000000000000000000000000000000000000000000";
            *state.expected_token.lock().unwrap() = new_token.to_string();
            let payload = json!({
                "schema_version": 1,
                "pid": std::process::id() + 1,
                "port": state.port,
                "ro_token": new_token,
                "version": "0.5.7-dev.0",
                "started_at_ms": 2_000_000,
                "role": "bootstrap"
            });
            companion_core::write_atomic_secure(
                &state.bridge_ro_path,
                payload.to_string().as_bytes(),
            )
            .expect("rotate bridge-ro.json");
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let req: Value = serde_json::from_str(&body).expect("json body");
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let resp_json = match method {
        "tools/list" => json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}}),
        "tools/call" => {
            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"{\"ok\":true}"}],"isError":false}})
        }
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
    };

    let hash = state.tools_hash.lock().unwrap().clone();
    let mut resp = (StatusCode::OK, resp_json.to_string()).into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp.headers_mut().insert(
        HEADER_TOOLS_HASH,
        HeaderValue::from_str(&hash).expect("hash header"),
    );
    resp
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_retries_401_on_rotated_bridge_and_emits_list_changed_on_tools_hash_change() {
    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("config.json");
    let bridge_ro_path = temp.path().join("bridge-ro.json");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();

    let initial_token = "initial_token_64chars_000000000000000000000000000000000000000000";
    let state = MockBridgeState {
        bridge_ro_path: bridge_ro_path.clone(),
        expected_token: Arc::new(std::sync::Mutex::new(initial_token.to_string())),
        tools_hash: Arc::new(std::sync::Mutex::new("hash_v1_000000000".to_string())),
        requests: Arc::new(AtomicUsize::new(0)),
        saw_hook_header: Arc::new(AtomicBool::new(false)),
        rotate_on_401: Arc::new(AtomicBool::new(false)),
        port,
    };

    // Write initial bridge-ro.json with matching token so `initialize` records hash_v1.
    let initial_bridge = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "port": port,
        "ro_token": initial_token,
        "version": "0.5.6",
        "started_at_ms": 1_000_000,
        "role": "bootstrap"
    });
    companion_core::write_atomic_secure(&bridge_ro_path, initial_bridge.to_string().as_bytes())
        .expect("write initial bridge-ro.json");

    let router = Router::new()
        .route("/_bridge/v1/mcp", post(mock_bridge_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let (mut stdin_tx, stdin_rx) = tokio::io::duplex(8192);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);
    let mut stdout_lines = BufReader::new(stdout_rx).lines();

    let state_for_test = state.clone();
    let mcp_task = tokio::spawn(async move {
        run_mcp_with_io(
            stdin_rx,
            stdout_tx,
            McpLoopOptions {
                config_path,
                config_override: None,
                bridge_ro_path,
                resume_initialized: false,
                poll_interval: Duration::from_secs(60),
                upgrade_watcher: None,
                parent_watcher: None,
                enable_signals: false,
            },
            None,
        )
        .await
        .expect("mcp exit");
    });

    // 1. Initialize -> probes tools/list -> records hash_v1.
    stdin_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
        .await
        .unwrap();
    let init_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_line["id"], 1);
    assert!(state_for_test.saw_hook_header.load(Ordering::SeqCst));

    // 2. Simulate stale cached token + rotated token on next request AND a new tools hash.
    *state_for_test.expected_token.lock().unwrap() = "mismatch_triggers_401".to_string();
    *state_for_test.tools_hash.lock().unwrap() = "hash_v2_111111111".to_string();
    state_for_test.rotate_on_401.store(true, Ordering::SeqCst);

    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();

    // Expect `notifications/tools/list_changed` followed by `id: 2` response (or vice-versa).
    let line_a: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    let line_b: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    let msgs = [line_a, line_b];
    assert!(
        msgs.iter()
            .any(|m| m["method"] == "notifications/tools/list_changed"),
        "expected list_changed notification on hash change: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m["id"] == 2 && m["result"]["isError"] == false),
        "expected successful retried tools/call response: {msgs:?}"
    );

    stdin_tx.shutdown().await.unwrap();
    mcp_task.await.unwrap();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_bridge_watcher_emits_on_appearance_and_skips_unchanged_http_polls() {
    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("config.json");
    let bridge_ro_path = temp.path().join("bridge-ro.json");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();

    let token = "watch_token_64chars_00000000000000000000000000000000000000000000";
    let state = MockBridgeState {
        bridge_ro_path: bridge_ro_path.clone(),
        expected_token: Arc::new(std::sync::Mutex::new(token.to_string())),
        tools_hash: Arc::new(std::sync::Mutex::new("hash_watch_1".to_string())),
        requests: Arc::new(AtomicUsize::new(0)),
        saw_hook_header: Arc::new(AtomicBool::new(false)),
        rotate_on_401: Arc::new(AtomicBool::new(false)),
        port,
    };
    let router = Router::new()
        .route("/_bridge/v1/mcp", post(mock_bridge_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);
    let mut stdout_lines = BufReader::new(stdout_rx).lines();

    let bridge_ro_for_loop = bridge_ro_path.clone();
    let mcp_task = tokio::spawn(async move {
        run_mcp_with_io(
            stdin_rx,
            stdout_tx,
            McpLoopOptions {
                config_path,
                config_override: None,
                bridge_ro_path: bridge_ro_for_loop,
                resume_initialized: false,
                poll_interval: Duration::from_millis(30),
                upgrade_watcher: None,
                parent_watcher: None,
                enable_signals: false,
            },
            None,
        )
        .await
        .expect("mcp exit");
    });

    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        )
        .await
        .unwrap();
    let init_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_line["id"], 1);
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(
        state.requests.load(Ordering::SeqCst),
        0,
        "missing bridge-ro.json must make zero HTTP calls"
    );

    // Bridge comes online (None -> Some).
    let bridge_payload = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "port": port,
        "ro_token": token,
        "version": "0.5.7-dev.0",
        "started_at_ms": 1_500_000,
        "role": "bootstrap"
    });
    companion_core::write_atomic_secure(&bridge_ro_path, bridge_payload.to_string().as_bytes())
        .expect("write bridge-ro.json");

    let notif: Value = tokio::time::timeout(Duration::from_secs(2), stdout_lines.next_line())
        .await
        .expect("timeout waiting for list_changed")
        .unwrap()
        .map(|l| serde_json::from_str(&l).unwrap())
        .unwrap();
    assert_eq!(notif["method"], "notifications/tools/list_changed");
    assert_eq!(
        state.requests.load(Ordering::SeqCst),
        1,
        "bridge appearance should probe tools/list once"
    );

    // Unchanged bridge-ro.json across multiple watcher ticks must make zero extra HTTP calls.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        state.requests.load(Ordering::SeqCst),
        1,
        "unchanged bridge-ro.json must not emit periodic HTTP probes"
    );

    stdin_tx.shutdown().await.unwrap();
    mcp_task.await.unwrap();
    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_rejects_symlinked_bridge_ro_json_and_falls_back_to_ro_sqlite() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let config_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("usage");
    let cfg = Config {
        usage_dir: Some(usage_dir.clone()),
        ..Config::default()
    };
    cfg.save_secure(&config_path).expect("save config");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();
    let requests = Arc::new(AtomicUsize::new(0));
    let state = MockBridgeState {
        bridge_ro_path: temp.path().join("target-bridge.json"),
        expected_token: Arc::new(std::sync::Mutex::new("secret".to_string())),
        tools_hash: Arc::new(std::sync::Mutex::new("h1".to_string())),
        requests: Arc::clone(&requests),
        saw_hook_header: Arc::new(AtomicBool::new(false)),
        rotate_on_401: Arc::new(AtomicBool::new(false)),
        port,
    };
    let router = Router::new()
        .route("/_bridge/v1/mcp", post(mock_bridge_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let real_target = temp.path().join("real-bridge-ro.json");
    fs::write(
        &real_target,
        json!({
            "schema_version": 1,
            "pid": std::process::id(),
            "port": port,
            "ro_token": "secret",
            "version": "0.5.7-dev.0",
            "started_at_ms": 1_000_000,
            "role": "bootstrap"
        })
        .to_string(),
    )
    .expect("write target");
    let bridge_ro_path = temp.path().join("bridge-ro.json");
    symlink(&real_target, &bridge_ro_path).expect("symlink bridge-ro.json");

    let (stdin_tx, stdin_rx) = tokio::io::duplex(4096);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);
    let driver = tokio::spawn(async move {
        let mut tx = stdin_tx;
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
        tx.shutdown().await.unwrap();
    });

    run_mcp_with_io(
        stdin_rx,
        stdout_tx,
        McpLoopOptions {
            config_path,
            config_override: None,
            bridge_ro_path,
            resume_initialized: false,
            poll_interval: Duration::from_secs(60),
            upgrade_watcher: None,
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp exit");
    driver.await.unwrap();
    server.abort();

    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "symlinked bridge-ro.json must be rejected fail-closed without HTTP request"
    );

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(responses.len(), 1);
    let text = responses[0]["result"]["content"][0]["text"]
        .as_str()
        .expect("text payload");
    let status: ProviderStatusOutput = serde_json::from_str(text).expect("ProviderStatusOutput");
    assert_eq!(status.dispatch.mode, "ro_sqlite_fallback");
    assert!(!status.dispatch.proxy_reachable);
    assert_eq!(status.dispatch.issue.as_deref(), Some("proxy_offline"));
    assert!(
        !usage_dir.exists(),
        "RO fallback must preserve dormant-DB invariant and never create usage_dir"
    );
}

#[test]
fn ro_sqlite_fallback_preserves_dormant_db_day0_and_guardrails() {
    let hermetic_opts = FallbackOptions {
        env_fallback: false,
        hybrid_active_override: Some(false),
    };
    // 1. Day-0 with zero BYOM and nonexistent usage_dir: emits `{}` and creates zero dirs/files.
    let temp_day0 = TempDir::new().expect("tempdir");
    let day0_cfg_path = temp_day0.path().join("config.json");
    let day0_usage_dir = temp_day0.path().join("nonexistent-usage");
    let day0_cfg = Config {
        usage_dir: Some(day0_usage_dir.clone()),
        ..Config::default()
    };
    day0_cfg.save_secure(&day0_cfg_path).expect("save day0 cfg");

    let day0_res = handle_mcp_fallback_sync_with_options(
        &day0_cfg_path,
        "provider_status",
        Some(json!({})),
        hermetic_opts,
    )
    .expect("day0 provider_status");
    let day0_status: ProviderStatusOutput =
        serde_json::from_str(day0_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(day0_status.providers.is_empty());
    assert!(day0_status.variants.is_empty());
    assert_eq!(day0_status.dispatch.mode, "ro_sqlite_fallback");
    assert!(!day0_usage_dir.exists());

    // Invalid params rejected with InvalidParams (-32602).
    assert!(matches!(
        handle_mcp_fallback_sync_with_options(&day0_cfg_path, "unknown_tool", None, hermetic_opts),
        Err(FallbackCallError::InvalidParams(_))
    ));
    assert!(matches!(
        handle_mcp_fallback_sync_with_options(
            &day0_cfg_path,
            "provider_status",
            Some(json!({"unexpected": true})),
            hermetic_opts,
        ),
        Err(FallbackCallError::InvalidParams(_))
    ));

    // 2. Configured providers + Codex reset_due_unverified + OpenRouter zdr_only + ollama-local 1 + CUJ 7.
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("usage");
    let mut cfg = Config {
        usage_dir: Some(usage_dir.clone()),
        ..Config::default()
    };
    cfg.providers.openrouter.zdr_only = true;
    cfg.providers.openrouter.enabled_models = vec!["anthropic/claude-sonnet-4.6".to_string()];
    cfg.providers.ollama_local.enabled = true;
    cfg.providers.ollama_local.enabled_models = vec!["qwen3:32b".to_string()];
    cfg.providers.codex.enabled_models = vec!["gpt-6.3-astra".to_string()];
    cfg.providers.opencode_go.enabled_models = vec!["minimax-m2.5".to_string()];
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let binding = CodexSignInBinding::new_random();
    auth.save_codex(&CodexCredentials {
        schema_version: 1,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("tok_access_redacted"),
        refresh_token: SecretString::new("tok_refresh_redacted"),
        id_token: None,
        account_id: "acct_123".to_string(),
        expires_at_ms: 9_999_999_999_999,
        plan_type: Some("pro".to_string()),
        email_hint: Some("secret@example.com".to_string()),
        last_refresh_utc: "2026-12-22T00:00:00Z".to_string(),
        quota_binding: Some(binding),
    })
    .expect("save codex");
    auth.save_openrouter(&OpenRouterCredentials::new(SecretString::new(
        "sk-or-v1-redacted-secret",
    )))
    .expect("save openrouter");
    auth.save_opencode_go(&OpenCodeGoCredentials::new(SecretString::new(
        "ocgo-redacted-secret",
    )))
    .expect("save opencode go");

    let codex_store = CodexQuotaStore::new(&usage_dir).expect("codex store");
    codex_store
        .record_probe(
            binding,
            &CodexRateLimitsSnapshot {
                five_hour: Some(CodexRateLimitWindow {
                    used_percent: 98.0,
                    resets_at: Some(1_000), // strictly in the past
                    observed_at_ms: 1_000_000,
                }),
                weekly: None,
            },
        )
        .expect("record codex probe");

    let res = handle_mcp_fallback_sync_with_options(
        &cfg_path,
        "provider_status",
        Some(json!({})),
        hermetic_opts,
    )
    .expect("provider_status");
    let raw_text = res["content"][0]["text"].as_str().unwrap();
    // C1 secret / email redaction check.
    assert!(!raw_text.contains("secret@example.com"));
    assert!(!raw_text.contains("tok_access_redacted"));
    assert!(!raw_text.contains("sk-or-v1-redacted"));

    let out: ProviderStatusOutput = serde_json::from_str(raw_text).expect("ProviderStatusOutput");
    assert_eq!(out.dispatch.mode, "ro_sqlite_fallback");
    assert!(!out.dispatch.ls_hydrated);
    assert!(!out.dispatch.proxy_reachable);
    assert_eq!(out.dispatch.issue.as_deref(), Some("proxy_offline"));

    let codex = out.providers.get("openai-codex").expect("codex entry");
    assert_eq!(codex.headroom, "reset_due_unverified");
    assert_eq!(codex.recommended_max_concurrency, 1);
    assert!(codex.stale);

    let or = out.providers.get("openrouter").expect("openrouter entry");
    assert_eq!(or.zdr_only, Some(true));
    assert_eq!(or.zdr_verified, Some(false));

    let local = out.providers.get("ollama-local").expect("ollama-local");
    assert_eq!(local.recommended_max_concurrency, 1);
    assert_eq!(local.single_model_preferred, Some(true));

    // CUJ 7: ls_hydrated == false still returns enabled proxy variants with concrete routing_slug,
    // while excluding OpenRouter variants since zdr_only == true and zdr_verified == false.
    assert!(
        out.variants
            .iter()
            .any(|v| v.provider == "openai-codex" && v.routing_slug.is_some()),
        "expected Codex proxy variants with routing_slug: {:?}",
        out.variants
    );
    assert!(
        !out.variants.iter().any(|v| v.provider == "openrouter"),
        "zdr_only must fail-closed exclude unverified OpenRouter variants offline"
    );
    assert!(
        out.variants
            .iter()
            .all(|v| v.invoke_subagent_model.is_none() && !v.callable_via_invoke_subagent)
    );

    // find_models privacy: zdr_only must exclude unverified openrouter and include ollama-local.
    let find_or_zdr = handle_mcp_fallback_sync_with_options(
        &cfg_path,
        "find_models",
        Some(json!({"provider": "openrouter", "privacy": "zdr_only"})),
        hermetic_opts,
    )
    .expect("find_models zdr");
    let find_or_out: FindModelsOutput =
        serde_json::from_str(find_or_zdr["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(find_or_out.total_matches, 0);

    let find_local = handle_mcp_fallback_sync_with_options(
        &cfg_path,
        "find_models",
        Some(json!({"privacy": "local_only", "requires_tools": false, "callable_only": false})),
        hermetic_opts,
    )
    .expect("find_models local_only");
    let find_local_out: FindModelsOutput =
        serde_json::from_str(find_local["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(find_local_out.returned, 1);
    assert_eq!(find_local_out.variants[0].provider, "ollama-local");
    assert_eq!(find_local_out.variants[0].usd_per_1m, Some([0.0, 0.0]));
    assert_eq!(
        find_local_out.variants[0].unavailable_reason.as_deref(),
        Some("no_tools")
    );
}

#[test]
fn mcp_pid_guard_writes_0600_and_only_unlinks_matching_identity() {
    let temp = TempDir::new().expect("tempdir");
    let info = McpPidInfo {
        pid: 424242,
        started_at_ms: 1_797_750_000_000,
        version: "0.5.7-dev.0".to_string(),
    };
    let guard = McpPidGuard::write(temp.path(), &info).expect("write mcp pid");
    let pid_path = temp.path().join(mcp_pid_filename(424242));
    assert_eq!(guard.path(), pid_path);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&pid_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let read_back = read_mcp_pid(&pid_path).unwrap().expect("pid info");
    assert_eq!(read_back, info);

    // Replace with newer started_at_ms -> dropping old guard must NOT unlink replacement's PID file.
    let newer = McpPidInfo {
        pid: 424242,
        started_at_ms: 1_797_750_099_999,
        version: "0.5.7-dev.0".to_string(),
    };
    let guard2 = McpPidGuard::write(temp.path(), &newer).expect("overwrite newer");
    drop(guard);
    assert!(
        pid_path.exists(),
        "dropping stale guard must not remove newer PID file"
    );
    drop(guard2);
    assert!(
        !pid_path.exists(),
        "dropping matching guard must unlink PID file"
    );
}

#[test]
fn mcp_upgrade_command_canonicalizes_config_before_chdir() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("cfg.json");
    fs::write(&cfg_path, "{}").expect("write cfg");
    let uncanonical = temp.path().join(".").join("cfg.json");
    let expected_canon = canonicalize_config_before_chdir(&uncanonical);

    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let target_exe = bin_dir.join("agy-companion");

    let cmd_with_cfg = build_mcp_upgrade_command(&target_exe, Some(&uncanonical));
    let args_with_cfg: Vec<String> = cmd_with_cfg
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args_with_cfg,
        vec![
            "mcp".to_string(),
            "--config".to_string(),
            expected_canon.to_string_lossy().into_owned(),
            "--resume-initialized".to_string(),
        ]
    );

    let cmd_no_cfg = build_mcp_upgrade_command(&target_exe, None);
    let args_no_cfg: Vec<String> = cmd_no_cfg
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args_no_cfg, vec!["mcp", "--resume-initialized"]);
}

#[test]
fn ro_sqlite_fallback_loads_custom_openrouter_prices_and_active_weekly_exhaustion() {
    let hermetic_opts = FallbackOptions {
        env_fallback: false,
        hybrid_active_override: Some(false),
    };

    // 1. Offline provider_status retains non-curated OpenRouter models + usd_per_1m from openrouter-quota.db.
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("usage");
    let mut cfg = Config {
        usage_dir: Some(usage_dir.clone()),
        ..Config::default()
    };
    cfg.providers.openrouter.zdr_only = false;
    cfg.providers.openrouter.enabled_models = vec!["custom-vendor/custom-tool-model".to_string()];
    cfg.providers.codex.enabled_models = vec!["gpt-6.3-astra".to_string()];
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth.save_openrouter(&OpenRouterCredentials::new(SecretString::new(
        "sk-or-v1-test-key",
    )))
    .expect("save openrouter");

    let or_store = OpenRouterQuotaStore::new(&usage_dir).expect("openrouter store");
    or_store
        .upsert_model_prices(&[OpenRouterModelPriceRecord {
            model_id: "custom-vendor/custom-tool-model".to_string(),
            display_name: "Custom Tool Model".to_string(),
            context_length: Some(128_000),
            max_output_tokens: Some(16_384),
            prompt_usd_per_token: Some(0.000_000_5),
            completion_usd_per_token: Some(0.000_001_5),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: true,
            supports_vision: false,
            supports_tools: true,
            updated_at_ms: 1_800_000_000_000,
        }])
        .expect("upsert custom openrouter price");

    // 2. Codex expired 5h (>= 95%) + actively exhausted future weekly (0%) -> exhausted (rec_conc == 0).
    let binding = CodexSignInBinding::new_random();
    auth.save_codex(&CodexCredentials {
        schema_version: 1,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("tok_access_redacted"),
        refresh_token: SecretString::new("tok_refresh_redacted"),
        id_token: None,
        account_id: "acct_123".to_string(),
        expires_at_ms: 9_999_999_999_999,
        plan_type: Some("pro".to_string()),
        email_hint: None,
        last_refresh_utc: "2026-12-22T00:00:00Z".to_string(),
        quota_binding: Some(binding),
    })
    .expect("save codex");

    let codex_store = CodexQuotaStore::new(&usage_dir).expect("codex store");
    codex_store
        .record_probe(
            binding,
            &CodexRateLimitsSnapshot {
                five_hour: Some(CodexRateLimitWindow {
                    used_percent: 98.0,
                    resets_at: Some(1_000), // expired
                    observed_at_ms: 1_000_000,
                }),
                weekly: Some(CodexRateLimitWindow {
                    used_percent: 100.0,
                    resets_at: Some(9_999_999_999), // future active exhaustion
                    observed_at_ms: 9_999_999_999_000, // backward clock check
                }),
            },
        )
        .expect("record codex probe");

    let res = handle_mcp_fallback_sync_with_options(
        &cfg_path,
        "provider_status",
        Some(json!({})),
        hermetic_opts,
    )
    .expect("provider_status");
    let out: ProviderStatusOutput =
        serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();

    let or_variant = out
        .variants
        .iter()
        .find(|v| v.provider == "openrouter" && v.id == "custom-vendor/custom-tool-model")
        .expect("custom non-curated openrouter model should be retained with DB prices");
    assert_eq!(or_variant.usd_per_1m, Some([0.5, 1.5]));
    assert_eq!(or_variant.cost_tier, "payg_low");
    assert_eq!(or_variant.ctx_k, 128);

    let codex = out.providers.get("openai-codex").expect("codex entry");
    assert_eq!(codex.headroom, "exhausted");
    assert!(!codex.ready);
    assert_eq!(codex.recommended_max_concurrency, 0);
    assert_eq!(codex.w5h_pct, Some(0));
    assert_eq!(codex.weekly_pct, Some(0));
    assert!(codex.stale);
}
