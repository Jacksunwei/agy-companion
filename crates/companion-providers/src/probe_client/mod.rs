#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use companion_core::protocol::{HealthResponse, StatsSnapshot, sanitize_health_token};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::http_client::OUTBOUND_USER_AGENT;

pub const MAX_PROBE_BODY_BYTES: usize = 64 * 1024;
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
pub const PROXY_CONTROL_TOKEN_HEADER: &str = "x-proxy-control-token";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchClientKind {
    #[default]
    Desktop,
    Cli,
    CliHub,
    CliServer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedProcessIdentity {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchEntry {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_token: Option<String>,
    pub kind: WatchClientKind,
    pub registered_at_ms: i64,
}

impl WatchEntry {
    pub fn identity(&self) -> WatchedProcessIdentity {
        WatchedProcessIdentity {
            pid: self.pid,
            start_token: self.start_token.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchPidRequest {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WatchClientKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchPidResponse {
    pub ok: bool,
    pub pid: u32,
    pub watched_count: usize,
    pub proxy_version: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchPidsResponse {
    pub ok: bool,
    pub proxy_version: String,
    pub port: u16,
    pub ever_watched: bool,
    #[serde(default)]
    pub entries: Vec<WatchEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareHandoffResponse {
    pub ok: bool,
    pub proxy_version: String,
    pub port: u16,
    pub ever_watched: bool,
    #[serde(default)]
    pub entries: Vec<WatchEntry>,
    #[serde(default)]
    pub last_catalog_refresh_at_ms: Option<u64>,
    #[serde(default)]
    pub last_catalog_included_proxy_models: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProbeError {
    #[error("failed to build loopback HTTP probe client")]
    ClientBuild,
    #[error("proxy {endpoint} request timed out")]
    Timeout { endpoint: &'static str },
    #[error("proxy {endpoint} unreachable (connection failed)")]
    Connect { endpoint: &'static str },
    #[error("proxy {endpoint} redirect rejected")]
    Redirect { endpoint: &'static str },
    #[error("proxy {endpoint} request failed")]
    Transport { endpoint: &'static str },
    #[error("proxy {endpoint} returned HTTP {status}")]
    UnexpectedStatus { endpoint: &'static str, status: u16 },
    #[error("proxy {endpoint} response exceeded {max_bytes}-byte size limit")]
    BodyTooLarge {
        endpoint: &'static str,
        max_bytes: usize,
    },
    #[error("proxy {endpoint} returned invalid JSON")]
    InvalidJson { endpoint: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthEvaluation {
    pub status_ok: bool,
    pub version_skew: bool,
    pub protocol_skew: bool,
    pub health_message: String,
    pub version_message: String,
}

pub fn evaluate_health(
    health: &HealthResponse,
    expected_version: &str,
    expected_protocol: u32,
) -> HealthEvaluation {
    let status_ok = health.status == "ok";
    let version_skew = health.version != expected_version;
    let protocol_skew = health.protocol_version != expected_protocol;

    let safe_status = sanitize_health_token(&health.status);
    let safe_version = sanitize_health_token(&health.version);

    let health_message = if status_ok {
        format!(
            "proxy /health responded ok (version {safe_version}, protocol {})",
            health.protocol_version
        )
    } else {
        format!("proxy /health reported non-ok status '{safe_status}'")
    };

    let version_message = match (version_skew, protocol_skew) {
        (false, false) => format!(
            "binary v{expected_version} matches proxy v{safe_version} (protocol v{expected_protocol})"
        ),
        (true, true) => format!(
            "version skew and protocol skew: binary v{expected_version} (protocol v{expected_protocol}) vs proxy v{safe_version} (protocol v{})",
            health.protocol_version
        ),
        (true, false) => {
            format!("version skew: binary v{expected_version} vs proxy v{safe_version}")
        }
        (false, true) => format!(
            "protocol skew: expected protocol v{expected_protocol} vs proxy protocol v{}",
            health.protocol_version
        ),
    };

    HealthEvaluation {
        status_ok,
        version_skew,
        protocol_skew,
        health_message,
        version_message,
    }
}

#[derive(Clone)]
pub struct LoopbackProxyClient {
    client: reqwest::Client,
    default_timeout: Duration,
}

impl fmt::Debug for LoopbackProxyClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopbackProxyClient")
            .field("default_timeout", &self.default_timeout)
            .finish_non_exhaustive()
    }
}

impl LoopbackProxyClient {
    pub fn new(default_timeout: Duration, connect_timeout: Duration) -> Result<Self, ProbeError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(default_timeout)
            .connect_timeout(connect_timeout)
            .user_agent(OUTBOUND_USER_AGENT)
            .build()
            .map_err(|_| ProbeError::ClientBuild)?;

        Ok(Self {
            client,
            default_timeout,
        })
    }

    pub fn with_default_timeouts() -> Result<Self, ProbeError> {
        Self::new(DEFAULT_PROBE_TIMEOUT, DEFAULT_PROBE_TIMEOUT)
    }

    async fn read_bounded_json_path<T: DeserializeOwned>(
        &self,
        port: u16,
        endpoint: &'static str,
        path_and_query: &str,
        timeout_override: Option<Duration>,
    ) -> Result<T, ProbeError> {
        self.send_bounded_json(
            reqwest::Method::GET,
            port,
            endpoint,
            path_and_query,
            None,
            None,
            timeout_override,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_bounded_json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        port: u16,
        endpoint: &'static str,
        path_and_query: &str,
        control_token: Option<&str>,
        json_body: Option<Vec<u8>>,
        timeout_override: Option<Duration>,
    ) -> Result<T, ProbeError> {
        let effective_timeout = timeout_override.unwrap_or(self.default_timeout);
        if effective_timeout.is_zero() {
            return Err(ProbeError::Timeout { endpoint });
        }

        let url = format!("http://127.0.0.1:{port}{path_and_query}");
        let mut req = self.client.request(method, &url);
        if let Some(timeout) = timeout_override {
            req = req.timeout(timeout);
        }
        if let Some(token) = control_token {
            let header_val = reqwest::header::HeaderValue::from_str(token)
                .map_err(|_| ProbeError::Transport { endpoint })?;
            req = req.header(PROXY_CONTROL_TOKEN_HEADER, header_val);
        }
        if let Some(body_bytes) = json_body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body_bytes);
        }

        let mut resp = req
            .send()
            .await
            .map_err(|err| sanitize_transport_error(endpoint, &err))?;

        if resp.status() != reqwest::StatusCode::OK {
            return Err(ProbeError::UnexpectedStatus {
                endpoint,
                status: resp.status().as_u16(),
            });
        }

        if resp
            .content_length()
            .is_some_and(|len| len > MAX_PROBE_BODY_BYTES as u64)
        {
            return Err(ProbeError::BodyTooLarge {
                endpoint,
                max_bytes: MAX_PROBE_BODY_BYTES,
            });
        }

        let mut body = Vec::new();
        let mut total_bytes: usize = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| sanitize_transport_error(endpoint, &err))?
        {
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > MAX_PROBE_BODY_BYTES {
                return Err(ProbeError::BodyTooLarge {
                    endpoint,
                    max_bytes: MAX_PROBE_BODY_BYTES,
                });
            }
            body.extend_from_slice(&chunk);
        }

        serde_json::from_slice::<T>(&body).map_err(|_| ProbeError::InvalidJson { endpoint })
    }

    pub async fn probe_health(
        &self,
        port: u16,
        timeout_override: Option<Duration>,
    ) -> Result<HealthResponse, ProbeError> {
        self.read_bounded_json_path(port, "/health", "/health", timeout_override)
            .await
    }

    pub async fn probe_healthy_companion(
        &self,
        port: u16,
        timeout_override: Option<Duration>,
    ) -> Option<HealthResponse> {
        let health = self.probe_health(port, timeout_override).await.ok()?;
        if health.status == "ok" && health.protocol_version > 0 {
            Some(health)
        } else {
            None
        }
    }

    pub async fn probe_stats(
        &self,
        port: u16,
        timeout_override: Option<Duration>,
    ) -> Result<StatsSnapshot, ProbeError> {
        self.probe_stats_for_session(port, None, timeout_override)
            .await
    }

    pub async fn probe_stats_for_session(
        &self,
        port: u16,
        conversation_id: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<StatsSnapshot, ProbeError> {
        self.probe_stats_with_scope(port, conversation_id, None, timeout_override)
            .await
    }

    pub async fn probe_stats_with_scope(
        &self,
        port: u16,
        conversation_id: Option<&str>,
        scope: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<StatsSnapshot, ProbeError> {
        let safe_conv = conversation_id.map(str::trim).filter(|id| {
            (6..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
        let safe_scope = scope.map(str::trim).filter(|s| *s == "active");
        let path_and_query = match (safe_conv, safe_scope) {
            (Some(id), _) => format!("/api/stats?conversation_id={id}"),
            (None, Some(scope)) => format!("/api/stats?scope={scope}"),
            (None, None) => "/api/stats".to_string(),
        };
        self.read_bounded_json_path(port, "/api/stats", &path_and_query, timeout_override)
            .await
    }

    pub async fn watch_pid(
        &self,
        port: u16,
        control_token: &str,
        request: &WatchPidRequest,
        timeout_override: Option<Duration>,
    ) -> Result<WatchPidResponse, ProbeError> {
        let body = serde_json::to_vec(request).map_err(|_| ProbeError::InvalidJson {
            endpoint: "/_internal/watch-pid",
        })?;
        self.send_bounded_json(
            reqwest::Method::POST,
            port,
            "/_internal/watch-pid",
            "/_internal/watch-pid",
            Some(control_token),
            Some(body),
            timeout_override,
        )
        .await
    }

    pub async fn list_watch_pids(
        &self,
        port: u16,
        control_token: &str,
        timeout_override: Option<Duration>,
    ) -> Result<WatchPidsResponse, ProbeError> {
        self.send_bounded_json(
            reqwest::Method::GET,
            port,
            "/_internal/watch-pids",
            "/_internal/watch-pids",
            Some(control_token),
            None,
            timeout_override,
        )
        .await
    }

    pub async fn prepare_handoff(
        &self,
        port: u16,
        control_token: &str,
        timeout_override: Option<Duration>,
    ) -> Result<PrepareHandoffResponse, ProbeError> {
        self.send_bounded_json(
            reqwest::Method::POST,
            port,
            "/_internal/prepare-handoff",
            "/_internal/prepare-handoff",
            Some(control_token),
            Some(b"{}".to_vec()),
            timeout_override,
        )
        .await
    }
}

fn sanitize_transport_error(endpoint: &'static str, err: &reqwest::Error) -> ProbeError {
    if err.is_timeout() {
        ProbeError::Timeout { endpoint }
    } else if err.is_connect() {
        ProbeError::Connect { endpoint }
    } else if err.is_redirect() {
        ProbeError::Redirect { endpoint }
    } else {
        ProbeError::Transport { endpoint }
    }
}
