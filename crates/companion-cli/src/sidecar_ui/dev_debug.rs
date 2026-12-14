use axum::extract::State;
use axum::response::Response;
use companion_ui::dev_debug::SetDebugConfigArgs;
use http::{HeaderMap, StatusCode};

use super::{EmptyHttpArgs, SidecarUiState, api_error, api_ok, reject_invalid_api_request};

pub(super) async fn get_debug_config_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    match state.ui.get_debug_config_status().await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

pub(super) async fn set_debug_config_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: SetDebugConfigArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    match state.ui.set_debug_config_status(args).await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}
