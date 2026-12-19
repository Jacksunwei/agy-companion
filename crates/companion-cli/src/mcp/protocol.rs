use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const JSONRPC_VERSION: &str = "2.0";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-03-26", "2024-11-05"];
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

pub const ERR_PARSE_ERROR: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL_ERROR: i64 = -32603;

#[derive(Debug, Clone, Deserialize)]
pub struct IncomingJsonRpc {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

pub fn ok_response(id: Value, result: Value) -> Value {
    serde_json::to_value(JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION,
        id,
        result: Some(result),
        error: None,
    })
    .unwrap_or(Value::Null)
}

pub fn err_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    serde_json::to_value(JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION,
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.into(),
            data: None,
        }),
    })
    .unwrap_or(Value::Null)
}

pub fn progress_notification(token: &Value, progress: u64, message: &str) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": "notifications/progress",
        "params": {
            "progressToken": token,
            "progress": progress,
            "message": message,
        }
    })
}

pub fn tool_text_result(text: String, is_error: bool) -> Value {
    if is_error {
        json!({
            "isError": true,
            "content": [{ "type": "text", "text": text }]
        })
    } else {
        json!({
            "content": [{ "type": "text", "text": text }]
        })
    }
}

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for &supported in SUPPORTED_PROTOCOL_VERSIONS {
            if req == supported {
                return supported;
            }
        }
    }
    DEFAULT_PROTOCOL_VERSION
}

pub fn initialize_result(requested_protocol_version: Option<&str>) -> Value {
    let protocol_version = negotiate_protocol_version(requested_protocol_version);
    json!({
        "protocolVersion": protocol_version,
        "capabilities": {
            "tools": {
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "agy-companion-agent",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "Delegate coding tasks to enabled local sub-agent harnesses (codex, claude, grok-build) using `delegate`, or inspect availability with `agents_status`. Always pass `conversation_id` (from `<user_information>`) when available so each session gets an isolated sub-agent thread; pass `session_id` for independent parallel threads within the same conversation."
    })
}

pub fn tools_list_result() -> Value {
    json!({
        "tools": [
            {
                "name": "delegate",
                "title": "Delegate to Sub-Agent",
                "description": "Run a task with an enabled local sub-agent harness (codex, claude, or grok-build) in a workspace. Pass conversation_id (from <user_information>) when available to isolate sessions per conversation/sub-agent; follow-up calls reuse that session automatically unless new_session=true. Use mode='plan' for read-only analysis and mode='agent' when edits or commands are allowed.",
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "openWorldHint": true
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["agent", "prompt", "cwd"],
                    "properties": {
                        "agent": {
                            "type": "string",
                            "enum": ["codex", "claude", "grok-build"],
                            "description": "Target sub-agent harness provider."
                        },
                        "prompt": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Task or follow-up instruction for the sub-agent."
                        },
                        "cwd": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Absolute path (or ~/...) to the local workspace or git worktree."
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["plan", "agent"],
                            "description": "Execution mode: 'plan' (read-only) or 'agent' (edits/commands allowed). Defaults to the provider's configured default_mode."
                        },
                        "model": {
                            "type": "string",
                            "description": "Optional model override for the selected harness."
                        },
                        "reasoning_effort": {
                            "type": "string",
                            "enum": ["low", "medium", "high", "xhigh", "max"],
                            "description": "Optional reasoning effort override."
                        },
                        "conversation_id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 128,
                            "pattern": "^[A-Za-z0-9._:-]+$",
                            "description": "Optional Antigravity conversation ID (from <user_information>) to isolate the sub-agent session per conversation or sub-agent. Omit only if the host does not provide one."
                        },
                        "session_id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 128,
                            "pattern": "^[A-Za-z0-9._:-]+$",
                            "description": "Optional explicit session handle for an independent parallel thread. Combined with conversation_id when both are provided."
                        },
                        "new_session": {
                            "type": "boolean",
                            "description": "Start a fresh session instead of resuming an existing workspace session."
                        }
                    }
                }
            },
            {
                "name": "agents_status",
                "title": "Sub-Agent Providers Status",
                "description": "Inspect which sub-agent providers (codex, claude, grok-build) are enabled in Antigravity Companion, along with CLI/runtime availability and authentication readiness.",
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }
            }
        ]
    })
}
