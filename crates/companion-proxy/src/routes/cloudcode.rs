use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::rejection::BytesRejection;
use axum::extract::{OriginalUri, Request, State};
use axum::response::Response;
use bytes::Bytes;
use companion_providers::parse_retry_after_ms;
use http::{HeaderMap, Method, StatusCode, header};

use crate::cloudcode::{
    CloudCodeError, is_cloudcode_path, is_uncompressed_content_encoding,
    merge_available_models_with_custom_endpoints, validate_cloudcode_path,
};
use crate::{ProxyState, TelemetryProvider};

use super::middleware::{
    body_read_error_response, not_found_handler, read_bounded_request_body, unwrap_bytes_body,
    validate_content_length_headers,
};
use super::tee::{TrackedStream, UsageCollector, UsageOrigin, UsageTeeStream, select_tee_mode};
use super::{MAX_PROXY_BODY_BYTES, json_error_response};

const DEFAULT_BUILTIN_MODEL: &str = "antigravity-builtin";

#[cfg(feature = "dev-debug")]
fn cloudcode_rpc_label(path_only: &str) -> String {
    path_only
        .rsplit_once(':')
        .map(|(_, rpc)| rpc)
        .filter(|rpc| !rpc.is_empty())
        .or_else(|| {
            path_only
                .rsplit('/')
                .next()
                .filter(|segment| !segment.is_empty())
        })
        .unwrap_or("cloudcode")
        .to_string()
}

fn is_builtin_generation_path(path_only: &str) -> bool {
    matches!(
        path_only,
        "/v1internal:streamGenerateContent" | "/v1internal:generateContent"
    ) || (path_only.starts_with("/v1internal/")
        && (path_only.ends_with(":streamGenerateContent")
            || path_only.ends_with(":generateContent")))
}

#[derive(serde::Deserialize)]
struct BuiltinModelProbe {
    #[serde(default)]
    model: Option<String>,
}

fn extract_builtin_model_name(path_only: &str, body_bytes: &[u8]) -> String {
    if let Some((_, after_models)) = path_only.rsplit_once("/models/") {
        let candidate = after_models
            .rsplit_once(':')
            .map_or(after_models, |(m, _)| m);
        if let Some(model) = companion_core::try_canonicalize_model_id(candidate) {
            return model;
        }
    }
    if !body_bytes.is_empty()
        && let Some(model) = serde_json::from_slice::<BuiltinModelProbe>(body_bytes)
            .ok()
            .and_then(|probe| probe.model)
            .and_then(|raw| companion_core::try_canonicalize_model_id(&raw))
    {
        return model;
    }
    DEFAULT_BUILTIN_MODEL.to_string()
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Companion models to inject into Antigravity's picker, per provider (empty when a provider
/// is not ready).
struct PickerInputs<'a> {
    gemini: Vec<String>,
    codex: Vec<String>,
    ollama: Vec<String>,
    ollama_local: Vec<String>,
    openrouter: Vec<String>,
    opencode_go: Vec<String>,
    custom_endpoints: &'a [companion_core::CustomEndpointConfig],
}

impl<'a> PickerInputs<'a> {
    async fn from_active(active: &'a crate::ActiveProvider) -> Self {
        let gemini_ready = active.has_configured_api_key && !active.enabled_models.is_empty();
        let codex_ready = active.codex_authenticated && !active.codex_enabled_models.is_empty();
        let ollama_ready = active.ollama_authenticated && !active.ollama_enabled_models.is_empty();
        let ollama_local_ready =
            active.ollama_local_enabled && !active.ollama_local_enabled_models.is_empty();
        let openrouter_ready =
            active.openrouter_authenticated && !active.openrouter_enabled_models.is_empty();
        let opencode_go = match active.opencode_go_provider.as_ref() {
            Some(provider)
                if !active.opencode_go_enabled_models.is_empty()
                    && provider.is_authenticated().await =>
            {
                provider.refresh_catalog_if_stale().await;
                // Models the live catalog no longer lists would only fail upstream.
                active
                    .opencode_go_enabled_models
                    .iter()
                    .filter(|id| companion_core::opencode_go_model_available(id))
                    .map(|id| companion_core::opencode_go_picker_model_id(id))
                    .collect()
            }
            _ => Vec::new(),
        };
        let pick = |ready: bool, models: &[String]| {
            if ready { models.to_vec() } else { Vec::new() }
        };
        Self {
            gemini: pick(gemini_ready, &active.enabled_models),
            codex: pick(codex_ready, &active.codex_enabled_models),
            ollama: pick(ollama_ready, &active.ollama_enabled_models),
            ollama_local: pick(ollama_local_ready, &active.ollama_local_enabled_models),
            openrouter: pick(openrouter_ready, &active.openrouter_enabled_models),
            opencode_go,
            custom_endpoints: &active.custom_endpoints_meta,
        }
    }

    fn is_empty(&self) -> bool {
        self.gemini.is_empty()
            && self.codex.is_empty()
            && self.ollama.is_empty()
            && self.ollama_local.is_empty()
            && self.openrouter.is_empty()
            && self.opencode_go.is_empty()
            && !self
                .custom_endpoints
                .iter()
                .any(|ep| ep.enabled && !ep.enabled_models.is_empty())
    }

    fn merge_into(
        &self,
        active: &crate::ActiveProvider,
        upstream_body: &[u8],
        openrouter_metadata: &std::collections::HashMap<
            String,
            companion_core::OpenRouterModelPriceRecord,
        >,
        ollama_local_metadata: &std::collections::HashMap<
            String,
            companion_core::LocalOllamaModelInfo,
        >,
    ) -> Result<Vec<u8>, serde_json::Error> {
        merge_available_models_with_custom_endpoints(
            upstream_body,
            &self.gemini,
            &active.default_model,
            &self.codex,
            &active.codex_default_model,
            &self.ollama,
            &active.ollama_default_model,
            &self.openrouter,
            openrouter_metadata,
            &self.opencode_go,
            &self.ollama_local,
            ollama_local_metadata,
            active.ollama_local_num_ctx,
            active.codex_compaction_window,
            self.custom_endpoints,
        )
    }
}

pub(super) async fn fetch_available_models_handler(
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
    if validate_cloudcode_path(path_and_query).is_err() {
        return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
    }

    let started_at = Instant::now();
    let active = state.active_provider().await;
    #[cfg(feature = "dev-debug")]
    let debug_session = if state.dev_debug_enabled().await {
        state.dev_debug_controller().map(|controller| {
            let path_only = path_and_query
                .split_once('?')
                .map_or(path_and_query, |(p, _)| p);
            let mut session = crate::dev_debug::DebugRequestSession::new(
                Arc::clone(controller),
                "antigravity",
                Some(cloudcode_rpc_label(path_only)),
                "POST",
                path_and_query,
                &headers,
                &body,
            );
            session.set_metadata(true);
            session
        })
    } else {
        None
    };
    #[cfg(feature = "dev-debug")]
    let forward_res = match debug_session.as_ref() {
        Some(session) => {
            companion_providers::dev_debug::ACTIVE_DEBUG_RECORDER
                .scope(
                    Arc::clone(session.recorder()),
                    active
                        .cloudcode
                        .forward_fetch_available_models(path_and_query, &headers, body),
                )
                .await
        }
        None => {
            active
                .cloudcode
                .forward_fetch_available_models(path_and_query, &headers, body)
                .await
        }
    };
    #[cfg(not(feature = "dev-debug"))]
    let forward_res = active
        .cloudcode
        .forward_fetch_available_models(path_and_query, &headers, body)
        .await;
    let upstream = match forward_res {
        Ok(resp) => resp,
        Err(err) => {
            let err_detail = err.to_string();
            let (status, client_msg) = match err {
                CloudCodeError::InvalidPath(_) => (StatusCode::BAD_REQUEST, "invalid request path"),
                CloudCodeError::InvalidConfig(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "provider configuration error",
                ),
                CloudCodeError::ResponseTooLarge => {
                    let elapsed_ms =
                        u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    tracing::warn!(
                        provider = "antigravity",
                        model = "cloudcode-metadata",
                        error_kind = "response_too_large",
                        elapsed_ms,
                        retried = false,
                        wake_epoch = state.wake_epoch(),
                        "upstream cloudcode response exceeded maximum allowed size"
                    );
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "upstream cloudcode response too large",
                    )
                }
                CloudCodeError::Upstream(_) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream provider temporarily unavailable",
                ),
            };
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(status, client_msg, &err_detail);
            }
            let _ = err_detail;
            return json_error_response(status, client_msg);
        }
    };

    if upstream.status != StatusCode::OK {
        let mut builder = Response::builder().status(upstream.status);
        for (name, value) in &upstream.headers {
            builder = builder.header(name, value);
        }
        let body_bytes = upstream.body;
        let resp = builder
            .body(Body::from(body_bytes.clone()))
            .unwrap_or_else(|_| {
                json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to build proxy response",
                )
            });
        #[cfg(feature = "dev-debug")]
        if let Some(session) = debug_session {
            session.emit_buffered_response(resp.status(), resp.headers(), &body_bytes);
        }
        return resp;
    }

    let inputs = PickerInputs::from_active(&active).await;

    let refresh_ts_ms = unix_timestamp_ms();
    if inputs.is_empty() {
        if upstream.response_is_uncompressed {
            state
                .upstream_catalog()
                .update_from_fetch_available_models(&upstream.body);
        }
        state.stats().record_catalog_refresh(refresh_ts_ms, false);
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CACHE_CONTROL, "no-store");
        for (name, value) in &upstream.headers {
            builder = builder.header(name, value);
        }
        let body_bytes = upstream.body;
        let resp = builder
            .body(Body::from(body_bytes.clone()))
            .unwrap_or_else(|_| {
                json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to build proxy response",
                )
            });
        #[cfg(feature = "dev-debug")]
        if let Some(session) = debug_session {
            session.emit_buffered_response(resp.status(), resp.headers(), &body_bytes);
        }
        return resp;
    }

    if !inputs.ollama_local.is_empty()
        && let Some(ref client) = active.ollama_local_client
    {
        let snap = state.local_ollama_catalog().snapshot();
        if !snap.fetched && snap.last_error.is_none() {
            let _ = client
                .discover_local_models(std::time::Duration::from_secs(2))
                .await;
        }
    }

    let openrouter_metadata = state.snapshot_openrouter_metadata(&inputs.openrouter).await;
    let ollama_local_metadata = state.snapshot_ollama_local_metadata(&inputs.ollama_local);
    let (final_body, was_merged) = match inputs.merge_into(
        &active,
        &upstream.body,
        &openrouter_metadata,
        &ollama_local_metadata,
    ) {
        Ok(merged) => {
            if !inputs.codex.is_empty() {
                tracing::info!(
                    codex_models = inputs.codex.len(),
                    codex_compaction_window = active
                        .codex_compaction_window
                        .unwrap_or(companion_core::DEFAULT_CODEX_COMPACTION_WINDOW),
                    codex_compaction_override = active.codex_compaction_window.is_some(),
                    "injected codex models into fetchAvailableModels"
                );
            }
            (Bytes::from(merged), true)
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to merge proxy models into fetchAvailableModels; returning upstream response untouched"
            );
            (upstream.body, false)
        }
    };
    state
        .stats()
        .record_catalog_refresh(refresh_ts_ms, was_merged);
    if upstream.response_is_uncompressed || was_merged {
        state
            .upstream_catalog()
            .update_from_fetch_available_models(&final_body);
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store");
    if was_merged {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        for (name, value) in &upstream.headers {
            if *name != header::CONTENT_TYPE && *name != header::CONTENT_ENCODING {
                builder = builder.header(name, value);
            }
        }
    } else {
        for (name, value) in &upstream.headers {
            builder = builder.header(name, value);
        }
    }
    let body_bytes = final_body;
    let resp = builder
        .body(Body::from(body_bytes.clone()))
        .unwrap_or_else(|_| {
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build proxy response",
            )
        });
    #[cfg(feature = "dev-debug")]
    if let Some(session) = debug_session {
        session.emit_buffered_response(resp.status(), resp.headers(), &body_bytes);
    }
    resp
}

pub(super) async fn cloudcode_or_not_found_handler(
    State(state): State<ProxyState>,
    req: Request,
) -> Response {
    let uri = req.uri().clone();
    if !is_cloudcode_path(uri.path()) {
        return not_found_handler().await;
    }

    let method = req.method().clone();
    if method != Method::GET && method != Method::POST {
        return json_error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path())
        .to_string();
    if validate_cloudcode_path(&path_and_query).is_err() {
        return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
    }

    let headers = req.headers().clone();
    if method == Method::POST
        && let Err((status, message)) = validate_content_length_headers(&headers)
    {
        return json_error_response(status, message);
    }

    let body_bytes = if method == Method::POST {
        match read_bounded_request_body(req.into_body(), MAX_PROXY_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(err) => return body_read_error_response(err),
        }
    } else {
        Bytes::new()
    };

    let path_only = path_and_query
        .split_once('?')
        .map_or(path_and_query.as_str(), |(p, _)| p);
    let should_tee_request = method == Method::POST && is_builtin_generation_path(path_only);
    let builtin_model =
        should_tee_request.then(|| extract_builtin_model_name(path_only, &body_bytes));
    let session_ctx = if should_tee_request {
        crate::session::extract_request_session_context(&body_bytes)
    } else {
        Default::default()
    };
    let conversation_id = session_ctx.conversation_id;
    let project = session_ctx.project;
    let started_at = Instant::now();

    let active = state.active_provider().await;

    #[cfg(feature = "dev-debug")]
    let debug_session = if state.dev_debug_enabled().await {
        state.dev_debug_controller().map(|controller| {
            let model_label = if should_tee_request {
                builtin_model.clone()
            } else {
                Some(cloudcode_rpc_label(path_only))
            };
            let mut session = crate::dev_debug::DebugRequestSession::new(
                Arc::clone(controller),
                "antigravity",
                model_label,
                method.as_str(),
                &path_and_query,
                &headers,
                &body_bytes,
            );
            if !should_tee_request {
                session.set_metadata(true);
            }
            session.set_conversation_id(conversation_id.clone());
            session
        })
    } else {
        None
    };

    let body_bytes = if should_tee_request {
        crate::routes::thought_sig::sanitize_cloudcode_agyc_thought_signatures(&body_bytes)
            .unwrap_or(body_bytes)
    } else {
        body_bytes
    };

    #[cfg(feature = "dev-debug")]
    let forward_res = match debug_session.as_ref() {
        Some(session) => {
            companion_providers::dev_debug::ACTIVE_DEBUG_RECORDER
                .scope(
                    Arc::clone(session.recorder()),
                    active
                        .cloudcode
                        .forward_raw(method, &path_and_query, &headers, body_bytes),
                )
                .await
        }
        None => {
            active
                .cloudcode
                .forward_raw(method, &path_and_query, &headers, body_bytes)
                .await
        }
    };
    #[cfg(not(feature = "dev-debug"))]
    let forward_res = active
        .cloudcode
        .forward_raw(method, &path_and_query, &headers, body_bytes)
        .await;

    #[cfg_attr(not(feature = "dev-debug"), allow(unused_mut))]
    let mut upstream = match forward_res {
        Ok(resp) => resp,
        Err(err) => {
            if should_tee_request && matches!(err, CloudCodeError::Upstream(_)) {
                state
                    .stats()
                    .record_provider_error(TelemetryProvider::Antigravity, 503, None);
            }
            let err_detail = err.to_string();
            let (status, client_msg) = match err {
                CloudCodeError::InvalidPath(_) => (StatusCode::BAD_REQUEST, "invalid request path"),
                CloudCodeError::InvalidConfig(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "provider configuration error",
                ),
                CloudCodeError::ResponseTooLarge => {
                    let elapsed_ms =
                        u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let model_label = builtin_model.as_deref().unwrap_or("cloudcode-metadata");
                    tracing::warn!(
                        provider = "antigravity",
                        model = %model_label,
                        error_kind = "response_too_large",
                        elapsed_ms,
                        retried = false,
                        wake_epoch = state.wake_epoch(),
                        "upstream cloudcode response exceeded maximum allowed size"
                    );
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "upstream cloudcode response too large",
                    )
                }
                CloudCodeError::Upstream(_) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream provider temporarily unavailable",
                ),
            };
            #[cfg(feature = "dev-debug")]
            if let Some(session) = debug_session {
                session.emit_early_json_error(status, client_msg, &err_detail);
            }
            let _ = err_detail;
            return json_error_response(status, client_msg);
        }
    };

    if should_tee_request
        && (upstream.status.as_u16() == 429
            || upstream.status.is_server_error()
            || upstream.status == StatusCode::UNAUTHORIZED
            || upstream.status == StatusCode::FORBIDDEN)
    {
        let retry_after_ms = parse_retry_after_ms(
            upstream
                .headers
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            unix_timestamp_ms(),
        );
        state.stats().record_provider_error(
            TelemetryProvider::Antigravity,
            upstream.status.as_u16(),
            retry_after_ms,
        );
    }

    let mut builder = Response::builder().status(upstream.status);
    for (name, value) in &upstream.headers {
        builder = builder.header(name, value);
    }
    let stream_guard = state.enter_request();
    let upstream_uncompressed =
        upstream.response_is_uncompressed && is_uncompressed_content_encoding(&upstream.headers);

    #[cfg(feature = "dev-debug")]
    if let Some(ref session) = debug_session {
        let client_records_buffered_response = matches!(
            path_only,
            "/v1internal:loadCodeAssist" | "/v1internal:listExperiments"
        );
        if !client_records_buffered_response {
            if upstream_uncompressed {
                upstream.stream = companion_providers::dev_debug::tee_upstream_stream_with_recorder(
                    Arc::clone(session.recorder()),
                    upstream.status.as_u16(),
                    &upstream.headers,
                    upstream.stream,
                );
            } else {
                session.recorder().record_omitted_response(
                    upstream.status.as_u16(),
                    companion_providers::dev_debug::header_map_pairs(&upstream.headers),
                    "compressed upstream response",
                    0,
                );
            }
        }
    }

    let should_tee_response =
        should_tee_request && upstream.status.is_success() && upstream_uncompressed;
    let body = if should_tee_response {
        let upstream_ct = upstream
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        let collector = UsageCollector::from_mode(select_tee_mode(upstream_ct, &path_and_query));
        let tee = UsageTeeStream {
            inner: upstream.stream,
            extra_usage: None,
            collector,
            stats: Arc::clone(state.stats()),
            usage_sink: Arc::clone(state.usage_sink()),
            origin: UsageOrigin::AntigravityBuiltin,
            model: builtin_model.unwrap_or_else(|| DEFAULT_BUILTIN_MODEL.to_string()),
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
                Some(session) => Body::from_stream(session.into_stream(
                    upstream.status,
                    &upstream.headers,
                    tee,
                    None,
                )),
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
                    let compressed_reason =
                        (!upstream_uncompressed).then_some("compressed upstream response");
                    Body::from_stream(session.into_stream(
                        upstream.status,
                        &upstream.headers,
                        tracked,
                        compressed_reason,
                    ))
                }
                None => Body::from_stream(tracked),
            }
        }
        #[cfg(not(feature = "dev-debug"))]
        Body::from_stream(tracked)
    };
    builder.body(body).unwrap_or_else(|_| {
        json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build proxy response",
        )
    })
}
