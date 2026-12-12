use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::rejection::BytesRejection;
use axum::extract::{OriginalUri, Request, State};
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, header};

use crate::ProxyState;
use crate::cloudcode::{
    CloudCodeError, is_cloudcode_path, is_uncompressed_content_encoding,
    merge_available_models_with_opencode_go_and_metadata, validate_cloudcode_path,
};

use super::middleware::{
    body_read_error_response, not_found_handler, read_bounded_request_body, unwrap_bytes_body,
    validate_content_length_headers,
};
use super::tee::{TrackedStream, UsageCollector, UsageOrigin, UsageTeeStream, select_tee_mode};
use super::{MAX_PROXY_BODY_BYTES, json_error_response};

const DEFAULT_BUILTIN_MODEL: &str = "antigravity-builtin";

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

/// Dispatches a mapped built-in model to a companion provider and re-wraps the answer in a
/// CloudCode envelope. Returns `None` when the mapping cannot be applied, so the caller falls back
/// to the untouched pass-through path.
async fn mapped_builtin_response(
    state: &ProxyState,
    active: &crate::ActiveProvider,
    target: &super::cloudcode_mapping::MappingTarget,
    path_and_query: &str,
    body_bytes: &Bytes,
) -> Option<Response> {
    let inner = super::cloudcode_mapping::unwrap_cloudcode_request(body_bytes)?;

    let provider: Arc<dyn companion_providers::ProviderAdapter> = match target.provider.as_str() {
        "opencode-go" => Arc::clone(active.opencode_go_provider.as_ref()?)
            as Arc<dyn companion_providers::ProviderAdapter>,
        "ollama" => Arc::clone(active.ollama_provider.as_ref()?)
            as Arc<dyn companion_providers::ProviderAdapter>,
        "openai-codex" => Arc::clone(active.codex_provider.as_ref()?)
            as Arc<dyn companion_providers::ProviderAdapter>,
        "openrouter" => Arc::clone(active.openrouter_provider.as_ref()?)
            as Arc<dyn companion_providers::ProviderAdapter>,
        "gemini" => Arc::clone(&active.provider),
        _ => return None,
    };

    let forward_req = companion_providers::ForwardRequest {
        path_and_query: super::cloudcode_mapping::mapped_path(
            path_and_query,
            &super::cloudcode_mapping::provider_url_model(&target.provider, &target.model),
        ),
        body: Bytes::from(inner),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };

    let upstream = match provider.forward_gemini(forward_req).await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(
                provider = %target.provider,
                model = %target.model,
                error = %err,
                "builtin model mapping: provider dispatch failed"
            );
            return Some(json_error_response(
                StatusCode::BAD_GATEWAY,
                "mapped provider dispatch failed",
            ));
        }
    };

    let status = StatusCode::from_u16(upstream.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let guard = state.enter_request();
    let body = if status.is_success() {
        Body::from_stream(TrackedStream {
            inner: Box::pin(super::cloudcode_mapping::CloudCodeRewrapStream::new(
                upstream.stream,
            )) as companion_providers::ByteStream,
            guard,
        })
    } else {
        Body::from_stream(TrackedStream {
            inner: upstream.stream,
            guard,
        })
    };

    Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            if path_and_query.contains("alt=sse") {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .ok()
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
struct PickerInputs {
    gemini: Vec<String>,
    codex: Vec<String>,
    ollama: Vec<String>,
    openrouter: Vec<String>,
    opencode_go: Vec<String>,
}

impl PickerInputs {
    async fn from_active(active: &crate::ActiveProvider) -> Self {
        let gemini_ready = active.has_configured_api_key && !active.enabled_models.is_empty();
        let codex_ready = active.codex_authenticated && !active.codex_enabled_models.is_empty();
        let ollama_ready = active.ollama_authenticated && !active.ollama_enabled_models.is_empty();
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
            openrouter: pick(openrouter_ready, &active.openrouter_enabled_models),
            opencode_go,
        }
    }

    fn is_empty(&self) -> bool {
        self.gemini.is_empty()
            && self.codex.is_empty()
            && self.ollama.is_empty()
            && self.openrouter.is_empty()
            && self.opencode_go.is_empty()
    }

    fn merge_into(
        &self,
        active: &crate::ActiveProvider,
        upstream_body: &[u8],
        openrouter_metadata: &std::collections::HashMap<
            String,
            companion_core::OpenRouterModelPriceRecord,
        >,
    ) -> Result<Vec<u8>, serde_json::Error> {
        merge_available_models_with_opencode_go_and_metadata(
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
    let upstream = match active
        .cloudcode
        .forward_fetch_available_models(path_and_query, &headers, body)
        .await
    {
        Ok(resp) => resp,
        Err(CloudCodeError::InvalidPath(_)) => {
            return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
        }
        Err(CloudCodeError::InvalidConfig(_)) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "provider configuration error",
            );
        }
        Err(CloudCodeError::ResponseTooLarge) => {
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            tracing::warn!(
                provider = "antigravity",
                model = "cloudcode-metadata",
                error_kind = "response_too_large",
                elapsed_ms,
                retried = false,
                wake_epoch = state.wake_epoch(),
                "upstream cloudcode response exceeded maximum allowed size"
            );
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "upstream cloudcode response too large",
            );
        }
        Err(CloudCodeError::Upstream(_)) => {
            return json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream provider temporarily unavailable",
            );
        }
    };

    if upstream.status != StatusCode::OK {
        let mut builder = Response::builder().status(upstream.status);
        for (name, value) in &upstream.headers {
            builder = builder.header(name, value);
        }
        return builder.body(Body::from(upstream.body)).unwrap_or_else(|_| {
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build proxy response",
            )
        });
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
        return builder.body(Body::from(upstream.body)).unwrap_or_else(|_| {
            json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build proxy response",
            )
        });
    }

    let openrouter_metadata = state.snapshot_openrouter_metadata(&inputs.openrouter).await;
    let (final_body, was_merged) = match inputs.merge_into(
        &active,
        &upstream.body,
        &openrouter_metadata,
    ) {
        Ok(merged) => (Bytes::from(merged), true),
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
    builder.body(Body::from(final_body)).unwrap_or_else(|_| {
        json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build proxy response",
        )
    })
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

    // Built-in model mapping: when the operator mapped this built-in Antigravity source model to a
    // companion provider, dispatch there and re-wrap the answer in a CloudCode envelope. Unmapped
    // requests keep the byte-for-byte pass-through below unchanged.
    if should_tee_request
        && active.builtin_model_mapping_enabled
        && let Some(model) = builtin_model.as_deref()
        && let Some(target) = active
            .builtin_model_mappings
            .get(model)
            .and_then(|raw| super::cloudcode_mapping::MappingTarget::parse(raw))
    {
        tracing::info!(
            source_model = %model,
            provider = %target.provider,
            model = %target.model,
            "builtin model mapping: dispatch"
        );
        if let Some(response) =
            mapped_builtin_response(&state, &active, &target, &path_and_query, &body_bytes).await
        {
            return response;
        }
        tracing::warn!(
            source_model = %model,
            "builtin model mapping: not applicable, falling back to pass-through"
        );
    }
    let upstream = match active
        .cloudcode
        .forward_raw(method, &path_and_query, &headers, body_bytes)
        .await
    {
        Ok(resp) => resp,
        Err(CloudCodeError::InvalidPath(_)) => {
            return json_error_response(StatusCode::BAD_REQUEST, "invalid request path");
        }
        Err(CloudCodeError::InvalidConfig(_)) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "provider configuration error",
            );
        }
        Err(CloudCodeError::ResponseTooLarge) => {
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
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
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "upstream cloudcode response too large",
            );
        }
        Err(CloudCodeError::Upstream(_)) => {
            return json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream provider temporarily unavailable",
            );
        }
    };

    let mut builder = Response::builder().status(upstream.status);
    for (name, value) in &upstream.headers {
        builder = builder.header(name, value);
    }
    let stream_guard = state.enter_request();
    let should_tee_response = should_tee_request
        && upstream.status.is_success()
        && upstream.response_is_uncompressed
        && is_uncompressed_content_encoding(&upstream.headers);
    let body = if should_tee_response {
        let upstream_ct = upstream
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        let collector = UsageCollector::from_mode(select_tee_mode(upstream_ct, &path_and_query));
        Body::from_stream(UsageTeeStream {
            inner: upstream.stream,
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
        })
    } else {
        Body::from_stream(TrackedStream {
            inner: upstream.stream,
            guard: stream_guard,
        })
    };
    builder.body(body).unwrap_or_else(|_| {
        json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build proxy response",
        )
    })
}
