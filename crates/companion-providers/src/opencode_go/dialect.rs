//! OpenCode Go dialects for the shared [`crate::chat_completions::ChatCompletionAdapter`],
//! [`crate::responses::ResponsesAdapter`], and [`crate::anthropic_messages::AnthropicMessagesAdapter`].

use companion_core::{
    OpenCodeGoEffort, OpenCodeGoReasoningField, ProviderId, RoutingEffort, SecretString,
    find_opencode_go_model, opencode_go_catalog, parse_routing_slug, resolve_opencode_go_effort,
};
use http::header::{self, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use super::provider::{AuthSource, SESSION_HEADER, session_header_value};
use super::translate::{requested_effort_from_gemini_root, sanitize_opencode_go_error_json};
use crate::anthropic_messages::{
    AnthropicMessagesDialect, AnthropicModelCapabilities, ResolvedMessagesModel,
};
use crate::chat_completions::{ChatCompletionDialect, ResolvedChatModel};
use crate::responses::{PreparedRequestAuth, ResolvedResponsesModel, ResponsesDialect};
use crate::{BoxFuture, ForwardRequest, ProviderError};

/// Path of the chat-completions endpoint under the OpenCode Go base URL.
pub const OPENCODE_GO_CHAT_COMPLETIONS_PATH: &str = "/openai/v1/chat/completions";
/// Path of the Responses API endpoint under the OpenCode Go base URL.
pub const OPENCODE_GO_RESPONSES_PATH: &str = "/openai/v1/responses";
/// Path of the Anthropic Messages API endpoint under the OpenCode Go base URL.
pub const OPENCODE_GO_MESSAGES_PATH: &str = "/anthropic/v1/messages";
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

fn routing_effort_to_opencode_go(effort: RoutingEffort) -> Option<OpenCodeGoEffort> {
    match effort {
        RoutingEffort::Off => Some(OpenCodeGoEffort::Off),
        RoutingEffort::On => None,
        RoutingEffort::Minimal => Some(OpenCodeGoEffort::Minimal),
        RoutingEffort::Low => Some(OpenCodeGoEffort::Low),
        RoutingEffort::Medium => Some(OpenCodeGoEffort::Medium),
        RoutingEffort::High => Some(OpenCodeGoEffort::High),
        RoutingEffort::XHigh => Some(OpenCodeGoEffort::XHigh),
        RoutingEffort::Max => Some(OpenCodeGoEffort::Max),
    }
}

fn parse_opencode_go_effort_str(raw: &str) -> Option<OpenCodeGoEffort> {
    match raw {
        "none" | "off" => Some(OpenCodeGoEffort::Off),
        "minimal" => Some(OpenCodeGoEffort::Minimal),
        "low" => Some(OpenCodeGoEffort::Low),
        "medium" => Some(OpenCodeGoEffort::Medium),
        "high" => Some(OpenCodeGoEffort::High),
        "xhigh" => Some(OpenCodeGoEffort::XHigh),
        "max" => Some(OpenCodeGoEffort::Max),
        _ => None,
    }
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

    /// `url_model` may be a canonical `ocgo--<escaped>[~e<effort>]` slug or legacy `ocgo-<id>[-<effort>]`.
    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        let routed = parse_routing_slug(url_model)
            .map_err(|_| ProviderError::InvalidPath("unsupported OpenCode Go model".to_string()))?;
        if routed.target.provider != ProviderId::OpenCodeGo {
            return Err(ProviderError::InvalidPath(
                "unsupported OpenCode Go model".to_string(),
            ));
        }
        Ok(ResolvedChatModel {
            upstream_model: routed.target.upstream_model.clone(),
            canonical_model: routed.target.upstream_model,
            effort_override: routed.effort,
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
        let effort = match resolved.effort_override {
            Some(RoutingEffort::On) | None => requested_effort_from_gemini_root(gemini_root)
                .and_then(|wanted| resolve_opencode_go_effort(&resolved.upstream_model, wanted)),
            Some(eff) => routing_effort_to_opencode_go(eff)
                .and_then(|wanted| resolve_opencode_go_effort(&resolved.upstream_model, wanted)),
        };
        if let Some(effort) = effort {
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
        let routed = parse_routing_slug(url_model)
            .map_err(|_| ProviderError::InvalidPath("unsupported OpenCode Go model".to_string()))?;
        if routed.target.provider != ProviderId::OpenCodeGo {
            return Err(ProviderError::InvalidPath(
                "unsupported OpenCode Go model".to_string(),
            ));
        }
        let (disable_reasoning, effort_override) = match routed.effort {
            None | Some(RoutingEffort::On) => (false, None),
            Some(RoutingEffort::Off) => {
                if resolve_opencode_go_effort(&routed.target.upstream_model, OpenCodeGoEffort::Off)
                    .is_some()
                {
                    (false, Some("off".to_string()))
                } else {
                    (true, None)
                }
            }
            Some(eff) => (false, Some(eff.as_str().to_string())),
        };
        Ok(ResolvedResponsesModel {
            upstream_model: routed.target.upstream_model.clone(),
            canonical_model: routed.target.upstream_model,
            effort_override,
            disable_reasoning,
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
        if !resolved.disable_reasoning {
            let effort = if let Some(eff_str) = resolved.effort_override.as_deref() {
                parse_opencode_go_effort_str(eff_str)
                    .and_then(|wanted| resolve_opencode_go_effort(&resolved.upstream_model, wanted))
            } else {
                requested_effort_from_gemini_root(gemini_root)
                    .and_then(|wanted| resolve_opencode_go_effort(&resolved.upstream_model, wanted))
            };
            if let Some(effort) = effort {
                body.insert("reasoning".to_string(), json!({ "effort": effort }));
            }
        }
        strip_unsupported_sampling_params(
            body,
            &resolved.upstream_model,
            find_opencode_go_model(&resolved.upstream_model).as_ref(),
        );
        clamp_tool_choice(body, &resolved.upstream_model, true);
    }

    fn sanitize_error_json(&self, status: u16, body: &[u8]) -> Option<(u16, Value)> {
        Some(sanitize_opencode_go_error_json(status, body))
    }
}

pub(super) fn strip_unsupported_sampling_params(
    body: &mut Map<String, Value>,
    upstream_model: &str,
    model_info: Option<&companion_core::opencode_go::OpenCodeGoModelInfo>,
) {
    if let Some(info) = model_info {
        if !info.supports_temperature {
            body.remove("temperature");
        }
        if !info.supports_top_p {
            body.remove("top_p");
        }
    }
    let reasoning_effort = body
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str);
    if upstream_model.starts_with("gpt-") && reasoning_effort != Some("none") {
        body.remove("temperature");
        body.remove("top_p");
    }
}

/// OpenCode Go [`AnthropicMessagesDialect`] for models served via `/anthropic/v1/messages`.
#[derive(Clone)]
pub struct OpenCodeGoMessagesDialect {
    auth: AuthSource,
}

impl OpenCodeGoMessagesDialect {
    pub(super) fn new(auth: AuthSource) -> Self {
        Self { auth }
    }
}

pub(super) fn is_claude_model_id(upstream: &str) -> bool {
    upstream.eq_ignore_ascii_case("claude")
        || upstream
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("claude-"))
}

impl AnthropicMessagesDialect for OpenCodeGoMessagesDialect {
    type AuthContext = ();

    fn provider_name(&self) -> &'static str {
        "opencode-go"
    }

    fn provider_display_name(&self) -> &'static str {
        "OpenCode Go"
    }

    fn messages_path(&self) -> &'static str {
        OPENCODE_GO_MESSAGES_PATH
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-ocgo-"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedMessagesModel, ProviderError> {
        let routed = parse_routing_slug(url_model)
            .map_err(|_| ProviderError::InvalidPath("unsupported OpenCode Go model".to_string()))?;
        if routed.target.provider != ProviderId::OpenCodeGo {
            return Err(ProviderError::InvalidPath(
                "unsupported OpenCode Go model".to_string(),
            ));
        }
        let upstream = routed.target.upstream_model;
        // Single catalog snapshot lookup to avoid catalog tearing across capability fields.
        let catalog = opencode_go_catalog();
        let is_claude = is_claude_model_id(&upstream);
        let caps = match catalog.find(&upstream) {
            Some(info) => AnthropicModelCapabilities {
                max_output_tokens: info.max_output_tokens,
                reasoning_supported: info.reasoning_supported,
                reasoning_toggle: info.reasoning_toggle,
                reasoning_budget_supported: info.reasoning_budget_supported,
                reasoning_budget_max: info.reasoning_budget_max,
                efforts: info.efforts.clone(),
                tool_choices: info.tool_choices.clone(),
                supports_temperature: info.supports_temperature,
                supports_top_p: info.supports_top_p,
                supports_top_k: info.supports_top_k,
                supports_pdf: info.supports_pdf,
                supports_explicit_cache: info.supports_explicit_cache,
                strict_thinking_tool_chain: is_claude,
                adaptive_summarized_display: is_claude,
                mutually_exclusive_temp_and_top_p: is_claude,
            },
            None if catalog.live => {
                return Err(ProviderError::InvalidPath(
                    "unsupported OpenCode Go model".to_string(),
                ));
            }
            None => AnthropicModelCapabilities {
                strict_thinking_tool_chain: is_claude,
                adaptive_summarized_display: is_claude,
                mutually_exclusive_temp_and_top_p: is_claude,
                ..AnthropicModelCapabilities::default()
            },
        };
        Ok(ResolvedMessagesModel {
            upstream_model: upstream.clone(),
            canonical_model: upstream,
            effort_override: routed.effort,
            caps,
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        _session_id: Option<&'a str>,
        _force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        Box::pin(async move {
            let api_key_header = self.auth.resolve_api_key_header_async().await?;
            Ok(PreparedRequestAuth {
                headers: vec![(HeaderName::from_static("x-api-key"), api_key_header)],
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

    fn auth_error_message(&self) -> String {
        "OpenCode Go API key was rejected — check your key in Antigravity Companion settings"
            .to_string()
    }

    fn rate_limit_error_message(&self) -> String {
        "OpenCode Go usage limit or rate limit reached".to_string()
    }

    fn sanitize_error_json(&self, status: u16, body: &[u8]) -> Option<(u16, Value)> {
        Some(sanitize_opencode_go_error_json(status, body))
    }

    fn repair_stringified_tool_args(&self) -> bool {
        true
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
