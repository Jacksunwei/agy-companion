//! OpenCode Go dialects for the shared [`crate::chat_completions::ChatCompletionAdapter`] and
//! [`crate::responses::ResponsesAdapter`].

use companion_core::{
    OpenCodeGoReasoningField, SecretString, find_opencode_go_model, opencode_go_upstream_model,
    resolve_opencode_go_effort, split_opencode_go_effort_suffix,
};
use http::header::{self, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use super::provider::{AuthSource, SESSION_HEADER, session_header_value};
use super::translate::{requested_effort_from_gemini_root, sanitize_opencode_go_error_json};
use crate::chat_completions::{ChatCompletionDialect, ResolvedChatModel};
use crate::responses::{PreparedRequestAuth, ResolvedResponsesModel, ResponsesDialect};
use crate::{BoxFuture, ForwardRequest, ProviderError};

/// Path of the chat-completions endpoint under the OpenCode Go base URL.
pub const OPENCODE_GO_CHAT_COMPLETIONS_PATH: &str = "/openai/v1/chat/completions";
/// Path of the Responses API endpoint under the OpenCode Go base URL.
pub const OPENCODE_GO_RESPONSES_PATH: &str = "/openai/v1/responses";
/// Base64-encoded `thoughtSignature` namespace prefix for OpenCode Go `reasoning_details`.
pub const OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:ocgo:v1:";

#[derive(Clone)]
pub struct OpenCodeGoDialect {
    auth: AuthSource,
}

impl OpenCodeGoDialect {
    pub(super) fn new(auth: AuthSource) -> Self {
        Self { auth }
    }
}

/// Reasoning effort for one request: an explicit `-<effort>` suffix in the picker model ID
/// wins over the request's thinking config (Antigravity's picker variants send
/// `thinkingLevel`), which is clamped to what the model supports.
pub(super) fn effective_effort(
    picker_model: &str,
    gemini_root: &Map<String, Value>,
) -> Option<&'static str> {
    let requested = opencode_go_upstream_model(picker_model)?;
    let (upstream, suffix_effort) = split_opencode_go_effort_suffix(requested);
    suffix_effort.or_else(|| {
        requested_effort_from_gemini_root(gemini_root)
            .and_then(|wanted| resolve_opencode_go_effort(upstream, wanted))
    })
}

impl ChatCompletionDialect for OpenCodeGoDialect {
    fn provider_name(&self) -> &'static str {
        "opencode-go"
    }

    fn provider_display_name(&self) -> &'static str {
        "OpenCode Go"
    }

    fn completions_path(&self) -> &'static str {
        OPENCODE_GO_CHAT_COMPLETIONS_PATH
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-ocgo-"
    }

    fn thought_signature_prefix(&self) -> &'static str {
        OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX
    }

    fn supports_reasoning_details_roundtrip(&self, upstream_model: &str) -> bool {
        find_opencode_go_model(upstream_model)
            .is_some_and(|m| m.reasoning_field == OpenCodeGoReasoningField::ReasoningDetails)
    }

    /// `url_model` is the picker ID (`ocgo-<id>[-<effort>]`); the canonical model keeps it so
    /// the effort suffix is still visible to [`Self::customize_request_from_gemini`].
    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        let requested = opencode_go_upstream_model(url_model).ok_or_else(|| {
            ProviderError::InvalidPath("unsupported OpenCode Go model".to_string())
        })?;
        let (upstream, _) = split_opencode_go_effort_suffix(requested);
        Ok(ResolvedChatModel {
            upstream_model: upstream.to_string(),
            canonical_model: url_model.to_string(),
            effort_override: None,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        self.auth.resolve_bearer_secret().map(Some)
    }

    fn resolve_bearer_token(&self) -> BoxFuture<'_, Result<Option<SecretString>, ProviderError>> {
        Box::pin(async move { self.auth.resolve_bearer_secret_async().await.map(Some) })
    }

    fn request_headers(&self, req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        vec![(
            SESSION_HEADER,
            session_header_value(req.conversation_id.as_deref()),
        )]
    }

    fn customize_request_from_gemini(
        &self,
        body: &mut Map<String, Value>,
        resolved: &ResolvedChatModel,
        gemini_root: &Map<String, Value>,
    ) {
        if let Some(effort) = effective_effort(&resolved.canonical_model, gemini_root) {
            body.insert("reasoning_effort".to_string(), json!(effort));
        }
        clamp_tool_choice(body, &resolved.upstream_model, false);
    }

    fn reasoning_text_echo_field(&self, upstream_model: &str) -> Option<&'static str> {
        find_opencode_go_model(upstream_model)
            .is_some_and(|m| m.reasoning_field == OpenCodeGoReasoningField::ReasoningContent)
            .then_some("reasoning_content")
    }

    fn sanitize_error_json(&self, status: u16, body: &[u8]) -> Option<(u16, Value)> {
        Some(sanitize_opencode_go_error_json(status, body))
    }

    fn repair_stringified_tool_args(&self) -> bool {
        true
    }
}

/// OpenCode Go [`ResponsesDialect`] for models served via `/openai/v1/responses`.
#[derive(Clone)]
pub struct OpenCodeGoResponsesDialect {
    auth: AuthSource,
}

impl OpenCodeGoResponsesDialect {
    pub(super) fn new(auth: AuthSource) -> Self {
        Self { auth }
    }
}

impl ResponsesDialect for OpenCodeGoResponsesDialect {
    type AuthContext = ();

    fn provider_name(&self) -> &'static str {
        "opencode-go"
    }

    fn provider_display_name(&self) -> &'static str {
        "OpenCode Go"
    }

    fn responses_path(&self) -> &'static str {
        OPENCODE_GO_RESPONSES_PATH
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedResponsesModel, ProviderError> {
        let requested = opencode_go_upstream_model(url_model).ok_or_else(|| {
            ProviderError::InvalidPath("unsupported OpenCode Go model".to_string())
        })?;
        let (upstream, _) = split_opencode_go_effort_suffix(requested);
        Ok(ResolvedResponsesModel {
            upstream_model: upstream.to_string(),
            canonical_model: url_model.to_string(),
            effort_override: None,
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        _session_id: Option<&'a str>,
        _force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        Box::pin(async move {
            let auth_header = self.auth.resolve_bearer_header_async().await?;
            Ok(PreparedRequestAuth {
                headers: vec![(header::AUTHORIZATION, auth_header)],
                context: (),
            })
        })
    }

    fn request_headers(&self, req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        vec![(
            SESSION_HEADER,
            session_header_value(req.conversation_id.as_deref()),
        )]
    }

    fn send_sampling_params(&self) -> bool {
        true
    }

    fn repair_stringified_tool_args(&self) -> bool {
        true
    }

    fn auth_error_message(&self) -> String {
        "OpenCode Go API key was rejected — check your key in Antigravity Companion settings"
            .to_string()
    }

    fn rate_limit_error_message(&self) -> String {
        "OpenCode Go usage limit or rate limit reached".to_string()
    }

    fn customize_request_from_gemini(
        &self,
        body: &mut Map<String, Value>,
        resolved: &ResolvedResponsesModel,
        gemini_root: &Map<String, Value>,
    ) {
        body.remove("reasoning");
        if let Some(effort) = effective_effort(&resolved.canonical_model, gemini_root) {
            body.insert("reasoning".to_string(), json!({ "effort": effort }));
        }
        clamp_tool_choice(body, &resolved.upstream_model, true);
    }

    fn sanitize_error_json(&self, status: u16, body: &[u8]) -> Option<(u16, Value)> {
        Some(sanitize_opencode_go_error_json(status, body))
    }
}

#[derive(Clone, Copy)]
enum RequestedToolChoice {
    ToolObject,
    Required,
    None,
    Auto,
}

fn has_tool_history(body: &Map<String, Value>, is_responses: bool) -> bool {
    if is_responses {
        body.get("input")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("function_call" | "function_call_output")
                    )
                })
            })
    } else {
        body.get("messages")
            .and_then(Value::as_array)
            .is_some_and(|msgs| {
                msgs.iter().any(|msg| {
                    msg.get("role").and_then(Value::as_str) == Some("tool")
                        || msg
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_some_and(|calls| !calls.is_empty())
                })
            })
    }
}

pub(super) fn clamp_tool_choice(
    body: &mut Map<String, Value>,
    upstream_model: &str,
    is_responses: bool,
) {
    let Some(supported) = find_opencode_go_model(upstream_model).and_then(|m| m.tool_choices)
    else {
        return;
    };
    clamp_tool_choice_with_supported(body, &supported, is_responses);
}

pub(super) fn clamp_tool_choice_with_supported(
    body: &mut Map<String, Value>,
    supported: &[&str],
    is_responses: bool,
) {
    let requested = match body.get("tool_choice") {
        Some(Value::Object(_)) => RequestedToolChoice::ToolObject,
        Some(Value::String(s)) => match s.as_str() {
            "required" => RequestedToolChoice::Required,
            "none" => RequestedToolChoice::None,
            "auto" => RequestedToolChoice::Auto,
            _ => return,
        },
        _ => return,
    };
    let has = |token: &str| supported.contains(&token);
    match requested {
        RequestedToolChoice::ToolObject => {
            if has("tool") {
                return;
            }
            if has("required") {
                body.insert("tool_choice".to_string(), json!("required"));
            } else if has("auto") {
                body.insert("tool_choice".to_string(), json!("auto"));
            } else {
                body.remove("tool_choice");
            }
        }
        RequestedToolChoice::Required => {
            if has("required") {
                return;
            }
            if has("auto") {
                body.insert("tool_choice".to_string(), json!("auto"));
            } else {
                body.remove("tool_choice");
            }
        }
        RequestedToolChoice::None => {
            if has("none") {
                return;
            }
            if !has_tool_history(body, is_responses) {
                body.remove("tools");
                body.remove("tool_choice");
            } else if has("auto") {
                body.insert("tool_choice".to_string(), json!("auto"));
            } else {
                body.remove("tool_choice");
            }
        }
        RequestedToolChoice::Auto => {
            if !has("auto") {
                body.remove("tool_choice");
            }
        }
    }
}
