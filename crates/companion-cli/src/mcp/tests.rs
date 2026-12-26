#[cfg(unix)]
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use companion_proxy::bridge::{
    HEADER_CLIENT_LS_ADDRESS, MAX_BRIDGE_BODY_BYTES, MAX_MCP_TOOL_PAYLOAD_BYTES,
    ProviderStatusOutput,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::forwarder::{
    MAX_STDIN_LINE_BYTES, McpBridgeRecord, McpLoopOptions, PROXY_NOT_RUNNING_MESSAGE,
    run_mcp_with_io, run_mcp_with_io_with_ls,
};
use super::pid::{McpPidGuard, McpPidInfo, mcp_pid_filename, read_mcp_pid};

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_initialize_server_discover_and_ping_work_offline() {
    let temp = TempDir::new().expect("tempdir");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");

    // Even when mcp-bridge.json is present, local protocol methods must make 0 HTTP calls.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();
    let http_hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&http_hits);
    let router = Router::new().route(
        "/_bridge/v1/provider-status",
        get(move || {
            let hits = Arc::clone(&hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, r#"{"providers":{}}"#)
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    companion_core::write_atomic_secure(
        &mcp_bridge_path,
        json!({
            "schema_version": 1,
            "pid": std::process::id(),
            "port": port,
            "token": "local_only_token_64chars_000000000000000000000000000000000000000",
            "version": "0.5.8-dev.1",
            "started_at_ms": 1_000_000,
            "role": "bootstrap"
        })
        .to_string()
        .as_bytes(),
    )
    .expect("write mcp-bridge.json");

    let (stdin_tx, stdin_rx) = tokio::io::duplex(8192);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);

    let driver = tokio::spawn(async move {
        let mut tx = stdin_tx;
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover"}),
            json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
            json!({"jsonrpc":"2.0","id":true,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":[],"method":"ping"}),
            json!({"jsonrpc":"2.0","id":{},"method":"ping"}),
            json!({"jsonrpc":"2.0","method":"initialize"}),
            json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"provider_status","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"find_models","arguments":{}}}),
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
            mcp_bridge_path,
            poll_interval: Duration::from_millis(50),
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp loop exit");
    driver.await.expect("driver");
    server.abort();

    assert_eq!(
        http_hits.load(Ordering::SeqCst),
        0,
        "initialize, tools/list, notifications, and invalid requests must make 0 HTTP calls"
    );

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(
        responses.len(),
        9,
        "notifications (including notification-form initialize & tools/call) produce no reply: {responses:?}"
    );

    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["error"]["code"], -32601);

    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(responses[1]["result"]["capabilities"]["tools"], json!({}));
    assert_eq!(
        responses[1]["result"]["serverInfo"]["name"],
        "agy-companion"
    );

    assert_eq!(responses[2]["id"], 3);
    assert_eq!(responses[2]["result"]["protocolVersion"], "2024-11-05");

    for (idx, bad_label) in [(3, "bool id"), (4, "array id"), (5, "object id")] {
        assert_eq!(responses[idx]["id"], Value::Null, "{bad_label}");
        assert_eq!(responses[idx]["error"]["code"], -32600, "{bad_label}");
    }

    assert_eq!(responses[6]["id"], 4);
    assert_eq!(responses[6]["result"], json!({}));

    assert_eq!(responses[7]["id"], 5);
    let tools = responses[7]["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "provider_status");

    assert_eq!(responses[8]["id"], 6);
    assert_eq!(responses[8]["error"]["code"], -32602);
}

#[derive(Clone)]
struct RecordedBridgeReq {
    query: Option<String>,
    authorization: Option<String>,
    client_ls_address: Option<String>,
}

#[derive(Clone)]
struct MockRestBridgeState {
    mcp_bridge_path: std::path::PathBuf,
    expected_token: Arc<std::sync::Mutex<String>>,
    requests: Arc<AtomicUsize>,
    recorded: Arc<std::sync::Mutex<Vec<RecordedBridgeReq>>>,
    rotate_on_401: Arc<AtomicBool>,
    return_500: Arc<AtomicBool>,
    return_oversized_payload: Arc<AtomicBool>,
    response_body: Arc<std::sync::Mutex<Value>>,
    port: u16,
}

impl MockRestBridgeState {
    fn new(mcp_bridge_path: std::path::PathBuf, initial_token: &str, port: u16) -> Self {
        Self {
            mcp_bridge_path,
            expected_token: Arc::new(std::sync::Mutex::new(initial_token.to_string())),
            requests: Arc::new(AtomicUsize::new(0)),
            recorded: Arc::new(std::sync::Mutex::new(Vec::new())),
            rotate_on_401: Arc::new(AtomicBool::new(false)),
            return_500: Arc::new(AtomicBool::new(false)),
            return_oversized_payload: Arc::new(AtomicBool::new(false)),
            response_body: Arc::new(std::sync::Mutex::new(json!({
                "providers": {
                    "antigravity": {
                        "ready": true,
                        "quota_source": "ls_rpc",
                        "cooldown_until_utc": null,
                        "observed_at_utc": 1_800_000_000,
                        "stale": false,
                        "error": null
                    }
                }
            }))),
            port,
        }
    }
}

async fn mock_rest_bridge_handler(
    State(state): State<MockRestBridgeState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    state.requests.fetch_add(1, Ordering::SeqCst);
    state.recorded.lock().unwrap().push(RecordedBridgeReq {
        query,
        authorization: headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        client_ls_address: headers
            .get(HEADER_CLIENT_LS_ADDRESS)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    });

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
                "token": new_token,
                "version": "0.5.8-dev.1",
                "started_at_ms": 2_000_000,
                "role": "bootstrap"
            });
            companion_core::write_atomic_secure(
                &state.mcp_bridge_path,
                payload.to_string().as_bytes(),
            )
            .expect("rotate mcp-bridge.json");
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    if state.return_500.load(Ordering::SeqCst) {
        let mut resp = (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":{"code":500,"message":"provider status payload exceeds maximum size","status":"INTERNAL"}}).to_string(),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        return resp;
    }

    let body = if state.return_oversized_payload.load(Ordering::SeqCst) {
        json!({
            "providers": {
                "openrouter": {
                    "ready": true,
                    "quota_source": "polled",
                    "cooldown_until_utc": null,
                    "observed_at_utc": 1_800_000_000,
                    "stale": false,
                    "error": null,
                    "rate_limit_interval": "x".repeat(MAX_MCP_TOOL_PAYLOAD_BYTES + 256)
                }
            }
        })
        .to_string()
    } else {
        state.response_body.lock().unwrap().to_string()
    };

    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_rest_401_retry_query_ls_address_and_overflow_errors() {
    let temp = TempDir::new().expect("tempdir");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();

    let initial_token = "initial_token_64chars_000000000000000000000000000000000000000000";
    let state = MockRestBridgeState::new(mcp_bridge_path.clone(), initial_token, port);

    let initial_bridge = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "port": port,
        "token": initial_token,
        "version": "0.5.8-dev.1",
        "started_at_ms": 1_000_000,
        "role": "bootstrap"
    });
    companion_core::write_atomic_secure(&mcp_bridge_path, initial_bridge.to_string().as_bytes())
        .expect("write initial mcp-bridge.json");

    let router = Router::new()
        .route("/_bridge/v1/provider-status", get(mock_rest_bridge_handler))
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
        run_mcp_with_io_with_ls(
            stdin_rx,
            stdout_tx,
            McpLoopOptions {
                mcp_bridge_path,
                poll_interval: Duration::from_secs(60),
                parent_watcher: None,
                enable_signals: false,
            },
            None,
            Some("127.0.0.1:50123"),
        )
        .await
        .expect("mcp exit");
    });

    // 1. Initialize makes 0 HTTP calls.
    stdin_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
        .await
        .unwrap();
    let init_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_line["id"], 1);
    assert_eq!(state_for_test.requests.load(Ordering::SeqCst), 0);

    // 2. Simulate stale cached token + rotated token on 401 retry; {} omits query string.
    *state_for_test.expected_token.lock().unwrap() = "mismatch_triggers_401".to_string();
    state_for_test.rotate_on_401.store(true, Ordering::SeqCst);

    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
    let call2: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(call2["id"], 2);
    assert_eq!(call2["result"]["isError"], false);
    let out2: ProviderStatusOutput =
        serde_json::from_str(call2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(out2.providers.contains_key("antigravity"));

    // 3. include_unconfigured: true appends ?include_unconfigured=true; standard MCP _meta envelope field is allowed.
    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{\"include_unconfigured\":true},\"_meta\":{\"progressToken\":1}}}\n",
        )
        .await
        .unwrap();
    let call3: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(call3["id"], 3);
    assert_eq!(call3["result"]["isError"], false);

    // 4. 500 Internal Server Error from :24141 returns -32603 directly without fallback.
    state_for_test.return_500.store(true, Ordering::SeqCst);
    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
    let call4: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(call4["id"], 4);
    assert_eq!(call4["error"]["code"], -32603);
    state_for_test.return_500.store(false, Ordering::SeqCst);

    // 5. 200 OK body exceeding MAX_MCP_TOOL_PAYLOAD_BYTES (16 KiB) returns -32603 directly without fallback.
    state_for_test
        .return_oversized_payload
        .store(true, Ordering::SeqCst);
    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
    let call5: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(call5["id"], 5);
    assert_eq!(call5["error"]["code"], -32603);

    stdin_tx.shutdown().await.unwrap();
    mcp_task.await.unwrap();
    server.abort();

    let recorded = state_for_test.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 5, "1st 401 + 4 successful/500 calls");
    assert_eq!(recorded[0].query, None);
    assert_eq!(
        recorded[0].authorization.as_deref(),
        Some(&format!("Bearer {initial_token}")[..])
    );
    assert_eq!(
        recorded[0].client_ls_address.as_deref(),
        Some("127.0.0.1:50123")
    );

    let rotated_token = "rotated_token_64chars_000000000000000000000000000000000000000000";
    assert_eq!(recorded[1].query, None);
    assert_eq!(
        recorded[1].authorization.as_deref(),
        Some(&format!("Bearer {rotated_token}")[..])
    );
    assert_eq!(
        recorded[1].client_ls_address.as_deref(),
        Some("127.0.0.1:50123")
    );

    assert_eq!(
        recorded[2].query.as_deref(),
        Some("include_unconfigured=true")
    );
    assert_eq!(
        recorded[2].client_ls_address.as_deref(),
        Some("127.0.0.1:50123")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_bridge_appearance_upgrades_next_call_without_background_polling() {
    let temp = TempDir::new().expect("tempdir");
    let usage_dir = temp.path().join("dormant-usage");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();

    let token = "watch_token_64chars_00000000000000000000000000000000000000000000";
    let state = MockRestBridgeState::new(mcp_bridge_path.clone(), token, port);
    let router = Router::new()
        .route("/_bridge/v1/provider-status", get(mock_rest_bridge_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);
    let mut stdout_lines = BufReader::new(stdout_rx).lines();

    let mcp_bridge_for_loop = mcp_bridge_path.clone();
    let mcp_task = tokio::spawn(async move {
        run_mcp_with_io(
            stdin_rx,
            stdout_tx,
            McpLoopOptions {
                mcp_bridge_path: mcp_bridge_for_loop,
                poll_interval: Duration::from_millis(30),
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
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
    let init_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_line["id"], 1);
    let offline_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(offline_line["id"], 2);
    assert_eq!(offline_line["result"]["isError"], true);
    assert_eq!(
        offline_line["result"]["content"][0]["text"],
        PROXY_NOT_RUNNING_MESSAGE
    );
    assert!(!usage_dir.exists());
    assert_eq!(state.requests.load(Ordering::SeqCst), 0);

    // Bridge comes online (None -> Some); zero background HTTP polling or notifications occur.
    let bridge_payload = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "port": port,
        "token": token,
        "version": "0.5.8-dev.1",
        "started_at_ms": 1_500_000,
        "role": "bootstrap"
    });
    companion_core::write_atomic_secure(&mcp_bridge_path, bridge_payload.to_string().as_bytes())
        .expect("write mcp-bridge.json");

    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(
        state.requests.load(Ordering::SeqCst),
        0,
        "bridge appearance must not trigger background HTTP polling"
    );

    // Next tools/call sees FileStamp change and calls GET /_bridge/v1/provider-status.
    stdin_tx
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
    let online_line: Value =
        serde_json::from_str(&stdout_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(online_line["id"], 3);
    let online_out: ProviderStatusOutput = serde_json::from_str(
        online_line["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        online_out
            .providers
            .get("antigravity")
            .map(|e| e.quota_source.as_str()),
        Some("ls_rpc")
    );
    assert_eq!(state.requests.load(Ordering::SeqCst), 1);

    stdin_tx.shutdown().await.unwrap();
    mcp_task.await.unwrap();
    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_rejects_symlinked_mcp_bridge_json_and_returns_tool_error() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let usage_dir = temp.path().join("usage");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();
    let state = MockRestBridgeState::new(temp.path().join("target-bridge.json"), "secret", port);
    let requests = Arc::clone(&state.requests);
    let router = Router::new()
        .route("/_bridge/v1/provider-status", get(mock_rest_bridge_handler))
        .with_state(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let real_target = temp.path().join("real-mcp-bridge.json");
    fs::write(
        &real_target,
        json!({
            "schema_version": 1,
            "pid": std::process::id(),
            "port": port,
            "token": "secret",
            "version": "0.5.7-dev.0",
            "started_at_ms": 1_000_000,
            "role": "bootstrap"
        })
        .to_string(),
    )
    .expect("write target");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");
    symlink(&real_target, &mcp_bridge_path).expect("symlink mcp-bridge.json");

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
            mcp_bridge_path,
            poll_interval: Duration::from_secs(60),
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
        "symlinked mcp-bridge.json must be rejected fail-closed without HTTP request"
    );

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["result"]["isError"], true);
    assert_eq!(
        responses[0]["result"]["content"][0]["text"],
        PROXY_NOT_RUNNING_MESSAGE
    );
    assert!(
        !usage_dir.exists(),
        "missing/rejected mcp-bridge.json must never create usage_dir"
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
fn mcp_bridge_record_debug_redacts_token() {
    let rec = McpBridgeRecord {
        schema_version: 1,
        pid: 1234,
        port: 24141,
        token: "super-secret-bridge-token".to_string(),
        version: "0.5.8-dev.1".to_string(),
        started_at_ms: 1_700_000_000_000,
        role: "bootstrap".to_string(),
    };
    let rendered = format!("{rec:?}");
    assert!(rendered.contains("\"<redacted>\""), "got: {rendered}");
    assert!(!rendered.contains("super-secret-bridge-token"));
}

#[tokio::test]
async fn mcp_rejects_batch_array_and_oversized_stdin_line_with_invalid_request() {
    let temp = TempDir::new().expect("tempdir");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");

    let (stdin_tx, stdin_rx) = tokio::io::duplex(64 * 1024);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);

    let driver = tokio::spawn(async move {
        let mut tx = stdin_tx;
        tx.write_all(b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]\n")
            .await
            .expect("write batch array");
        let mut oversized = vec![b'a'; MAX_STDIN_LINE_BYTES + 1];
        oversized.push(b'\n');
        let _ = tx.write_all(&oversized).await;
        let _ = tx.shutdown().await;
    });

    run_mcp_with_io(
        stdin_rx,
        stdout_tx,
        McpLoopOptions {
            mcp_bridge_path,
            poll_interval: Duration::from_secs(60),
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp loop exits cleanly on LineTooLong");
    let _ = driver.await;

    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(responses.len(), 2, "responses={responses:?}");
    assert_eq!(responses[0]["error"]["code"], -32600);
    assert_eq!(responses[1]["error"]["code"], -32600);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_rejects_chunked_oversized_bridge_response_and_returns_tool_error() {
    let temp = TempDir::new().expect("tempdir");
    let mcp_bridge_path = temp.path().join("mcp-bridge.json");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let port = listener.local_addr().expect("local addr").port();

    let token = "chunk_limit_token_64chars_00000000000000000000000000000000000000";
    let bridge_payload = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "port": port,
        "token": token,
        "version": "0.5.8-dev.1",
        "started_at_ms": 1_000_000,
        "role": "bootstrap"
    });
    companion_core::write_atomic_secure(&mcp_bridge_path, bridge_payload.to_string().as_bytes())
        .expect("write mcp-bridge.json");

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_handler = Arc::clone(&hits);
    let router = Router::new().route(
        "/_bridge/v1/provider-status",
        get(move || {
            let hits = Arc::clone(&hits_handler);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let chunk_half = (MAX_BRIDGE_BODY_BYTES / 2) + 1;
                let stream = futures_util::stream::iter([
                    Ok::<Vec<u8>, std::io::Error>(vec![b' '; chunk_half]),
                    Ok::<Vec<u8>, std::io::Error>(vec![b' '; chunk_half]),
                ]);
                let mut resp = Response::new(axum::body::Body::from_stream(stream));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                resp
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    tokio::task::yield_now().await;

    let (stdin_tx, stdin_rx) = tokio::io::duplex(4096);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(8192);
    let driver = tokio::spawn(async move {
        let mut tx = stdin_tx;
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/call\",\"params\":{\"name\":\"provider_status\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
        tx.shutdown().await.unwrap();
    });

    run_mcp_with_io(
        stdin_rx,
        stdout_tx,
        McpLoopOptions {
            mcp_bridge_path,
            poll_interval: Duration::from_secs(60),
            parent_watcher: None,
            enable_signals: false,
        },
        None,
    )
    .await
    .expect("mcp loop exit");
    driver.await.unwrap();
    server.abort();

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let responses = read_json_lines(stdout_rx).await;
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["id"], 11);
    assert_eq!(responses[0]["result"]["isError"], true);
    assert_eq!(
        responses[0]["result"]["content"][0]["text"],
        PROXY_NOT_RUNNING_MESSAGE
    );
}
