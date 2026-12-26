use std::path::{Path, PathBuf};
use std::time::Duration;

use companion_core::fs_safe::{self, FileStamp, SymlinkPolicy};
use companion_core::{LsEndpoint, LsHost};
use companion_providers::ANTIGRAVITY_LS_ADDRESS_ENV_VAR;
use companion_proxy::bridge::{
    HEADER_CLIENT_LS_ADDRESS, MAX_BRIDGE_BODY_BYTES, MAX_MCP_TOOL_PAYLOAD_BYTES,
    ProviderStatusArgs, ProviderStatusOutput,
};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::CliError;
use crate::daemon::resolve_runtime_data_dir;
use crate::serve::parent_watch::{AdoptParentWatcher, StartupParentCheck};

use super::pid::{McpPidGuard, McpPidInfo};

pub(crate) const PROXY_NOT_RUNNING_MESSAGE: &str = "agy-companion proxy is not running";

pub(crate) const MCP_BRIDGE_FILENAME: &str = "mcp-bridge.json";
pub(crate) const MAX_MCP_BRIDGE_FILE_BYTES: u64 = 16 * 1024;
pub(crate) const MAX_STDIN_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const BRIDGE_HTTP_TIMEOUT: Duration = Duration::from_millis(5_000);
pub(crate) const BRIDGE_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_000);
pub(crate) const BRIDGE_RETRY_DELAY: Duration = Duration::from_millis(50);
pub(crate) const DEFAULT_PARENT_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(1_500);
pub(crate) const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const STDOUT_CHANNEL_CAPACITY: usize = 64;
const STDIN_CHANNEL_CAPACITY: usize = 16;

pub(crate) fn mcp_tools_list_value() -> Value {
    json!({
        "tools": [
            {
                "name": "provider_status",
                "description": "Inspect live provider readiness, quota windows, credit balances, reset times, and rate-limit cooldowns across configured providers so the lead can pick which provider to allocate for subagents.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "include_unconfigured": { "type": "boolean", "default": false }
                    }
                }
            }
        ]
    })
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct McpBridgeRecord {
    pub(crate) schema_version: u32,
    pub(crate) pid: u32,
    pub(crate) port: u16,
    pub(crate) token: String,
    #[serde(default)]
    pub(crate) version: String,
    pub(crate) started_at_ms: u64,
    #[serde(default)]
    pub(crate) role: String,
}

impl std::fmt::Debug for McpBridgeRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpBridgeRecord")
            .field("schema_version", &self.schema_version)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("version", &self.version)
            .field("started_at_ms", &self.started_at_ms)
            .field("role", &self.role)
            .finish()
    }
}

pub(crate) struct McpBridgeCache {
    path: PathBuf,
    last_stamp: FileStamp,
    cached: Option<McpBridgeRecord>,
}

impl McpBridgeCache {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_stamp: FileStamp::Missing,
            cached: None,
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.last_stamp = FileStamp::Missing;
        self.cached = None;
    }

    pub(crate) fn read_or_cached(&mut self) -> Option<McpBridgeRecord> {
        let stamp = fs_safe::inspect_file_stamp(&self.path);
        if stamp == self.last_stamp && self.cached.is_some() {
            return self.cached.clone();
        }
        if !matches!(stamp, FileStamp::Present { .. }) {
            self.last_stamp = stamp;
            self.cached = None;
            return None;
        }
        let parsed = read_mcp_bridge_file(&self.path);
        self.last_stamp = stamp;
        self.cached = parsed.clone();
        parsed
    }
}

pub(crate) fn read_mcp_bridge_file(path: &Path) -> Option<McpBridgeRecord> {
    let (raw, _meta) = fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_MCP_BRIDGE_FILE_BYTES,
        SymlinkPolicy::Reject,
    )
    .ok()??;
    let rec: McpBridgeRecord = serde_json::from_str(&raw).ok()?;
    if rec.schema_version != 1 || rec.port == 0 || rec.token.trim().is_empty() {
        return None;
    }
    Some(rec)
}

enum OutboundMsg {
    Line(String),
    Flush(oneshot::Sender<()>),
}

#[derive(Clone)]
pub(crate) struct StdoutWriterHandle {
    tx: mpsc::Sender<OutboundMsg>,
}

impl StdoutWriterHandle {
    pub(crate) fn spawn<W>(mut writer: W) -> (Self, tokio::task::JoinHandle<()>)
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<OutboundMsg>(STDOUT_CHANNEL_CAPACITY);
        let handle = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match msg {
                    OutboundMsg::Line(line) => {
                        let sanitized = line.replace(['\r', '\n'], "");
                        let mut bytes = sanitized.into_bytes();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            break;
                        }
                        if writer.flush().await.is_err() {
                            break;
                        }
                    }
                    OutboundMsg::Flush(ack) => {
                        let _ = writer.flush().await;
                        let _ = ack.send(());
                    }
                }
            }
        });
        (Self { tx }, handle)
    }

    pub(crate) async fn send_json(&self, value: &Value) -> bool {
        let Ok(line) = serde_json::to_string(value) else {
            return false;
        };
        self.tx.send(OutboundMsg::Line(line)).await.is_ok()
    }

    pub(crate) async fn flush(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self.tx.send(OutboundMsg::Flush(ack_tx)).await.is_ok() {
            let _ = ack_rx.await;
        }
    }
}

#[derive(Debug)]
enum StdinEvent {
    Line(String),
    LineTooLong,
    Eof,
}

fn spawn_stdin_reader<R>(reader: R) -> mpsc::Receiver<StdinEvent>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<StdinEvent>(STDIN_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let mut buf_reader = BufReader::new(reader);
        let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
        loop {
            line_buf.clear();
            let mut too_long = false;
            let mut saw_eof = false;
            loop {
                match buf_reader.fill_buf().await {
                    Ok([]) => {
                        saw_eof = true;
                        break;
                    }
                    Ok(chunk) => {
                        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                            if line_buf.len().saturating_add(pos) > MAX_STDIN_LINE_BYTES {
                                buf_reader.consume(pos + 1);
                                too_long = true;
                                break;
                            }
                            line_buf.extend_from_slice(&chunk[..pos]);
                            buf_reader.consume(pos + 1);
                            break;
                        }
                        if line_buf.len().saturating_add(chunk.len()) > MAX_STDIN_LINE_BYTES {
                            let len = chunk.len();
                            buf_reader.consume(len);
                            too_long = true;
                            break;
                        }
                        line_buf.extend_from_slice(chunk);
                        let len = chunk.len();
                        buf_reader.consume(len);
                    }
                    Err(_) => {
                        saw_eof = true;
                        break;
                    }
                }
            }

            if too_long {
                let _ = tx.send(StdinEvent::LineTooLong).await;
                break;
            }
            if saw_eof && line_buf.is_empty() {
                let _ = tx.send(StdinEvent::Eof).await;
                break;
            }
            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
            let text = match String::from_utf8(std::mem::take(&mut line_buf)) {
                Ok(s) => s,
                Err(_) => {
                    // Emit invalid-request parse error via malformed marker.
                    let _ = tx.send(StdinEvent::Line("{".to_string())).await;
                    if saw_eof {
                        let _ = tx.send(StdinEvent::Eof).await;
                        break;
                    }
                    continue;
                }
            };
            if tx.send(StdinEvent::Line(text)).await.is_err() {
                break;
            }
            if saw_eof {
                let _ = tx.send(StdinEvent::Eof).await;
                break;
            }
        }
    });
    rx
}

fn validate_client_ls_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = LsEndpoint::parse(trimmed).ok()?;
    let host = match parsed.host() {
        LsHost::Ipv4 => "127.0.0.1",
        LsHost::Ipv6 => "[::1]",
        LsHost::Localhost => "localhost",
    };
    Some(format!("{host}:{}", parsed.port()))
}

fn validated_client_ls_address_from_env() -> Option<String> {
    let raw = std::env::var(ANTIGRAVITY_LS_ADDRESS_ENV_VAR).ok()?;
    validate_client_ls_address(&raw)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

enum BridgeGetResult {
    Ok(ProviderStatusOutput),
    Unauthorized,
    InternalError,
    ConnectOrTransportError,
    InvalidResponse,
}

enum BridgeFetchOutcome {
    Ok(ProviderStatusOutput),
    InternalError,
    Unavailable,
}

pub(crate) struct McpForwarder {
    bridge_cache: McpBridgeCache,
    http: reqwest::Client,
    client_ls_address: Option<String>,
    writer: StdoutWriterHandle,
}

impl McpForwarder {
    pub(crate) fn new(
        mcp_bridge_path: PathBuf,
        writer: StdoutWriterHandle,
    ) -> Result<Self, CliError> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .timeout(BRIDGE_HTTP_TIMEOUT)
            .connect_timeout(BRIDGE_HTTP_CONNECT_TIMEOUT)
            .build()
            .map_err(|err| {
                CliError::Install(format!("failed to build MCP bridge client: {err}"))
            })?;

        Ok(Self {
            bridge_cache: McpBridgeCache::new(mcp_bridge_path),
            http,
            client_ls_address: validated_client_ls_address_from_env(),
            writer,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_client_ls_address(mut self, addr: Option<&str>) -> Self {
        self.client_ls_address = addr.and_then(validate_client_ls_address);
        self
    }

    async fn send_json_rpc_ok(&self, id: Value, result: Value) {
        let _ = self
            .writer
            .send_json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            }))
            .await;
    }

    async fn send_json_rpc_err(&self, id: Value, code: i64, message: &str) {
        let _ = self
            .writer
            .send_json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": code,
                    "message": message,
                }
            }))
            .await;
    }

    async fn get_bridge_once(
        &self,
        rec: &McpBridgeRecord,
        args: &ProviderStatusArgs,
    ) -> BridgeGetResult {
        let url = if args.include_unconfigured {
            format!(
                "http://127.0.0.1:{}/_bridge/v1/provider-status?include_unconfigured=true",
                rec.port
            )
        } else {
            format!("http://127.0.0.1:{}/_bridge/v1/provider-status", rec.port)
        };
        let mut req = self.http.get(&url).header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", rec.token),
        );
        if let Some(ref ls_addr) = self.client_ls_address {
            req = req.header(HEADER_CLIENT_LS_ADDRESS, ls_addr);
        }
        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(_) => return BridgeGetResult::ConnectOrTransportError,
        };
        match resp.status() {
            StatusCode::UNAUTHORIZED => return BridgeGetResult::Unauthorized,
            StatusCode::INTERNAL_SERVER_ERROR => return BridgeGetResult::InternalError,
            s if !s.is_success() => return BridgeGetResult::InvalidResponse,
            _ => {}
        }

        if let Some(cl) = resp.content_length()
            && cl > MAX_BRIDGE_BODY_BYTES as u64
        {
            return BridgeGetResult::InvalidResponse;
        }
        let capacity = resp
            .content_length()
            .and_then(|cl| usize::try_from(cl).ok())
            .map_or(0, |cl| cl.min(MAX_BRIDGE_BODY_BYTES));
        let mut bytes = Vec::with_capacity(capacity);
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len().saturating_add(chunk.len()) > MAX_BRIDGE_BODY_BYTES {
                        return BridgeGetResult::InvalidResponse;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(_) => return BridgeGetResult::ConnectOrTransportError,
            }
        }
        let Ok(output) = serde_json::from_slice::<ProviderStatusOutput>(&bytes) else {
            return BridgeGetResult::InvalidResponse;
        };
        BridgeGetResult::Ok(output)
    }

    async fn fetch_provider_status_from_bridge(
        &mut self,
        args: &ProviderStatusArgs,
    ) -> BridgeFetchOutcome {
        let Some(initial_rec) = self.bridge_cache.read_or_cached() else {
            return BridgeFetchOutcome::Unavailable;
        };

        let first = self.get_bridge_once(&initial_rec, args).await;
        let final_res = match first {
            BridgeGetResult::Unauthorized => {
                self.bridge_cache.invalidate();
                tokio::time::sleep(BRIDGE_RETRY_DELAY).await;
                if let Some(refreshed) = self.bridge_cache.read_or_cached() {
                    let credentials_changed = refreshed.pid != initial_rec.pid
                        || refreshed.port != initial_rec.port
                        || refreshed.started_at_ms != initial_rec.started_at_ms
                        || refreshed.token != initial_rec.token;
                    if credentials_changed {
                        self.get_bridge_once(&refreshed, args).await
                    } else {
                        BridgeGetResult::Unauthorized
                    }
                } else {
                    BridgeGetResult::Unauthorized
                }
            }
            BridgeGetResult::ConnectOrTransportError => {
                self.bridge_cache.invalidate();
                tokio::time::sleep(BRIDGE_RETRY_DELAY).await;
                if let Some(refreshed) = self.bridge_cache.read_or_cached() {
                    self.get_bridge_once(&refreshed, args).await
                } else {
                    BridgeGetResult::ConnectOrTransportError
                }
            }
            other => other,
        };

        match final_res {
            BridgeGetResult::Ok(output) => BridgeFetchOutcome::Ok(output),
            BridgeGetResult::InternalError => BridgeFetchOutcome::InternalError,
            BridgeGetResult::Unauthorized
            | BridgeGetResult::ConnectOrTransportError
            | BridgeGetResult::InvalidResponse => BridgeFetchOutcome::Unavailable,
        }
    }

    pub(crate) async fn handle_line(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return;
        }

        let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
            self.send_json_rpc_err(Value::Null, -32700, "Parse error")
                .await;
            return;
        };
        let Some(obj) = parsed.as_object() else {
            self.send_json_rpc_err(Value::Null, -32600, "Invalid Request")
                .await;
            return;
        };

        let has_id = obj.contains_key("id");
        let id = match obj.get("id") {
            None => Value::Null,
            Some(v @ (Value::Null | Value::Number(_) | Value::String(_))) => v.clone(),
            Some(_) => {
                self.send_json_rpc_err(Value::Null, -32600, "Invalid Request")
                    .await;
                return;
            }
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if has_id {
                self.send_json_rpc_err(id, -32600, "Invalid Request").await;
            }
            return;
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            if has_id {
                self.send_json_rpc_err(id, -32600, "Invalid Request").await;
            }
            return;
        };

        match method {
            "notifications/initialized" => {
                if has_id {
                    self.send_json_rpc_ok(id, json!({})).await;
                }
            }
            _ if !has_id => {}
            "server/discover" => {
                self.send_json_rpc_err(id, -32601, "Method not found").await;
            }
            _ if method.starts_with("notifications/") => {
                self.send_json_rpc_err(id, -32601, "Method not found").await;
            }
            "ping" => {
                self.send_json_rpc_ok(id, json!({})).await;
            }
            "initialize" => {
                let requested = obj
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str);
                let protocol_version = match requested {
                    Some("2025-03-26") => "2025-03-26",
                    _ => MCP_PROTOCOL_VERSION,
                };
                self.send_json_rpc_ok(
                    id,
                    json!({
                        "protocolVersion": protocol_version,
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": "agy-companion",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                )
                .await;
            }
            "tools/list" => {
                self.send_json_rpc_ok(id, mcp_tools_list_value()).await;
            }
            "tools/call" => {
                let Some(params_val) = obj.get("params") else {
                    self.send_json_rpc_err(id, -32602, "Invalid params").await;
                    return;
                };
                let Ok(call_params) = serde_json::from_value::<ToolCallParams>(params_val.clone())
                else {
                    self.send_json_rpc_err(id, -32602, "Invalid params").await;
                    return;
                };
                let args_val = match call_params.arguments {
                    None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
                    Some(v @ Value::Object(_)) => v,
                    Some(_) => {
                        self.send_json_rpc_err(id, -32602, "Invalid tool arguments")
                            .await;
                        return;
                    }
                };
                let args = match call_params.name.as_str() {
                    "provider_status" => {
                        match serde_json::from_value::<ProviderStatusArgs>(args_val.clone()) {
                            Ok(parsed_args) => parsed_args,
                            Err(_) => {
                                self.send_json_rpc_err(
                                    id,
                                    -32602,
                                    "Invalid provider_status arguments",
                                )
                                .await;
                                return;
                            }
                        }
                    }
                    _ => {
                        self.send_json_rpc_err(id, -32602, "Unknown tool").await;
                        return;
                    }
                };

                match self.fetch_provider_status_from_bridge(&args).await {
                    BridgeFetchOutcome::Ok(output) => {
                        let Ok(text) = serde_json::to_string(&output) else {
                            self.send_json_rpc_err(
                                id,
                                -32603,
                                "Failed to serialize provider status",
                            )
                            .await;
                            return;
                        };
                        if text.len() > MAX_MCP_TOOL_PAYLOAD_BYTES {
                            self.send_json_rpc_err(
                                id,
                                -32603,
                                "MCP tool payload exceeds maximum size",
                            )
                            .await;
                            return;
                        }
                        self.send_json_rpc_ok(
                            id,
                            json!({
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }),
                        )
                        .await;
                    }
                    BridgeFetchOutcome::InternalError => {
                        self.send_json_rpc_err(id, -32603, "MCP tool payload exceeds maximum size")
                            .await;
                    }
                    BridgeFetchOutcome::Unavailable => {
                        self.send_json_rpc_ok(
                            id,
                            json!({
                                "content": [{ "type": "text", "text": PROXY_NOT_RUNNING_MESSAGE }],
                                "isError": true
                            }),
                        )
                        .await;
                    }
                }
            }
            _ => {
                self.send_json_rpc_err(id, -32601, "Method not found").await;
            }
        }
    }
}

pub(crate) struct McpLoopOptions {
    pub(crate) mcp_bridge_path: PathBuf,
    pub(crate) poll_interval: Duration,
    pub(crate) parent_watcher: Option<AdoptParentWatcher>,
    pub(crate) enable_signals: bool,
}

async fn signal_shutdown_future(enabled: bool) {
    if !enabled {
        std::future::pending::<()>().await;
        return;
    }
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut stream) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = stream.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    #[cfg(unix)]
    let hangup = async {
        if let Ok(mut stream) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        {
            let _ = stream.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let hangup = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
        _ = hangup => {}
    }
}

pub(crate) async fn run_mcp_with_io<R, W>(
    stdin_reader: R,
    stdout_writer: W,
    opts: McpLoopOptions,
    pid_guard: Option<McpPidGuard>,
) -> Result<(), CliError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (writer_handle, writer_task) = StdoutWriterHandle::spawn(stdout_writer);
    let forwarder = McpForwarder::new(opts.mcp_bridge_path.clone(), writer_handle.clone())?;
    run_mcp_with_io_inner(
        stdin_reader,
        writer_handle,
        writer_task,
        forwarder,
        opts,
        pid_guard,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn run_mcp_with_io_with_ls<R, W>(
    stdin_reader: R,
    stdout_writer: W,
    opts: McpLoopOptions,
    pid_guard: Option<McpPidGuard>,
    client_ls_address: Option<&str>,
) -> Result<(), CliError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (writer_handle, writer_task) = StdoutWriterHandle::spawn(stdout_writer);
    let forwarder = McpForwarder::new(opts.mcp_bridge_path.clone(), writer_handle.clone())?
        .with_client_ls_address(client_ls_address);
    run_mcp_with_io_inner(
        stdin_reader,
        writer_handle,
        writer_task,
        forwarder,
        opts,
        pid_guard,
    )
    .await
}

async fn run_mcp_with_io_inner<R>(
    stdin_reader: R,
    writer_handle: StdoutWriterHandle,
    writer_task: tokio::task::JoinHandle<()>,
    mut forwarder: McpForwarder,
    mut opts: McpLoopOptions,
    pid_guard: Option<McpPidGuard>,
) -> Result<(), CliError>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut stdin_rx = spawn_stdin_reader(stdin_reader);
    let mut parent_watcher = opts.parent_watcher.take();
    let mut poll_ticker = parent_watcher.as_ref().map(|_| {
        let mut ticker = tokio::time::interval(opts.poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker
    });
    if let Some(ref mut ticker) = poll_ticker {
        // Consume immediate first tick so parent-watch polls on cadence.
        ticker.tick().await;
    }

    let mut shutdown_fut = Box::pin(signal_shutdown_future(opts.enable_signals));

    loop {
        let parent_wait = async {
            match parent_watcher.as_mut() {
                Some(watcher) => watcher.wait_for_parent_exit().await,
                None => std::future::pending().await,
            }
        };
        let tick_wait = async {
            match poll_ticker.as_mut() {
                Some(ticker) => {
                    ticker.tick().await;
                }
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            _ = &mut shutdown_fut => {
                break;
            }
            _ = parent_wait => {
                break;
            }
            maybe_event = stdin_rx.recv() => {
                match maybe_event {
                    Some(StdinEvent::Line(line)) => {
                        let mut cancelled = false;
                        {
                            let handle_fut = forwarder.handle_line(&line);
                            tokio::pin!(handle_fut);
                            tokio::select! {
                                _ = &mut handle_fut => {}
                                _ = &mut shutdown_fut => {
                                    cancelled = true;
                                }
                            }
                        }
                        if cancelled {
                            break;
                        }
                    }
                    Some(StdinEvent::LineTooLong) => {
                        forwarder.send_json_rpc_err(Value::Null, -32600, "Invalid Request: line exceeds 1 MiB limit").await;
                        break;
                    }
                    Some(StdinEvent::Eof) | None => {
                        break;
                    }
                }
            }
            _ = tick_wait => {
                if let Some(ref mut watcher) = parent_watcher
                    && watcher.check_exit_on_tick().await.is_some()
                {
                    break;
                }
            }
        }
    }

    writer_handle.flush().await;
    drop(writer_handle);
    drop(forwarder);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer_task).await;
    drop(pid_guard);
    Ok(())
}

pub async fn run_mcp(config_override: Option<PathBuf>) -> Result<(), CliError> {
    let config_path = crate::resolve_cli_config_path(config_override.as_deref())?;
    let config = crate::load_config_checked(&config_path)?;
    config.validate()?;
    crate::precheck_existing_auth_dir(&config_path)?;

    let runtime_data_dir = resolve_runtime_data_dir(&config)?;
    let pid_guard = McpPidGuard::write(&runtime_data_dir, &McpPidInfo::for_current_process())?;
    let mcp_bridge_path = runtime_data_dir.join(MCP_BRIDGE_FILENAME);

    let parent_watcher = match AdoptParentWatcher::capture().await {
        StartupParentCheck::Live(watcher) => Some(watcher),
        StartupParentCheck::AlreadyOrphaned(reason) => {
            tracing::info!(
                ?reason,
                "agy-companion mcp started without a live parent/ancestor; exiting cleanly"
            );
            drop(pid_guard);
            return Ok(());
        }
    };

    run_mcp_with_io(
        tokio::io::stdin(),
        tokio::io::stdout(),
        McpLoopOptions {
            mcp_bridge_path,
            poll_interval: DEFAULT_PARENT_WATCH_POLL_INTERVAL,
            parent_watcher,
            enable_signals: true,
        },
        Some(pid_guard),
    )
    .await
}
