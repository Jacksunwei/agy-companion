mod collect;
mod status;
#[cfg(test)]
mod tests;
mod types;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use companion_core::{LsEndpoint, LsHost, is_printable_ascii_with_space};
use http::StatusCode;
use http::header::{self, HeaderMap, HeaderValue};

use crate::ProxyState;
use crate::routes::json_error_response;

use status::execute_provider_status;

pub use crate::activity::TelemetryProvider;
pub use crate::stats::ProviderErrorSnapshot;
pub use status::{
    build_codex_status, build_gemini_status, build_ollama_local_status, build_ollama_status,
    build_opencode_go_status, build_openrouter_status,
};
pub use types::{
    AntigravityGroupStatus, AntigravityQuotaBucket, AntigravityQuotaGroup,
    AntigravitySubscriptionState, CodexQuotaLoader, MAX_MCP_TOOL_PAYLOAD_BYTES, OllamaQuotaLoader,
    OpenRouterKeyStatusLoader, ProviderStatusArgs, ProviderStatusEntry, ProviderStatusOutput,
    RedactedAntigravitySubscription, SidecarLsSnapshot, SidecarSnapshotFetcher,
};

/// Maximum response body accepted from the local bridge (`64 KiB`).
pub const MAX_BRIDGE_BODY_BYTES: usize = 64 * 1024;
/// Request header forwarded by `agy-companion mcp` carrying validated loopback `ANTIGRAVITY_LS_ADDRESS`.
pub const HEADER_CLIENT_LS_ADDRESS: &str = "x-agyc-client-ls-address";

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

fn parse_provider_status_query(query: Option<&str>) -> Result<ProviderStatusArgs, &'static str> {
    let Some(raw) = query else {
        return Ok(ProviderStatusArgs::default());
    };
    if raw.is_empty() {
        return Ok(ProviderStatusArgs::default());
    }

    let mut include_unconfigured: Option<bool> = None;
    for segment in raw.split('&') {
        if segment.is_empty() {
            return Err("invalid query parameter");
        }
        let Some((key, val)) = segment.split_once('=') else {
            return Err("invalid query parameter");
        };
        if key != "include_unconfigured" {
            return Err("unsupported query parameter");
        }
        if include_unconfigured.is_some() {
            return Err("duplicate query parameter");
        }
        let parsed = match val {
            "true" => true,
            "false" => false,
            _ => return Err("invalid include_unconfigured value"),
        };
        include_unconfigured = Some(parsed);
    }

    Ok(ProviderStatusArgs {
        include_unconfigured: include_unconfigured.unwrap_or(false),
    })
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

pub(crate) async fn bridge_provider_status_handler(
    State(state): State<ProxyState>,
    req: Request,
) -> Response {
    if !verify_bearer_token(req.headers(), state.mcp_bridge_token()) {
        return json_error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    let args = match parse_provider_status_query(req.uri().query()) {
        Ok(args) => args,
        Err(msg) => return json_error_response(StatusCode::BAD_REQUEST, msg),
    };

    let client_ls_address = parse_client_ls_address(req.headers());
    let out = execute_provider_status(&state, client_ls_address.as_deref(), args).await;
    let Ok(body) = serde_json::to_string(&out) else {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to serialize provider status",
        );
    };
    if body.len() > MAX_MCP_TOOL_PAYLOAD_BYTES {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "provider status payload exceeds maximum size",
        );
    }

    let mut resp = Response::new(Body::from(body));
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
    resp
}
