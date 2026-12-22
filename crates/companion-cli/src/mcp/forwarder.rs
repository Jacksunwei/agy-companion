use std::path::{Path, PathBuf};
use std::time::Duration;

use companion_core::fs_safe::{self, FileStamp, SymlinkPolicy};
use companion_core::{LsEndpoint, LsHost};
use companion_providers::ANTIGRAVITY_LS_ADDRESS_ENV_VAR;
use companion_proxy::bridge::{
    FindModelsArgs, HEADER_CLIENT_HOOK_ACTIVE, HEADER_CLIENT_LS_ADDRESS, HEADER_TOOLS_HASH,
    MAX_BRIDGE_BODY_BYTES, MCP_PROTOCOL_VERSION, ProviderStatusArgs, mcp_tools_list_value,
};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::CliError;
use crate::daemon::resolve_runtime_data_dir;
use crate::serve::parent_watch::{AdoptParentWatcher, StartupParentCheck};

use super::fallback::{FallbackCallError, handle_mcp_fallback};
use super::pid::{McpPidGuard, McpPidInfo};
use super::upgrade::McpBinaryUpgradeWatcher;

pub(crate) const BRIDGE_RO_FILENAME: &str = "bridge-ro.json";
pub(crate) const MAX_BRIDGE_RO_FILE_BYTES: u64 = 16 * 1024;
pub(crate) const MAX_STDIN_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const BRIDGE_HTTP_TIMEOUT: Duration = Duration::from_millis(5_000);
pub(crate) const BRIDGE_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_000);
pub(crate) const BRIDGE_RETRY_DELAY: Duration = Duration::from_millis(50);
pub(crate) const DEFAULT_WATCHER_POLL_INTERVAL: Duration = Duration::from_millis(1_500);
const STDOUT_CHANNEL_CAPACITY: usize = 64;
const STDIN_CHANNEL_CAPACITY: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct BridgeRoRecord {
    pub(crate) schema_version: u32,
    pub(crate) pid: u32,
    pub(crate) port: u16,
    pub(crate) ro_token: String,
    #[serde(default)]
    pub(crate) version: String,
    pub(crate) started_at_ms: u64,
    #[serde(default)]
    pub(crate) role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BridgeRoIdentity {
    pub(crate) pid: u32,
    pub(crate) port: u16,
    pub(crate) started_at_ms: u64,
    pub(crate) version: String,
}

impl BridgeRoRecord {
    pub(crate) fn identity(&self) -> BridgeRoIdentity {
        BridgeRoIdentity {
            pid: self.pid,
            port: self.port,
            started_at_ms: self.started_at_ms,
            version: self.version.clone(),
        }
    }
}

pub(crate) struct BridgeRoCache {
    path: PathBuf,
    last_stamp: FileStamp,
    cached: Option<BridgeRoRecord>,
}

impl BridgeRoCache {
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

    pub(crate) fn read_or_cached(&mut self) -> Option<BridgeRoRecord> {
        let stamp = fs_safe::inspect_file_stamp(&self.path);
        if stamp == self.last_stamp && self.cached.is_some() {
            return self.cached.clone();
        }
        if !matches!(stamp, FileStamp::Present { .. }) {
            self.last_stamp = stamp;
            self.cached = None;
            return None;
        }
        let parsed = read_bridge_ro_file(&self.path);
        self.last_stamp = stamp;
        self.cached = parsed.clone();
        parsed
    }
}

pub(crate) fn read_bridge_ro_file(path: &Path) -> Option<BridgeRoRecord> {
    let (raw, _meta) = fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_BRIDGE_RO_FILE_BYTES,
        SymlinkPolicy::Reject,
    )
    .ok()??;
    let rec: BridgeRoRecord = serde_json::from_str(&raw).ok()?;
    if rec.schema_version != 1 || rec.port == 0 || rec.ro_token.trim().is_empty() {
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

fn validated_client_ls_address_from_env() -> Option<String> {
    let raw = std::env::var(ANTIGRAVITY_LS_ADDRESS_ENV_VAR).ok()?;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

enum BridgePostResult {
    Response {
        body: Value,
        tools_hash: Option<String>,
    },
    Unauthorized,
    ConnectOrTransportError,
    InvalidResponse,
}

pub(crate) struct McpForwarder {
    config_path: PathBuf,
    bridge_cache: BridgeRoCache,
    http: reqwest::Client,
    client_ls_address: Option<String>,
    writer: StdoutWriterHandle,
    watcher_enabled: bool,
    last_bridge_identity: Option<BridgeRoIdentity>,
    last_tools_hash: Option<String>,
}

impl McpForwarder {
    pub(crate) fn new(
        config_path: PathBuf,
        bridge_ro_path: PathBuf,
        writer: StdoutWriterHandle,
        resume_initialized: bool,
    ) -> Result<Self, CliError> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(BRIDGE_HTTP_TIMEOUT)
            .connect_timeout(BRIDGE_HTTP_CONNECT_TIMEOUT)
            .build()
            .map_err(|err| {
                CliError::Install(format!("failed to build MCP bridge client: {err}"))
            })?;

        Ok(Self {
            config_path,
            bridge_cache: BridgeRoCache::new(bridge_ro_path),
            http,
            client_ls_address: validated_client_ls_address_from_env(),
            writer,
            watcher_enabled: resume_initialized,
            last_bridge_identity: None,
            last_tools_hash: None,
        })
    }

    async fn emit_tools_list_changed(&self) {
        let _ = self
            .writer
            .send_json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed"
            }))
            .await;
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

    async fn post_bridge_once(
        &self,
        rec: &BridgeRoRecord,
        payload: &Value,
        timeout_override: Option<Duration>,
    ) -> BridgePostResult {
        let url = format!("http://127.0.0.1:{}/_bridge/v1/mcp", rec.port);
        let hook_active = if companion_core::integration::detect_hybrid_active() {
            "1"
        } else {
            "0"
        };
        let mut req = self
            .http
            .post(&url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", rec.ro_token),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(HEADER_CLIENT_HOOK_ACTIVE, hook_active);
        if let Some(ref ls_addr) = self.client_ls_address {
            req = req.header(HEADER_CLIENT_LS_ADDRESS, ls_addr);
        }
        if let Some(timeout) = timeout_override {
            req = req.timeout(timeout);
        }
        let body_bytes = match serde_json::to_vec(payload) {
            Ok(b) => b,
            Err(_) => return BridgePostResult::InvalidResponse,
        };
        let resp = match req.body(body_bytes).send().await {
            Ok(r) => r,
            Err(_) => return BridgePostResult::ConnectOrTransportError,
        };
        if resp.status() == StatusCode::UNAUTHORIZED {
            return BridgePostResult::Unauthorized;
        }
        if !resp.status().is_success() {
            return BridgePostResult::InvalidResponse;
        }
        let tools_hash = resp
            .headers()
            .get(HEADER_TOOLS_HASH)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(cl) = resp.content_length()
            && cl > MAX_BRIDGE_BODY_BYTES as u64
        {
            return BridgePostResult::InvalidResponse;
        }
        let Ok(bytes) = resp.bytes().await else {
            return BridgePostResult::ConnectOrTransportError;
        };
        if bytes.len() > MAX_BRIDGE_BODY_BYTES {
            return BridgePostResult::InvalidResponse;
        }
        let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
            return BridgePostResult::InvalidResponse;
        };
        BridgePostResult::Response { body, tools_hash }
    }

    async fn forward_to_bridge_with_retry(
        &mut self,
        payload: &Value,
        timeout_override: Option<Duration>,
        emit_on_hash_change: bool,
    ) -> Option<Value> {
        let initial_rec = self.bridge_cache.read_or_cached()?;
        self.last_bridge_identity = Some(initial_rec.identity());

        let first = self
            .post_bridge_once(&initial_rec, payload, timeout_override)
            .await;
        let final_res = match first {
            BridgePostResult::Unauthorized | BridgePostResult::ConnectOrTransportError => {
                self.bridge_cache.invalidate();
                tokio::time::sleep(BRIDGE_RETRY_DELAY).await;
                if let Some(refreshed) = self.bridge_cache.read_or_cached() {
                    self.last_bridge_identity = Some(refreshed.identity());
                    let credentials_changed = refreshed.pid != initial_rec.pid
                        || refreshed.started_at_ms != initial_rec.started_at_ms
                        || refreshed.ro_token != initial_rec.ro_token;
                    if credentials_changed {
                        self.post_bridge_once(&refreshed, payload, timeout_override)
                            .await
                    } else {
                        BridgePostResult::ConnectOrTransportError
                    }
                } else {
                    self.last_bridge_identity = None;
                    BridgePostResult::ConnectOrTransportError
                }
            }
            other => other,
        };

        match final_res {
            BridgePostResult::Response { body, tools_hash } => {
                if let Some(new_hash) = tools_hash {
                    let changed = self
                        .last_tools_hash
                        .as_ref()
                        .is_some_and(|prev| prev != &new_hash);
                    self.last_tools_hash = Some(new_hash);
                    if changed && emit_on_hash_change {
                        self.emit_tools_list_changed().await;
                    }
                }
                Some(body)
            }
            _ => None,
        }
    }

    async fn probe_bridge_tools_hash(&mut self, timeout_override: Option<Duration>) -> bool {
        let probe_req = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "tools/list"
        });
        self.forward_to_bridge_with_retry(&probe_req, timeout_override, false)
            .await
            .is_some()
    }

    pub(crate) async fn init_on_resume(&mut self) {
        if let Some(rec) = self.bridge_cache.read_or_cached() {
            self.last_bridge_identity = Some(rec.identity());
            let _ = self
                .probe_bridge_tools_hash(Some(Duration::from_millis(1_000)))
                .await;
        }
        self.emit_tools_list_changed().await;
    }

    pub(crate) async fn poll_bridge_watcher(&mut self) {
        if !self.watcher_enabled {
            return;
        }
        let current = self.bridge_cache.read_or_cached();
        let current_id = current.as_ref().map(BridgeRoRecord::identity);
        if current_id == self.last_bridge_identity {
            return;
        }

        let prev_id = self.last_bridge_identity.take();
        self.last_bridge_identity = current_id.clone();

        if current_id.is_some() {
            // `None -> Some(...)` or `(pid, port, started_at_ms, version)` changed.
            let _ = self
                .probe_bridge_tools_hash(Some(BRIDGE_HTTP_TIMEOUT))
                .await;
            if prev_id != current_id {
                self.emit_tools_list_changed().await;
            }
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
        let id = obj.get("id").cloned().unwrap_or(Value::Null);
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
            "server/discover" => {
                self.send_json_rpc_err(id, -32601, "Method not found").await;
            }
            "notifications/initialized" => {
                self.watcher_enabled = true;
                if has_id {
                    self.send_json_rpc_ok(id, json!({})).await;
                }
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
                if let Some(rec) = self.bridge_cache.read_or_cached() {
                    self.last_bridge_identity = Some(rec.identity());
                    let _ = self
                        .probe_bridge_tools_hash(Some(Duration::from_millis(1_000)))
                        .await;
                }
                self.send_json_rpc_ok(
                    id,
                    json!({
                        "protocolVersion": protocol_version,
                        "capabilities": {
                            "tools": {
                                "listChanged": true
                            }
                        },
                        "serverInfo": {
                            "name": "agy-companion",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                )
                .await;
            }
            "ping" => {
                if has_id {
                    self.send_json_rpc_ok(id, json!({})).await;
                }
            }
            "tools/list" => {
                let forward_req = json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "method": "tools/list"
                });
                if let Some(mut bridged) = self
                    .forward_to_bridge_with_retry(&forward_req, None, true)
                    .await
                {
                    if let Some(b_obj) = bridged.as_object_mut() {
                        b_obj.insert("id".to_string(), id);
                    }
                    let _ = self.writer.send_json(&bridged).await;
                } else {
                    self.send_json_rpc_ok(id, mcp_tools_list_value()).await;
                }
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
                match call_params.name.as_str() {
                    "provider_status" => {
                        if serde_json::from_value::<ProviderStatusArgs>(args_val.clone()).is_err() {
                            self.send_json_rpc_err(id, -32602, "Invalid provider_status arguments")
                                .await;
                            return;
                        }
                    }
                    "find_models" => {
                        let Ok(parsed_args) =
                            serde_json::from_value::<FindModelsArgs>(args_val.clone())
                        else {
                            self.send_json_rpc_err(id, -32602, "Invalid find_models arguments")
                                .await;
                            return;
                        };
                        if let Err(reason) = parsed_args.validate() {
                            self.send_json_rpc_err(id, -32602, reason).await;
                            return;
                        }
                    }
                    _ => {
                        self.send_json_rpc_err(id, -32602, "Unknown tool").await;
                        return;
                    }
                }

                let forward_req = json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "method": "tools/call",
                    "params": {
                        "name": call_params.name,
                        "arguments": args_val.clone(),
                    }
                });
                if let Some(mut bridged) = self
                    .forward_to_bridge_with_retry(&forward_req, None, true)
                    .await
                {
                    if let Some(b_obj) = bridged.as_object_mut() {
                        b_obj.insert("id".to_string(), id);
                    }
                    let _ = self.writer.send_json(&bridged).await;
                    return;
                }

                match handle_mcp_fallback(&self.config_path, &call_params.name, Some(args_val))
                    .await
                {
                    Ok(result) => {
                        self.send_json_rpc_ok(id, result).await;
                    }
                    Err(FallbackCallError::InvalidParams(msg)) => {
                        self.send_json_rpc_err(id, -32602, msg).await;
                    }
                    Err(FallbackCallError::Internal(_)) => {
                        self.send_json_rpc_err(id, -32603, "Internal fallback error")
                            .await;
                    }
                }
            }
            _ => {
                if has_id {
                    self.send_json_rpc_err(id, -32601, "Method not found").await;
                }
            }
        }
    }
}

pub(crate) struct McpLoopOptions {
    pub(crate) config_path: PathBuf,
    pub(crate) config_override: Option<PathBuf>,
    pub(crate) bridge_ro_path: PathBuf,
    pub(crate) resume_initialized: bool,
    pub(crate) poll_interval: Duration,
    pub(crate) upgrade_watcher: Option<McpBinaryUpgradeWatcher>,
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
    mut opts: McpLoopOptions,
    mut pid_guard: Option<McpPidGuard>,
) -> Result<(), CliError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (writer_handle, writer_task) = StdoutWriterHandle::spawn(stdout_writer);
    let mut forwarder = McpForwarder::new(
        opts.config_path.clone(),
        opts.bridge_ro_path.clone(),
        writer_handle.clone(),
        opts.resume_initialized,
    )?;

    if opts.resume_initialized {
        forwarder.init_on_resume().await;
    }

    let mut stdin_rx = spawn_stdin_reader(stdin_reader);
    let mut poll_ticker = tokio::time::interval(opts.poll_interval);
    poll_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume immediate first tick so idle watcher polls on cadence.
    poll_ticker.tick().await;

    let mut shutdown_fut = Box::pin(signal_shutdown_future(opts.enable_signals));
    let mut parent_watcher = opts.parent_watcher.take();
    #[cfg_attr(not(unix), allow(unused_mut, unused_variables))]
    let mut upgrade_watcher = opts.upgrade_watcher.take();

    loop {
        let parent_wait = async {
            match parent_watcher.as_mut() {
                Some(watcher) => watcher.wait_for_parent_exit().await,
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
            _ = poll_ticker.tick() => {
                if let Some(ref mut watcher) = parent_watcher
                    && watcher.check_exit_on_tick().await.is_some()
                {
                    break;
                }
                if forwarder.watcher_enabled {
                    forwarder.poll_bridge_watcher().await;
                    #[cfg(unix)]
                    if let Some(ref mut upgrader) = upgrade_watcher
                        && let Some(target) = upgrader.check_idle_upgrade().await
                    {
                        writer_handle.flush().await;
                        drop(pid_guard.take());
                        let err = super::upgrade::exec_mcp_self_upgrade(
                            &target.exe,
                            opts.config_override.as_deref(),
                        );
                        tracing::warn!(
                            error = %err,
                            target_exe = %target.exe.display(),
                            "MCP self-exec upgrade failed"
                        );
                        return Err(CliError::Io(err));
                    }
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

pub async fn run_mcp(
    config_override: Option<PathBuf>,
    resume_initialized: bool,
) -> Result<(), CliError> {
    let config_path = crate::resolve_cli_config_path(config_override.as_deref())?;
    let config = crate::load_config_checked(&config_path)?;
    config.validate()?;
    crate::precheck_existing_auth_dir(&config_path)?;

    let runtime_data_dir = resolve_runtime_data_dir(&config)?;
    let pid_guard = McpPidGuard::write(&runtime_data_dir, &McpPidInfo::for_current_process())?;
    let bridge_ro_path = runtime_data_dir.join(BRIDGE_RO_FILENAME);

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

    let startup_exe = std::env::current_exe().ok();
    let upgrade_watcher = Some(McpBinaryUpgradeWatcher::new(
        env!("CARGO_PKG_VERSION").to_string(),
        startup_exe,
    ));

    run_mcp_with_io(
        tokio::io::stdin(),
        tokio::io::stdout(),
        McpLoopOptions {
            config_path,
            config_override,
            bridge_ro_path,
            resume_initialized,
            poll_interval: DEFAULT_WATCHER_POLL_INTERVAL,
            upgrade_watcher,
            parent_watcher,
            enable_signals: true,
        },
        Some(pid_guard),
    )
    .await
}
