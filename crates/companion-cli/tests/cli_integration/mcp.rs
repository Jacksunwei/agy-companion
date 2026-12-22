use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;

use crate::common::{config_with_port, free_loopback_port, isolated_tokio_cli_command};

struct TokioChildGuard(Option<Child>);

impl TokioChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child present")
    }

    async fn wait(mut self) -> std::io::Result<std::process::ExitStatus> {
        self.0.take().expect("child present").wait().await
    }
}

impl Drop for TokioChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.start_kill();
            let _ = child.try_wait();
        }
    }
}

async fn read_json_line(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    timeout: Duration,
) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .expect("timed out reading JSON-RPC line from mcp stdout")
        .expect("read_line from mcp stdout");
    assert!(n > 0, "unexpected EOF waiting for JSON-RPC line on stdout");
    assert!(
        line.ends_with('\n'),
        "expected newline-delimited JSON-RPC frame, got: {line:?}"
    );
    serde_json::from_str::<Value>(line.trim_end_matches(['\r', '\n']))
        .unwrap_or_else(|err| panic!("non-JSON output on mcp stdout ({err}): {line:?}"))
}

async fn send_json_line(stdin: &mut tokio::process::ChildStdin, payload: &Value) {
    let mut encoded = serde_json::to_string(payload).expect("serialize JSON-RPC request");
    encoded.push('\n');
    stdin
        .write_all(encoded.as_bytes())
        .await
        .expect("write JSON-RPC request to mcp stdin");
    stdin.flush().await.expect("flush mcp stdin");
}

fn write_isolated_config(temp: &TempDir) -> std::path::PathBuf {
    let cfg_path = temp.path().join("config.json");
    let mut cfg = config_with_port(free_loopback_port());
    cfg.usage_dir = Some(temp.path().join("usage"));
    cfg.save_secure(&cfg_path).expect("save isolated config");
    cfg_path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_lifecycle_discover_initialize_ping_and_eof() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_isolated_config(&temp);

    let mut cmd = isolated_tokio_cli_command(temp.path());
    cmd.args(["mcp", "--config"])
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut guard = TokioChildGuard::new(cmd.spawn().expect("spawn agy-companion mcp"));
    let mut stdin = guard.as_mut().stdin.take().expect("piped stdin");
    let stdout = guard.as_mut().stdout.take().expect("piped stdout");
    let mut stderr = guard.as_mut().stderr.take().expect("piped stderr");
    let mut stdout_reader = BufReader::new(stdout);

    // 1. server/discover -> -32601 Method not found
    send_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover"
        }),
    )
    .await;
    let discover_resp = read_json_line(&mut stdout_reader, Duration::from_secs(3)).await;
    assert_eq!(discover_resp["jsonrpc"], "2.0");
    assert_eq!(discover_resp["id"], 1);
    assert_eq!(discover_resp["error"]["code"], -32601);

    // 2. initialize -> InitializeResult with tools.listChanged = true
    send_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "cli-integration-test", "version": "1.0" }
            }
        }),
    )
    .await;
    let init_resp = read_json_line(&mut stdout_reader, Duration::from_secs(3)).await;
    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 2);
    assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(
        init_resp["result"]["capabilities"]["tools"]["listChanged"],
        true
    );
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "agy-companion");
    assert_eq!(
        init_resp["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    // 3. notifications/initialized -> no response frame expected
    send_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    // 4. ping -> {}
    send_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "ping"
        }),
    )
    .await;
    let ping_resp = read_json_line(&mut stdout_reader, Duration::from_secs(3)).await;
    assert_eq!(ping_resp["jsonrpc"], "2.0");
    assert_eq!(ping_resp["id"], 3);
    assert_eq!(ping_resp["result"], json!({}));

    // 5. Close stdin (EOF) -> exits cleanly with status 0 and zero trailing non-JSON on stdout.
    drop(stdin);
    let mut trailing = String::new();
    let trailing_bytes = tokio::time::timeout(
        Duration::from_secs(3),
        stdout_reader.read_to_string(&mut trailing),
    )
    .await
    .expect("timed out waiting for mcp stdout EOF")
    .expect("read trailing stdout");
    assert_eq!(
        trailing_bytes, 0,
        "unexpected trailing output on stdout after ping: {trailing:?}"
    );

    let status = tokio::time::timeout(Duration::from_secs(5), guard.wait())
        .await
        .expect("timed out waiting for mcp exit on stdin EOF")
        .expect("wait mcp process");
    let mut stderr_buf = String::new();
    let _ = stderr.read_to_string(&mut stderr_buf).await;
    assert_eq!(
        status.code(),
        Some(0),
        "agy-companion mcp must exit 0 on stdin EOF; stderr={stderr_buf}"
    );
    assert!(
        !stderr_buf.contains("panicked at"),
        "unexpected panic in mcp stderr: {stderr_buf}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_resume_initialized_emits_list_changed_before_stdin_and_exits_on_eof() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_isolated_config(&temp);

    let mut cmd = isolated_tokio_cli_command(temp.path());
    cmd.args(["mcp", "--config"])
        .arg(&cfg_path)
        .arg("--resume-initialized")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut guard = TokioChildGuard::new(
        cmd.spawn()
            .expect("spawn agy-companion mcp --resume-initialized"),
    );
    let mut stdin = guard.as_mut().stdin.take().expect("piped stdin");
    let stdout = guard.as_mut().stdout.take().expect("piped stdout");
    let mut stderr = guard.as_mut().stderr.take().expect("piped stderr");
    let mut stdout_reader = BufReader::new(stdout);

    // Must emit notifications/tools/list_changed immediately before any stdin request.
    let notif = read_json_line(&mut stdout_reader, Duration::from_secs(3)).await;
    assert_eq!(
        notif,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        })
    );

    // Verify resumed session responds to ping immediately without needing initialize.
    send_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "ping"
        }),
    )
    .await;
    let ping_resp = read_json_line(&mut stdout_reader, Duration::from_secs(3)).await;
    assert_eq!(ping_resp["id"], 9);
    assert_eq!(ping_resp["result"], json!({}));

    // Close stdin (EOF) -> clean exit 0 with zero non-JSON on stdout.
    drop(stdin);
    let mut trailing = String::new();
    let trailing_bytes = tokio::time::timeout(
        Duration::from_secs(3),
        stdout_reader.read_to_string(&mut trailing),
    )
    .await
    .expect("timed out waiting for resumed mcp stdout EOF")
    .expect("read trailing stdout");
    assert_eq!(
        trailing_bytes, 0,
        "unexpected trailing output on resumed mcp stdout: {trailing:?}"
    );

    let status = tokio::time::timeout(Duration::from_secs(5), guard.wait())
        .await
        .expect("timed out waiting for resumed mcp exit on stdin EOF")
        .expect("wait resumed mcp process");
    let mut stderr_buf = String::new();
    let _ = stderr.read_to_string(&mut stderr_buf).await;
    assert_eq!(
        status.code(),
        Some(0),
        "agy-companion mcp --resume-initialized must exit 0 on stdin EOF; stderr={stderr_buf}"
    );
}
