#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use companion_core::is_printable_ascii_with_space;
use companion_core::token::constant_time_eq;
use companion_providers::probe_client::{
    PROXY_CONTROL_TOKEN_HEADER, PrepareHandoffResponse, WatchPidRequest, WatchPidResponse,
    WatchPidsResponse,
};
use http::StatusCode;
use http::header::{self, HeaderMap, HeaderValue};
use serde::Deserialize;

use crate::ProxyState;
use crate::watch::{
    RegisterError, WatchEntry, now_unix_ms, validate_start_token, validate_watch_pid,
};

use super::json_error_response;
use super::middleware::{body_read_error_response, read_bounded_request_body};

pub(super) const MAX_INTERNAL_BODY_BYTES: usize = 4096;
const HANDOFF_IN_FLIGHT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyHandoffRequest {}

enum WatchPidOpError {
    Gone,
    StartTokenConflict,
    Register(RegisterError),
}

fn verify_control_token(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected.filter(|t| !t.is_empty()) else {
        return false;
    };
    let mut iter = headers.get_all(PROXY_CONTROL_TOKEN_HEADER).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(provided) = first.to_str() else {
        return false;
    };
    if provided.is_empty() {
        return false;
    }
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

fn require_json_content_type(headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
    let mut iter = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(first) = iter.next() else {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        ));
    };
    if iter.next().is_some() {
        return Err((StatusCode::BAD_REQUEST, "duplicate Content-Type header"));
    }
    let raw_bytes = first.as_bytes();
    if !is_printable_ascii_with_space(raw_bytes) {
        return Err((StatusCode::BAD_REQUEST, "invalid Content-Type header"));
    }
    let Ok(raw) = std::str::from_utf8(raw_bytes) else {
        return Err((StatusCode::BAD_REQUEST, "invalid Content-Type header"));
    };
    let is_json = raw
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        ));
    }
    Ok(())
}

fn handoff_in_progress_response() -> Response {
    let payload = serde_json::json!({
        "ok": false,
        "error": "handoff_in_progress",
    });
    let mut resp = Response::new(Body::from(payload.to_string()));
    *resp.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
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
    resp
}

pub(super) async fn watch_pid_handler(State(state): State<ProxyState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    if !verify_control_token(&parts.headers, state.control_token()) {
        return json_error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if let Err((status, msg)) = require_json_content_type(&parts.headers) {
        return json_error_response(status, msg);
    }

    let body_bytes = match read_bounded_request_body(body, MAX_INTERNAL_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => return body_read_error_response(err),
    };
    let parsed: WatchPidRequest = match serde_json::from_slice(&body_bytes) {
        Ok(req) => req,
        Err(_) => return json_error_response(StatusCode::BAD_REQUEST, "invalid JSON payload"),
    };

    if let Err(msg) = validate_watch_pid(parsed.pid) {
        return json_error_response(StatusCode::BAD_REQUEST, msg);
    }
    if let Some(ref tok) = parsed.start_token
        && let Err(msg) = validate_start_token(tok)
    {
        return json_error_response(StatusCode::BAD_REQUEST, msg);
    }

    let _reg_guard = state.watch_registry().begin_registration();
    if state.watch_registry().is_handoff_frozen() || state.watch_registry().is_shutting_down() {
        return handoff_in_progress_response();
    }

    let Some(checker) = state.liveness_checker().cloned() else {
        return json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "process liveness checker unavailable",
        );
    };

    let registry = Arc::clone(state.watch_registry());
    let pid = parsed.pid;
    let client_kind = parsed.kind.unwrap_or_default();
    let client_start_token = parsed.start_token;

    let outcome = tokio::task::spawn_blocking(move || {
        let Some(identity) = checker.snapshot(pid) else {
            return Err(WatchPidOpError::Gone);
        };
        if let Some(ref expected_client_tok) = client_start_token
            && identity.start_token.as_deref() != Some(expected_client_tok.as_str())
        {
            return Err(WatchPidOpError::StartTokenConflict);
        }
        let entry = WatchEntry {
            pid,
            start_token: identity.start_token,
            kind: client_kind,
            registered_at_ms: now_unix_ms(),
        };
        registry
            .register_or_prune(entry, checker.as_ref())
            .map_err(WatchPidOpError::Register)
    })
    .await;

    match outcome {
        Ok(Ok(watched_count)) => Json(WatchPidResponse {
            ok: true,
            pid,
            watched_count,
            proxy_version: state.health_version().to_string(),
            port: state.bound_port(),
        })
        .into_response(),
        Ok(Err(WatchPidOpError::Gone)) => {
            json_error_response(StatusCode::GONE, "watched process is not alive")
        }
        Ok(Err(WatchPidOpError::StartTokenConflict)) => {
            json_error_response(StatusCode::CONFLICT, "process start_token mismatch")
        }
        Ok(Err(WatchPidOpError::Register(
            RegisterError::HandoffFrozen | RegisterError::ShuttingDown,
        ))) => handoff_in_progress_response(),
        Ok(Err(WatchPidOpError::Register(RegisterError::RegistryFull))) => json_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "watched pid registry capacity reached",
        ),
        Err(_) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to verify watched process",
        ),
    }
}

pub(super) async fn list_watch_pids_handler(
    State(state): State<ProxyState>,
    headers: HeaderMap,
) -> Response {
    if !verify_control_token(&headers, state.control_token()) {
        return json_error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    if let Some(checker) = state.liveness_checker().cloned() {
        let registry = Arc::clone(state.watch_registry());
        let _ = tokio::task::spawn_blocking(move || registry.prune_dead(checker.as_ref())).await;
    }

    let snap = state.watch_registry().snapshot();
    Json(WatchPidsResponse {
        ok: true,
        proxy_version: state.health_version().to_string(),
        port: state.bound_port(),
        ever_watched: snap.ever_watched,
        entries: snap.entries,
    })
    .into_response()
}

pub(super) async fn prepare_handoff_handler(
    State(state): State<ProxyState>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    if !verify_control_token(&parts.headers, state.control_token()) {
        return json_error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if let Err((status, msg)) = require_json_content_type(&parts.headers) {
        return json_error_response(status, msg);
    }

    let body_bytes = match read_bounded_request_body(body, MAX_INTERNAL_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => return body_read_error_response(err),
    };
    if !body_bytes.is_empty() && serde_json::from_slice::<EmptyHandoffRequest>(&body_bytes).is_err()
    {
        return json_error_response(StatusCode::BAD_REQUEST, "invalid JSON payload");
    }

    state.watch_registry().freeze_for_handoff();
    let _ = state
        .watch_registry()
        .wait_for_in_flight_registrations(HANDOFF_IN_FLIGHT_DRAIN_TIMEOUT)
        .await;

    if let Some(checker) = state.liveness_checker().cloned() {
        let registry = Arc::clone(state.watch_registry());
        let _ = tokio::task::spawn_blocking(move || registry.prune_dead(checker.as_ref())).await;
    }

    let snap = state.watch_registry().snapshot();
    let stats = state.stats().snapshot();
    Json(PrepareHandoffResponse {
        ok: true,
        proxy_version: state.health_version().to_string(),
        port: state.bound_port(),
        ever_watched: snap.ever_watched,
        entries: snap.entries,
        last_catalog_refresh_at_ms: stats.cloudcode.last_catalog_refresh_at_ms,
        last_catalog_included_proxy_models: stats.cloudcode.last_catalog_included_proxy_models,
    })
    .into_response()
}
