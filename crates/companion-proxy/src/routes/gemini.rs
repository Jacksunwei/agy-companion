use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::rejection::BytesRejection;
use axum::extract::{OriginalUri, State};
use axum::response::Response;
use bytes::Bytes;
use companion_providers::{ForwardRequest, ProviderError};
use http::{HeaderMap, StatusCode, header};

use crate::ProxyState;

use super::json_error_response;
use super::middleware::{
    body_read_error_response, sanitize_outbound_content_type, sanitize_outbound_retry_after,
    unwrap_bytes_body, validate_inbound_api_key, validate_inbound_content_type,
};
use super::tee::{TrackedStream, UsageCollector, UsageOrigin, UsageTeeStream, select_tee_mode};
use super::thought_sig::{
    SniffedErrorPrefix, THOUGHT_SIG_ERROR_SNIFF_MAX_BYTES, body_contains_function_call,
    body_contains_thought_signature, heal_thought_signatures_for_retry,
    is_invalid_thought_signature_error, is_missing_thought_signature_error, replay_buffered_stream,
    sniff_error_prefix,
};

const GEMINI_MODELS_PREFIX: &str = "/v1beta/models/";

pub(super) async fn proxy_gemini_handler(
    State(state): State<ProxyState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match unwrap_bytes_body(body) {
        Ok(bytes) => bytes,
        Err(err) => return body_read_error_response(err),
    };

    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path());
    if !path_and_query.starts_with(GEMINI_MODELS_PREFIX) {
        return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
    }

    let model = extract_model_name(path_and_query);
    let max_model_len = companion_core::MAX_GEMINI_MODEL_LEN
        .max(companion_core::MAX_CODEX_MODEL_LEN)
        .max(companion_core::MAX_OLLAMA_MODEL_LEN)
        .max(companion_core::MAX_OPENROUTER_SLUG_LEN)
        .max(
            companion_core::OPENCODE_GO_MODEL_PREFIX.len()
                + companion_core::opencode_go::MAX_OPENCODE_GO_MODEL_LEN
                + companion_core::opencode_go::MAX_OPENCODE_GO_EFFORT_SUFFIX_LEN,
        );
    if model == "unknown"
        || model.len() > max_model_len
        || model == "."
        || model.contains("..")
        || model.contains(['?', '#', '/', '\\', '%', ';'])
        || !model.bytes().all(|b| (0x21..=0x7E).contains(&b))
    {
        return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
    }
    let is_openrouter = companion_core::is_openrouter_proxy_slug(&model);
    let is_gemini = !is_openrouter && companion_core::is_supported_gemini_model(&model);
    let is_opencode_go =
        !is_openrouter && !is_gemini && companion_core::is_opencode_go_model(&model);
    let is_ollama =
        !is_openrouter && !is_gemini && !is_opencode_go && companion_core::is_ollama_model(&model);
    let is_codex = !is_openrouter
        && !is_gemini
        && !is_opencode_go
        && !is_ollama
        && companion_core::is_codex_model(&model);
    if !is_openrouter && !is_gemini && !is_opencode_go && !is_ollama && !is_codex {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            "unsupported model: only Gemini 3.8+ and Gemini 4+, supported OpenAI Codex, Ollama, OpenRouter, or OpenCode Go (ocgo-*) models are supported (unset GOOGLE_GEMINI_BASE_URL to reach Gemini API directly)",
        );
    }

    let content_type = match validate_inbound_content_type(&headers) {
        Ok(ct) => ct,
        Err(msg) => return json_error_response(StatusCode::BAD_REQUEST, msg),
    };

    let active = state.active_provider().await;
    let api_key_override = if is_gemini {
        match validate_inbound_api_key(&headers, active.has_configured_api_key) {
            Ok(key) => key,
            Err(msg) => return json_error_response(StatusCode::BAD_REQUEST, msg),
        }
    } else {
        None
    };

    let (target_provider, origin) = if is_openrouter {
        let Some(openrouter) = active.openrouter_provider.as_ref() else {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "OpenRouter API key is not configured — add it in Antigravity Companion settings",
            );
        };
        (Arc::clone(openrouter), UsageOrigin::OpenRouterProxy)
    } else if is_gemini {
        (Arc::clone(&active.provider), UsageOrigin::GeminiProxy)
    } else if is_opencode_go {
        let Some(opencode_go) = active.opencode_go_provider.as_ref() else {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                companion_providers::OPENCODE_GO_NOT_AUTHENTICATED_MSG,
            );
        };
        (
            Arc::clone(opencode_go) as Arc<dyn companion_providers::ProviderAdapter>,
            UsageOrigin::OpenCodeGoProxy,
        )
    } else if is_ollama {
        let Some(ollama) = active.ollama_provider.as_ref() else {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "Ollama API key is not configured — add it in Antigravity Companion settings",
            );
        };
        (Arc::clone(ollama), UsageOrigin::OllamaProxy)
    } else {
        let Some(codex) = active.codex_provider.as_ref() else {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "OpenAI Codex is not signed in — sign in with ChatGPT in Antigravity Companion settings",
            );
        };
        (Arc::clone(codex), UsageOrigin::CodexProxy)
    };

    let started_at = Instant::now();
    let has_thought_sig = is_gemini && body_contains_thought_signature(&body);
    let has_function_call = is_gemini && body_contains_function_call(&body);
    let session_ctx = crate::session::extract_request_session_context(&body);
    let conversation_id = session_ctx.conversation_id;
    let project = session_ctx.project;
    let forward_req = ForwardRequest {
        path_and_query: path_and_query.to_string(),
        body: body.clone(),
        content_type: content_type.clone(),
        api_key_override: api_key_override.clone(),
        conversation_id: conversation_id.clone(),
    };

    let mut upstream = match target_provider.forward_gemini(forward_req).await {
        Ok(resp) => resp,
        Err(ProviderError::InvalidPath(_)) => {
            return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
        }
        Err(ProviderError::InvalidRequest(msg)) => {
            return json_error_response(StatusCode::BAD_REQUEST, &msg);
        }
        Err(ProviderError::MissingApiKey) => {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "missing Gemini API key: configure it in Antigravity Companion settings (auth/gemini.json) or set GEMINI_API_KEY",
            );
        }
        Err(ProviderError::NotAuthenticated(msg)) => {
            let trimmed = msg.trim();
            let message = if trimmed.is_empty() {
                "provider authentication required — configure credentials in Antigravity Companion settings"
            } else {
                trimmed
            };
            return json_error_response(StatusCode::UNAUTHORIZED, message);
        }
        Err(ProviderError::AuthExpired(msg)) => {
            let trimmed = msg.trim();
            let message = if trimmed.is_empty() {
                "provider session expired — sign in again"
            } else {
                trimmed
            };
            return json_error_response(StatusCode::UNAUTHORIZED, message);
        }
        Err(ProviderError::OAuth(_)) => {
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            tracing::warn!(
                provider = origin.provider(),
                model = %model,
                error_kind = "oauth",
                elapsed_ms,
                retried = false,
                wake_epoch = state.wake_epoch(),
                "upstream OAuth error"
            );
            return json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream OAuth authentication failed",
            );
        }
        Err(ProviderError::AuthStore(_)) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credential store error",
            );
        }
        Err(ProviderError::InvalidConfig(_)) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "provider configuration error",
            );
        }
        Err(ProviderError::Upstream(_)) => {
            return json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream provider temporarily unavailable",
            );
        }
    };

    // Mid-conversation switching from Vertex/CloudCode, Codex, or unsigned Ollama turns to
    // Gemini Developer API can carry foreign thoughtSignature tokens or unsigned functionCall
    // turns that generativelanguage.googleapis.com rejects with 400. Keep byte-for-byte
    // pass-through on the normal path (S4), and heal once on an explicit 400.
    if is_gemini
        && upstream.status == StatusCode::BAD_REQUEST.as_u16()
        && (has_thought_sig || has_function_call)
    {
        let SniffedErrorPrefix {
            sniffed,
            leftover,
            stream_err,
            remainder,
        } = sniff_error_prefix(upstream.stream, THOUGHT_SIG_ERROR_SNIFF_MAX_BYTES).await;
        if (is_invalid_thought_signature_error(&sniffed)
            || is_missing_thought_signature_error(&sniffed))
            && let Some(healed_body) = heal_thought_signatures_for_retry(&body)
        {
            tracing::info!(
                model = %model,
                "retrying Gemini request once with healed thoughtSignature / sentinel fields"
            );
            let retry_req = ForwardRequest {
                path_and_query: path_and_query.to_string(),
                body: healed_body,
                content_type,
                api_key_override,
                conversation_id: conversation_id.clone(),
            };
            match target_provider.forward_gemini(retry_req).await {
                Ok(retry_resp) => {
                    upstream = retry_resp;
                }
                Err(_) => {
                    let prefix = Bytes::from(sniffed);
                    upstream.stream =
                        replay_buffered_stream(prefix, leftover, stream_err, remainder);
                }
            }
        } else {
            let prefix = Bytes::from(sniffed);
            upstream.stream = replay_buffered_stream(prefix, leftover, stream_err, remainder);
        }
    }

    let status = StatusCode::from_u16(upstream.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let mut response_builder = Response::builder().status(status);
    if let Some(ct_header) = sanitize_outbound_content_type(upstream.content_type.as_deref()) {
        response_builder = response_builder.header(header::CONTENT_TYPE, ct_header);
    }
    if let Some(retry_after_header) = sanitize_outbound_retry_after(upstream.retry_after.as_deref())
    {
        response_builder = response_builder.header(header::RETRY_AFTER, retry_after_header);
    }

    let stream_guard = state.enter_request();
    let body = if status.is_success() {
        let collector = UsageCollector::from_mode(select_tee_mode(
            upstream.content_type.as_deref(),
            path_and_query,
        ));
        let model = if is_openrouter {
            companion_core::parse_openrouter_proxy_slug(&model)
                .map(|(canonical, _)| canonical)
                .unwrap_or_else(|| companion_core::canonicalize_model_id(&model))
        } else {
            companion_core::canonicalize_model_id(&model)
        };
        Body::from_stream(UsageTeeStream {
            inner: upstream.stream,
            collector,
            stats: Arc::clone(state.stats()),
            usage_sink: Arc::clone(state.usage_sink()),
            origin,
            model,
            conversation_id,
            project,
            started_at,
            bytes_forwarded: 0,
            finalized: false,
            errored: false,
            guard: stream_guard,
        })
    } else {
        Body::from_stream(TrackedStream {
            inner: upstream.stream,
            guard: stream_guard,
        })
    };

    match response_builder.body(body) {
        Ok(resp) => resp,
        Err(_) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build proxy response",
        ),
    }
}

fn extract_model_name(path_and_query: &str) -> String {
    let path = path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p);
    let after_prefix = path.strip_prefix(GEMINI_MODELS_PREFIX).unwrap_or(path);
    let after_optional_models = after_prefix.strip_prefix("models/").unwrap_or(after_prefix);
    let Some((before_action, action)) = after_optional_models.rsplit_once(':') else {
        return "unknown".to_string();
    };
    if !matches!(action, "streamGenerateContent" | "generateContent") {
        return "unknown".to_string();
    }
    let cleaned = before_action.trim_matches('/');
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned.to_string()
    }
}
