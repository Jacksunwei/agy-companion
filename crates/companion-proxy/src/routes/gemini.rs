use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::rejection::BytesRejection;
use axum::extract::{OriginalUri, State};
use axum::response::Response;
use bytes::Bytes;
use companion_core::{ProviderId, RoutingSlugError};
use companion_providers::{ForwardRequest, ProviderError, parse_retry_after_ms};
use http::{HeaderMap, StatusCode, header};

use crate::{ProxyState, TelemetryProvider};

use super::json_error_response;
use super::middleware::{
    body_read_error_response, sanitize_outbound_content_type, sanitize_outbound_retry_after,
    unwrap_bytes_body, validate_inbound_api_key, validate_inbound_content_type,
};
use super::tee::{TrackedStream, UsageCollector, UsageOrigin, UsageTeeStream, select_tee_mode};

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
    #[cfg(feature = "dev-debug")]
    let mut debug_session = if state.dev_debug_enabled().await {
        state.dev_debug_controller().map(|controller| {
            crate::dev_debug::DebugRequestSession::new(
                Arc::clone(controller),
                "gemini",
                None,
                "POST",
                path_and_query,
                &headers,
                &body,
            )
        })
    } else {
        None
    };

    let Some(raw_slug) = parse_gemini_route_parts(path_and_query) else {
        #[cfg(feature = "dev-debug")]
        if let Some(session) = debug_session {
            session.emit_early_json_error(
                StatusCode::BAD_REQUEST,
                "invalid request path",
                "invalid request path",
            );
        }
        return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
    };

    let routed = match companion_core::parse_routing_slug(raw_slug) {
        Ok(routed) => routed,
        Err(
            RoutingSlugError::Empty
            | RoutingSlugError::TooLong { .. }
            | RoutingSlugError::InvalidChar
            | RoutingSlugError::PathTraversal,
        ) => {
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid request path",
                    "invalid request path",
                );
            }
            return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
        }
        Err(
            RoutingSlugError::UnknownProvider(_)
            | RoutingSlugError::InvalidEscape(_)
            | RoutingSlugError::DuplicateEffort
            | RoutingSlugError::InvalidEffort(_)
            | RoutingSlugError::EmptyUpstreamModel
            | RoutingSlugError::InvalidUpstreamModel(_),
        ) => {
            let msg = "unsupported model: only Gemini 3.8+ and Gemini 4+, supported OpenAI Codex, Ollama, Ollama Local, OpenRouter, or OpenCode Go models are supported (unset GOOGLE_GEMINI_BASE_URL to reach Gemini API directly)";
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(StatusCode::BAD_REQUEST, msg, msg);
            }
            return json_error_response(StatusCode::BAD_REQUEST, msg);
        }
    };

    let content_type = match validate_inbound_content_type(&headers) {
        Ok(ct) => ct,
        Err(msg) => {
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(StatusCode::BAD_REQUEST, msg, msg);
            }
            return json_error_response(StatusCode::BAD_REQUEST, msg);
        }
    };

    let active = state.active_provider().await;
    let (target_provider, origin, api_key_override, forward_path_and_query) = match routed
        .target
        .provider
    {
        ProviderId::Gemini => {
            let api_key_override =
                match validate_inbound_api_key(&headers, active.has_configured_api_key) {
                    Ok(key) => key,
                    Err(msg) => {
                        #[cfg(feature = "dev-debug")]
                        if let Some(session) = debug_session {
                            session.emit_early_json_error(StatusCode::BAD_REQUEST, msg, msg);
                        }
                        return json_error_response(StatusCode::BAD_REQUEST, msg);
                    }
                };
            (
                Arc::clone(&active.provider),
                UsageOrigin::GeminiProxy,
                api_key_override,
                path_and_query.to_string(),
            )
        }
        ProviderId::OpenAiCodex => {
            let Some(codex) = active.codex_provider.as_ref() else {
                let msg = "OpenAI Codex is not signed in — sign in with ChatGPT in Antigravity Companion settings";
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(UsageOrigin::CodexProxy.provider());
                    session.set_model(Some(companion_core::canonicalize_model_id(
                        &routed.target.upstream_model,
                    )));
                    session.emit_early_json_error(StatusCode::UNAUTHORIZED, msg, msg);
                }
                return json_error_response(StatusCode::UNAUTHORIZED, msg);
            };
            (
                Arc::clone(codex),
                UsageOrigin::CodexProxy,
                None,
                path_and_query.to_string(),
            )
        }
        ProviderId::Ollama => {
            let Some(ollama) = active.ollama_provider.as_ref() else {
                let msg =
                    "Ollama API key is not configured — add it in Antigravity Companion settings";
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(UsageOrigin::OllamaProxy.provider());
                    let resolved = companion_core::resolve_upstream_model(
                        ProviderId::Ollama,
                        &routed.target.upstream_model,
                    );
                    session.set_model(Some(companion_core::canonicalize_model_id(&resolved)));
                    session.emit_early_json_error(StatusCode::UNAUTHORIZED, msg, msg);
                }
                return json_error_response(StatusCode::UNAUTHORIZED, msg);
            };
            (
                Arc::clone(ollama),
                UsageOrigin::OllamaProxy,
                None,
                path_and_query.to_string(),
            )
        }
        ProviderId::OllamaLocal => {
            let Some(ollama_local) = active.ollama_local_provider.as_ref() else {
                let msg =
                    "Ollama Local is not enabled — enable it in Antigravity Companion settings";
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(UsageOrigin::OllamaLocalProxy.provider());
                    session.set_model(Some(routed.target.upstream_model.clone()));
                    session.emit_early_json_error(StatusCode::SERVICE_UNAVAILABLE, msg, msg);
                }
                return json_error_response(StatusCode::SERVICE_UNAVAILABLE, msg);
            };
            (
                Arc::clone(ollama_local),
                UsageOrigin::OllamaLocalProxy,
                None,
                path_and_query.to_string(),
            )
        }
        ProviderId::OpenRouter => {
            let Some(openrouter) = active.openrouter_provider.as_ref() else {
                let msg = "OpenRouter API key is not configured — add it in Antigravity Companion settings";
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(UsageOrigin::OpenRouterProxy.provider());
                    let resolved = companion_core::resolve_upstream_model(
                        ProviderId::OpenRouter,
                        &routed.target.upstream_model,
                    );
                    session.set_model(Some(resolved.into_owned()));
                    session.emit_early_json_error(StatusCode::UNAUTHORIZED, msg, msg);
                }
                return json_error_response(StatusCode::UNAUTHORIZED, msg);
            };
            (
                Arc::clone(openrouter),
                UsageOrigin::OpenRouterProxy,
                None,
                path_and_query.to_string(),
            )
        }
        ProviderId::OpenCodeGo => {
            let Some(opencode_go) = active.opencode_go_provider.as_ref() else {
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(UsageOrigin::OpenCodeGoProxy.provider());
                    session.set_model(Some(routed.target.upstream_model.clone()));
                    session.emit_early_json_error(
                        StatusCode::UNAUTHORIZED,
                        companion_providers::OPENCODE_GO_NOT_AUTHENTICATED_MSG,
                        companion_providers::OPENCODE_GO_NOT_AUTHENTICATED_MSG,
                    );
                }
                return json_error_response(
                    StatusCode::UNAUTHORIZED,
                    companion_providers::OPENCODE_GO_NOT_AUTHENTICATED_MSG,
                );
            };
            (
                Arc::clone(opencode_go) as Arc<dyn companion_providers::ProviderAdapter>,
                UsageOrigin::OpenCodeGoProxy,
                None,
                path_and_query.to_string(),
            )
        }
        ProviderId::CustomOpenAi => {
            let Some(endpoint_id) = routed.target.endpoint_id.as_deref() else {
                let msg = "custom model routing slug is missing endpoint id";
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(routed.target.db_provider_key());
                    session.set_model(Some(routed.target.upstream_model.clone()));
                    session.emit_early_json_error(StatusCode::BAD_REQUEST, msg, msg);
                }
                return json_error_response(StatusCode::BAD_REQUEST, msg);
            };
            if let Some(custom_provider) = active.custom_providers.get(endpoint_id) {
                (
                    Arc::clone(custom_provider) as Arc<dyn companion_providers::ProviderAdapter>,
                    UsageOrigin::CustomOpenAiProxy(Arc::from(endpoint_id)),
                    None,
                    path_and_query.to_string(),
                )
            } else if active
                .custom_endpoints_meta
                .iter()
                .any(|ep| ep.id == endpoint_id && !ep.enabled)
            {
                let msg = format!(
                    "Custom endpoint '{endpoint_id}' is disabled — enable it in Antigravity Companion settings"
                );
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(routed.target.db_provider_key());
                    session.set_model(Some(routed.target.upstream_model.clone()));
                    session.emit_early_json_error(StatusCode::SERVICE_UNAVAILABLE, &msg, &msg);
                }
                return json_error_response(StatusCode::SERVICE_UNAVAILABLE, &msg);
            } else {
                let msg = format!("Unknown custom endpoint '{endpoint_id}'");
                #[cfg(feature = "dev-debug")]
                if let Some(mut session) = debug_session {
                    session.set_provider(routed.target.db_provider_key());
                    session.set_model(Some(routed.target.upstream_model.clone()));
                    session.emit_early_json_error(StatusCode::BAD_REQUEST, &msg, &msg);
                }
                return json_error_response(StatusCode::BAD_REQUEST, &msg);
            }
        }
    };
    let telemetry_provider = match routed.target.provider {
        ProviderId::Gemini => TelemetryProvider::Gemini,
        ProviderId::OpenAiCodex => TelemetryProvider::OpenAiCodex,
        ProviderId::Ollama => TelemetryProvider::Ollama,
        ProviderId::OllamaLocal => TelemetryProvider::OllamaLocal,
        ProviderId::OpenRouter => TelemetryProvider::OpenRouter,
        ProviderId::OpenCodeGo => TelemetryProvider::OpenCodeGo,
        ProviderId::CustomOpenAi => TelemetryProvider::CustomOpenAi,
    };

    let concrete_upstream = companion_core::resolve_upstream_model(
        routed.target.provider,
        &routed.target.upstream_model,
    );
    let canonical_model = match routed.target.provider {
        ProviderId::Gemini | ProviderId::OpenAiCodex | ProviderId::Ollama => {
            companion_core::canonicalize_model_id(&concrete_upstream)
        }
        ProviderId::OllamaLocal
        | ProviderId::OpenRouter
        | ProviderId::OpenCodeGo
        | ProviderId::CustomOpenAi => concrete_upstream.into_owned(),
    };

    #[cfg(feature = "dev-debug")]
    if let Some(ref mut session) = debug_session {
        session.set_provider(origin.provider());
        session.set_model(Some(canonical_model.clone()));
    }

    let started_at = Instant::now();
    let session_ctx = crate::session::extract_request_session_context(&body);
    let conversation_id = session_ctx.conversation_id;
    let project = session_ctx.project;
    #[cfg(feature = "dev-debug")]
    if let Some(ref mut session) = debug_session {
        session.set_conversation_id(conversation_id.clone());
    }
    let forward_req = ForwardRequest {
        path_and_query: forward_path_and_query.clone(),
        body: body.clone(),
        content_type: content_type.clone(),
        api_key_override: api_key_override.clone(),
        conversation_id: conversation_id.clone(),
    };

    #[cfg(feature = "dev-debug")]
    let forward_res = match debug_session.as_ref() {
        Some(session) => {
            companion_providers::dev_debug::ACTIVE_DEBUG_RECORDER
                .scope(
                    Arc::clone(session.recorder()),
                    target_provider.forward_gemini(forward_req),
                )
                .await
        }
        None => target_provider.forward_gemini(forward_req).await,
    };
    #[cfg(not(feature = "dev-debug"))]
    let forward_res = target_provider.forward_gemini(forward_req).await;

    let upstream = match forward_res {
        Ok(resp) => resp,
        Err(err) => {
            if matches!(err, ProviderError::Upstream(_)) {
                state
                    .stats()
                    .record_provider_error(telemetry_provider, 503, None);
            }
            let err_detail = err.to_string();
            let (status, client_msg): (StatusCode, String) = match err {
                ProviderError::InvalidPath(_) => {
                    (StatusCode::BAD_REQUEST, "invalid request path".to_string())
                }
                ProviderError::InvalidRequest(msg) => (StatusCode::BAD_REQUEST, msg),
                ProviderError::MissingApiKey => (
                    StatusCode::UNAUTHORIZED,
                    "missing Gemini API key: configure it in Antigravity Companion settings (auth/gemini.json) or set GEMINI_API_KEY".to_string(),
                ),
                ProviderError::NotAuthenticated(msg) => {
                    let trimmed = msg.trim();
                    let message = if trimmed.is_empty() {
                        "provider authentication required — configure credentials in Antigravity Companion settings"
                    } else {
                        trimmed
                    };
                    (StatusCode::UNAUTHORIZED, message.to_string())
                }
                ProviderError::AuthExpired(msg) => {
                    let trimmed = msg.trim();
                    let message = if trimmed.is_empty() {
                        "provider session expired — sign in again"
                    } else {
                        trimmed
                    };
                    (StatusCode::UNAUTHORIZED, message.to_string())
                }
                ProviderError::OAuth(_) => {
                    let elapsed_ms =
                        u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    tracing::warn!(
                        provider = origin.provider().as_ref(),
                        model = %routed.target.upstream_model,
                        error_kind = "oauth",
                        elapsed_ms,
                        retried = false,
                        wake_epoch = state.wake_epoch(),
                        "upstream OAuth error"
                    );
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "upstream OAuth authentication failed".to_string(),
                    )
                }
                ProviderError::AuthStore(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credential store error".to_string(),
                ),
                ProviderError::InvalidConfig(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "provider configuration error".to_string(),
                ),
                ProviderError::Upstream(_) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream provider temporarily unavailable".to_string(),
                ),
            };
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(status, &client_msg, &err_detail);
            }
            let _ = err_detail;
            return json_error_response(status, &client_msg);
        }
    };

    let status = StatusCode::from_u16(upstream.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    if status.as_u16() == 429
        || status.is_server_error()
        || status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
    {
        let now_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map_or(0, |d| d.as_millis()),
        )
        .unwrap_or(u64::MAX);
        let retry_after_ms = parse_retry_after_ms(upstream.retry_after.as_deref(), now_ms);
        state
            .stats()
            .record_provider_error(telemetry_provider, status.as_u16(), retry_after_ms);
    }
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
            &forward_path_and_query,
        ));
        let tee = UsageTeeStream {
            inner: upstream.stream,
            extra_usage: upstream.extra_usage,
            collector,
            stats: Arc::clone(state.stats()),
            usage_sink: Arc::clone(state.usage_sink()),
            origin,
            model: canonical_model,
            conversation_id,
            project,
            started_at,
            bytes_forwarded: 0,
            finalized: false,
            errored: false,
            guard: stream_guard,
        };
        #[cfg(feature = "dev-debug")]
        {
            match debug_session {
                Some(session) => {
                    let empty = HeaderMap::new();
                    let resp_hdrs = response_builder.headers_ref().unwrap_or(&empty);
                    Body::from_stream(session.into_stream(status, resp_hdrs, tee, None))
                }
                None => Body::from_stream(tee),
            }
        }
        #[cfg(not(feature = "dev-debug"))]
        Body::from_stream(tee)
    } else {
        let tracked = TrackedStream {
            inner: upstream.stream,
            guard: stream_guard,
        };
        #[cfg(feature = "dev-debug")]
        {
            match debug_session {
                Some(session) => {
                    let empty = HeaderMap::new();
                    let resp_hdrs = response_builder.headers_ref().unwrap_or(&empty);
                    Body::from_stream(session.into_stream(status, resp_hdrs, tracked, None))
                }
                None => Body::from_stream(tracked),
            }
        }
        #[cfg(not(feature = "dev-debug"))]
        Body::from_stream(tracked)
    };

    match response_builder.body(body) {
        Ok(resp) => resp,
        Err(_) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build proxy response",
        ),
    }
}

fn parse_gemini_route_parts(path_and_query: &str) -> Option<&str> {
    let path = match path_and_query.split_once('?') {
        Some((p, _)) => p,
        None => path_and_query,
    };
    let after_prefix = path.strip_prefix(GEMINI_MODELS_PREFIX)?;
    let after_optional_models = after_prefix.strip_prefix("models/").unwrap_or(after_prefix);
    let (raw_slug, action) = after_optional_models.rsplit_once(':')?;
    if !matches!(action, "streamGenerateContent" | "generateContent") {
        return None;
    }
    Some(raw_slug)
}
