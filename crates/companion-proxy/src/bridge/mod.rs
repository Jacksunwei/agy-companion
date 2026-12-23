mod collect;
mod find;
mod status;
#[cfg(test)]
mod tests;
mod types;
mod variants;

use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use companion_core::{LsEndpoint, LsHost, is_printable_ascii_with_space};
use http::StatusCode;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ProxyState;
use crate::routes::json_error_response;
use crate::routes::middleware::{
    body_read_error_response, read_bounded_request_body, validate_inbound_content_type,
};

use find::execute_find_models;
use status::execute_provider_status;

pub use crate::activity::TelemetryProvider;
pub use crate::stats::ProviderErrorSnapshot;
pub use collect::{BridgeConfigSnapshot, BridgeSnapshot};
pub use find::build_find_models_output;
pub use status::{
    build_codex_status, build_gemini_status, build_ollama_local_status, build_ollama_status,
    build_opencode_go_status, build_openrouter_status, build_provider_status_output,
};
pub use types::{
    AntigravityGroupStatus, AntigravityQuotaBucket, AntigravityQuotaGroup,
    AntigravitySubscriptionState, CodexQuotaLoader, DEFAULT_FIND_MODELS_LIMIT, FindModelsArgs,
    FindModelsOutput, FindModelsPrivacy, MAX_FIND_MODELS_LIMIT, MAX_FIND_MODELS_QUERY_BYTES,
    MAX_MCP_TOOL_PAYLOAD_BYTES, MAX_PROVIDER_STATUS_VARIANTS, McpDispatchInfo, McpModelVariant,
    OllamaQuotaLoader, OpenRouterKeyStatusLoader, ProviderStatusArgs, ProviderStatusEntry,
    ProviderStatusOutput, RedactedAntigravitySubscription, SidecarLsModelEntry, SidecarLsSnapshot,
    SidecarSnapshotFetcher,
};

/// Maximum request body accepted by `POST /_bridge/v1/mcp` (`64 KiB`).
pub const MAX_BRIDGE_BODY_BYTES: usize = 64 * 1024;
/// Response header carrying the 16-hex-char SHA-256 fingerprint of MCP tool definitions + version.
pub const HEADER_TOOLS_HASH: &str = "x-agyc-tools-hash";
/// Request header forwarded by `agy-companion mcp` indicating local hook integration status.
pub const HEADER_CLIENT_HOOK_ACTIVE: &str = "x-agyc-client-hook-active";
/// Request header forwarded by `agy-companion mcp` carrying validated loopback `ANTIGRAVITY_LS_ADDRESS`.
pub const HEADER_CLIENT_LS_ADDRESS: &str = "x-agyc-client-ls-address";
/// Default MCP protocol version advertised by the bridge.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

static X_AGYC_TOOLS_HASH_HEADER: HeaderName = HeaderName::from_static(HEADER_TOOLS_HASH);

/// Returns the canonical `tools/list` result object shared between `:24141` and `agy-companion mcp` fallback.
pub fn mcp_tools_list_value() -> Value {
    json!({
        "tools": [
            {
                "name": "provider_status",
                "description": "Inspect live provider readiness, quota headroom, active in-flight concurrency, cooldowns, dispatch mode, and callable model variants across configured providers.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "include_unconfigured": { "type": "boolean", "default": false },
                        "include_non_callable": { "type": "boolean", "default": false }
                    }
                }
            },
            {
                "name": "find_models",
                "description": "Search and filter configured or catalog model variants by provider, query, privacy (zdr_only/local_only), capabilities, context size, and callability.",
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "provider": {
                            "type": "string",
                            "enum": [
                                "antigravity",
                                "gemini",
                                "openai-codex",
                                "ollama",
                                "ollama-local",
                                "openrouter",
                                "opencode-go"
                            ]
                        },
                        "query": { "type": "string", "maxLength": 64 },
                        "privacy": {
                            "type": "string",
                            "enum": ["any", "zdr_only", "local_only"],
                            "default": "any"
                        },
                        "requires_tools": { "type": "boolean", "default": true },
                        "requires_vision": { "type": "boolean", "default": false },
                        "min_ctx_k": { "type": "integer", "minimum": 0, "maximum": 100000 },
                        "callable_only": { "type": "boolean", "default": true },
                        "enabled_only": { "type": "boolean", "default": false },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 15, "default": 12 }
                    }
                }
            }
        ]
    })
}

/// Returns the deterministic 16-lowercase-hex SHA-256 prefix over tool schemas + package version.
pub fn mcp_tools_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let canonical = format!(
            "{}:{}",
            env!("CARGO_PKG_VERSION"),
            serde_json::to_string(&mcp_tools_list_value()).unwrap_or_default()
        );
        let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
        let mut hex = String::with_capacity(16);
        for &byte in &digest.as_ref()[..8] {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            hex.push(HEX[usize::from(byte >> 4)] as char);
            hex.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        hex
    })
}

#[allow(deprecated)]
fn verify_bearer_token(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected.filter(|t| !t.is_empty()) else {
        return false;
    };
    let mut iter = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let Some(token) = raw.strip_prefix("Bearer ") else {
        return false;
    };
    if token.is_empty() {
        return false;
    }
    ring::constant_time::verify_slices_are_equal(token.as_bytes(), expected.as_bytes()).is_ok()
}

fn is_application_json(headers: &HeaderMap) -> Result<bool, &'static str> {
    let Some(ct) = validate_inbound_content_type(headers)? else {
        return Ok(false);
    };
    let essence = ct.split(';').next().unwrap_or("").trim();
    Ok(essence.eq_ignore_ascii_case("application/json"))
}

fn validate_bridge_content_length(headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
    let mut expected_len: Option<u64> = None;
    let mut saw_overflow = false;
    for value in headers.get_all(header::CONTENT_LENGTH) {
        let raw_bytes = value.as_bytes();
        if raw_bytes.is_empty() || !raw_bytes.iter().all(u8::is_ascii_digit) {
            return Err((StatusCode::BAD_REQUEST, "invalid Content-Length header"));
        }
        let Ok(raw_str) = std::str::from_utf8(raw_bytes) else {
            return Err((StatusCode::BAD_REQUEST, "invalid Content-Length header"));
        };
        match raw_str.parse::<u64>() {
            Ok(parsed) => {
                if saw_overflow || expected_len.is_some_and(|prev| prev != parsed) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "conflicting Content-Length headers",
                    ));
                }
                expected_len = Some(parsed);
            }
            Err(_) => {
                if expected_len.is_some() {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "conflicting Content-Length headers",
                    ));
                }
                saw_overflow = true;
            }
        }
    }
    if saw_overflow || expected_len.is_some_and(|len| len > MAX_BRIDGE_BODY_BYTES as u64) {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body exceeds maximum allowed size",
        ));
    }
    Ok(())
}

fn parse_client_hook_active(headers: &HeaderMap) -> bool {
    headers
        .get(HEADER_CLIENT_HOOK_ACTIVE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v == "1")
}

fn parse_client_ls_address(headers: &HeaderMap) -> Option<String> {
    let mut iter = headers.get_all(HEADER_CLIENT_LS_ADDRESS).iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let raw_bytes = first.as_bytes();
    if !is_printable_ascii_with_space(raw_bytes) {
        return None;
    }
    let raw = std::str::from_utf8(raw_bytes).ok()?.trim();
    let parsed = LsEndpoint::parse(raw).ok()?;
    let host_str = match parsed.host() {
        LsHost::Ipv4 => "127.0.0.1",
        LsHost::Ipv6 => "[::1]",
        LsHost::Localhost => "localhost",
    };
    Some(format!("{host_str}:{}", parsed.port()))
}

fn json_rpc_response(payload: Value) -> Response {
    let body = Body::from(payload.to_string());
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(hash_val) = HeaderValue::from_str(mcp_tools_hash()) {
        headers.insert(X_AGYC_TOOLS_HASH_HEADER.clone(), hash_val);
    }
    resp
}

fn json_rpc_ok(id: Value, result: Value) -> Response {
    json_rpc_response(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
}

fn json_rpc_err(id: Value, code: i64, message: &str) -> Response {
    json_rpc_response(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

pub(crate) async fn bridge_mcp_handler(State(state): State<ProxyState>, req: Request) -> Response {
    let headers = req.headers().clone();

    if !verify_bearer_token(&headers, state.mcp_bridge_token()) {
        return json_error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    match is_application_json(&headers) {
        Ok(true) => {}
        Ok(false) => {
            return json_error_response(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        Err(msg) => return json_error_response(StatusCode::BAD_REQUEST, msg),
    }

    if let Err((status, msg)) = validate_bridge_content_length(&headers) {
        return json_error_response(status, msg);
    }

    let client_hook_active = parse_client_hook_active(&headers);
    let client_ls_address = parse_client_ls_address(&headers);

    let body_bytes = match read_bounded_request_body(req.into_body(), MAX_BRIDGE_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => return body_read_error_response(err),
    };

    let Ok(parsed) = serde_json::from_slice::<Value>(&body_bytes) else {
        return json_rpc_err(Value::Null, -32700, "Parse error");
    };
    let Some(obj) = parsed.as_object() else {
        return json_rpc_err(Value::Null, -32600, "Invalid Request");
    };

    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return json_rpc_err(id, -32600, "Invalid Request");
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return json_rpc_err(id, -32600, "Invalid Request");
    };

    match method {
        "server/discover" => json_rpc_err(id, -32601, "Method not found"),
        "notifications/initialized" => {
            if obj.contains_key("id") {
                json_rpc_ok(id, json!({}))
            } else {
                json_rpc_response(json!({}))
            }
        }
        "ping" => json_rpc_ok(id, json!({})),
        "initialize" => {
            let requested_version = obj
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let protocol_version = match requested_version {
                Some("2025-03-26") => "2025-03-26",
                _ => MCP_PROTOCOL_VERSION,
            };
            json_rpc_ok(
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
        }
        "tools/list" => json_rpc_ok(id, mcp_tools_list_value()),
        "tools/call" => {
            let Some(params_val) = obj.get("params") else {
                return json_rpc_err(id, -32602, "Invalid params");
            };
            let Ok(call_params) = serde_json::from_value::<ToolCallParams>(params_val.clone())
            else {
                return json_rpc_err(id, -32602, "Invalid params");
            };
            let args_val = match call_params.arguments {
                None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
                Some(v @ Value::Object(_)) => v,
                Some(_) => return json_rpc_err(id, -32602, "Invalid tool arguments"),
            };

            match call_params.name.as_str() {
                "provider_status" => {
                    let Ok(args) = serde_json::from_value::<ProviderStatusArgs>(args_val) else {
                        return json_rpc_err(id, -32602, "Invalid provider_status arguments");
                    };
                    let out = execute_provider_status(
                        &state,
                        client_ls_address.as_deref(),
                        client_hook_active,
                        args,
                    )
                    .await;
                    let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string());
                    json_rpc_ok(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }),
                    )
                }
                "find_models" => {
                    let Ok(args) = serde_json::from_value::<FindModelsArgs>(args_val) else {
                        return json_rpc_err(id, -32602, "Invalid find_models arguments");
                    };
                    if let Err(reason) = args.validate() {
                        return json_rpc_err(id, -32602, reason);
                    }
                    let out = execute_find_models(
                        &state,
                        client_ls_address.as_deref(),
                        client_hook_active,
                        args,
                    )
                    .await;
                    let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string());
                    json_rpc_ok(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }),
                    )
                }
                _ => json_rpc_err(id, -32602, "Unknown tool"),
            }
        }
        _ => json_rpc_err(id, -32601, "Method not found"),
    }
}
