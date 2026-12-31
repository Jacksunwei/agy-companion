use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use companion_core::{
    RoutingEffort, SecretString, WakeDetector, is_placeholder_api_key, sanitize_model_display_name,
    validate_custom_endpoint_api_key, validate_custom_endpoint_id,
    validate_custom_endpoint_model_slug, validate_custom_model_id,
};
use http::header::{self, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::url::{build_custom_openai_endpoint_url, normalize_custom_openai_base_url};
use crate::ProviderError;
use crate::chat_completions::{read_bounded_body_strict, sanitize_chat_reqwest_error};
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    OUTBOUND_USER_AGENT, PRECOMMIT_CONNECT_RETRY_DELAY, RotatingHttpClient, duration_to_ms_u64,
    send_with_connect_retry,
};

/// Default request timeout for custom endpoint `/models` discovery and connection probes.
pub const DEFAULT_CUSTOM_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum response body size accepted from `GET <base_url>/models` (2 MiB).
pub const MAX_CUSTOM_DISCOVERY_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of discovered chat models returned per custom endpoint.
pub const MAX_DISCOVERED_CUSTOM_MODELS: usize = 512;

const MAX_REASONABLE_CONTEXT_WINDOW: u64 = 100_000_000;
const NON_CHAT_MODEL_TOKENS: &[&str] = &[
    "embedding",
    "embed",
    "whisper",
    "tts",
    "dall-e",
    "moderation",
    "rerank",
    "text-similarity",
    "babbage-002",
    "davinci-002",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredCustomModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<RoutingEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<RoutingEffort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomModelsDiscoveryOutcome {
    pub supported: bool,
    pub normalized_base_url: String,
    #[serde(default)]
    pub models: Vec<DiscoveredCustomModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpointTestOutcome {
    pub ok: bool,
    pub discovery_supported: bool,
    pub normalized_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub models_found: usize,
    pub message: String,
}

fn is_likely_non_chat_custom_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    NON_CHAT_MODEL_TOKENS
        .iter()
        .any(|token| lower.contains(token))
}

fn build_auth_header(api_key: Option<&SecretString>) -> Result<Option<HeaderValue>, ProviderError> {
    let Some(secret) = api_key else {
        return Ok(None);
    };
    let raw = secret.expose();
    if raw.trim().is_empty() || is_placeholder_api_key(raw) {
        return Ok(None);
    }
    let clean = validate_custom_endpoint_api_key(raw)
        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
    let mut hv = HeaderValue::from_str(&format!("Bearer {clean}")).map_err(|_| {
        ProviderError::InvalidConfig(
            "Custom OpenAI API key contains invalid header characters".to_string(),
        )
    })?;
    hv.set_sensitive(true);
    Ok(Some(hv))
}

fn build_discovery_client(
    base_url: &Url,
    timeout: Duration,
    wake_detector: Arc<WakeDetector>,
) -> Result<RotatingHttpClient, ProviderError> {
    let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
    let is_loopback = is_loopback_url(base_url);
    RotatingHttpClient::new(wake_detector, move || {
        let mut builder = reqwest::Client::builder()
            .read_timeout(timeout)
            .connect_timeout(connect_timeout)
            .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
            .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(OUTBOUND_USER_AGENT);
        if is_loopback {
            builder = builder.no_proxy();
        }
        builder.build()
    })
    .map_err(|err| {
        ProviderError::InvalidConfig(format!(
            "failed to initialize Custom OpenAI HTTP client: {}",
            crate::http_client::format_sanitized_reqwest_error(&err.without_url())
        ))
    })
}

/// Defensively parses OpenAI-compatible `/models` JSON payloads (`{ "data": [...] }`,
/// `{ "models": [...] }`, or top-level `[...]`), returning `None` when the response is
/// invalid JSON or uses an unrecognized schema.
pub(crate) fn parse_custom_models_response(
    endpoint_id: &str,
    body: &[u8],
) -> Option<Vec<DiscoveredCustomModel>> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let items = match &parsed {
        Value::Array(arr) => arr,
        Value::Object(obj) => obj
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| obj.get("models").and_then(Value::as_array))?,
        _ => return None,
    };

    let mut seen = HashSet::with_capacity(items.len().min(MAX_DISCOVERED_CUSTOM_MODELS));
    let mut out = Vec::with_capacity(items.len().min(MAX_DISCOVERED_CUSTOM_MODELS));

    for item in items {
        let (
            raw_id,
            raw_display,
            context_window,
            max_output_tokens,
            supports_images,
            effort_levels,
            default_effort,
        ) = match item {
            Value::String(s) => (s.trim(), None, None, None, None, Vec::new(), None),
            Value::Object(obj) => {
                let Some(id) = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                else {
                    continue;
                };
                let display = obj
                    .get("display_name")
                    .or_else(|| obj.get("displayName"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str);
                let ctx = obj
                    .get("context_window")
                    .or_else(|| obj.get("context_length"))
                    .or_else(|| obj.get("max_context_length"))
                    .or_else(|| obj.get("max_model_len"))
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0 && n <= MAX_REASONABLE_CONTEXT_WINDOW);
                let max_out = obj
                    .get("max_output_tokens")
                    .or_else(|| obj.get("max_completion_tokens"))
                    .or_else(|| {
                        obj.get("top_provider")
                            .and_then(Value::as_object)
                            .and_then(|tp| tp.get("max_completion_tokens"))
                    })
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0 && n <= MAX_REASONABLE_CONTEXT_WINDOW);
                let modalities_arr = obj
                    .get("input_modalities")
                    .and_then(Value::as_array)
                    .or_else(|| {
                        obj.get("architecture")
                            .and_then(Value::as_object)
                            .and_then(|arch| arch.get("input_modalities"))
                            .and_then(Value::as_array)
                    });
                let images = modalities_arr.and_then(|arr| {
                    let has_any = arr.iter().any(|v| v.as_str().is_some());
                    if !has_any {
                        None
                    } else {
                        Some(arr.iter().any(|v| {
                            v.as_str()
                                .is_some_and(|s| s.trim().eq_ignore_ascii_case("image"))
                        }))
                    }
                });
                let effort_obj = obj.get("effort").and_then(Value::as_object);
                let raw_levels = effort_obj
                    .and_then(|e| e.get("supported_levels"))
                    .and_then(Value::as_array)
                    .or_else(|| {
                        obj.get("supported_reasoning_efforts")
                            .and_then(Value::as_array)
                    });
                let mut levels = Vec::new();
                if let Some(arr) = raw_levels {
                    for entry in arr {
                        if let Some(raw_eff) = entry.as_str()
                            && let Some(parsed) = RoutingEffort::parse_ci(raw_eff.trim())
                            && !levels.contains(&parsed)
                        {
                            levels.push(parsed);
                        }
                    }
                }
                let def_eff = effort_obj
                    .and_then(|e| e.get("default_level"))
                    .and_then(Value::as_str)
                    .and_then(|s| RoutingEffort::parse_ci(s.trim()))
                    .filter(|d| !levels.is_empty() && levels.contains(d));
                (id, display, ctx, max_out, images, levels, def_eff)
            }
            _ => continue,
        };

        if raw_id.is_empty() || is_likely_non_chat_custom_model(raw_id) {
            continue;
        }
        let Ok(clean_id) = validate_custom_model_id(raw_id) else {
            continue;
        };
        if validate_custom_endpoint_model_slug(endpoint_id, &clean_id).is_err() {
            continue;
        }
        if !seen.insert(clean_id.clone()) {
            continue;
        }

        let display_name = raw_display
            .and_then(sanitize_model_display_name)
            .filter(|name| name != &clean_id);

        out.push(DiscoveredCustomModel {
            id: clean_id,
            display_name,
            context_window,
            max_output_tokens,
            supports_images,
            effort_levels,
            default_effort,
        });
        if out.len() >= MAX_DISCOVERED_CUSTOM_MODELS {
            break;
        }
    }

    Some(out)
}

/// Fetches chat-capable models from `GET {normalized_base_url}/models` using S3/C4 security
/// bounds and sanitized non-2xx diagnostics (never reflecting upstream HTTP error bodies).
pub async fn discover_custom_endpoint_models(
    endpoint_id: &str,
    raw_base_url: &str,
    api_key: Option<&SecretString>,
    timeout: Duration,
    wake_detector: Arc<WakeDetector>,
) -> Result<CustomModelsDiscoveryOutcome, ProviderError> {
    discover_custom_endpoint_models_with_retry_delay(
        endpoint_id,
        raw_base_url,
        api_key,
        timeout,
        wake_detector,
        PRECOMMIT_CONNECT_RETRY_DELAY,
    )
    .await
}

pub(crate) async fn discover_custom_endpoint_models_with_retry_delay(
    endpoint_id: &str,
    raw_base_url: &str,
    api_key: Option<&SecretString>,
    timeout: Duration,
    wake_detector: Arc<WakeDetector>,
    retry_delay: Duration,
) -> Result<CustomModelsDiscoveryOutcome, ProviderError> {
    let clean_endpoint_id = validate_custom_endpoint_id(endpoint_id)
        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
    if timeout.is_zero() {
        return Err(ProviderError::InvalidConfig(
            "timeout must be greater than 0".to_string(),
        ));
    }
    let effective_timeout = timeout.min(DEFAULT_CUSTOM_DISCOVERY_TIMEOUT);

    let (base_url, normalized_base_url, normalized_base_path) =
        normalize_custom_openai_base_url(raw_base_url)?;
    let models_url = build_custom_openai_endpoint_url(
        &base_url,
        &normalized_base_url,
        &normalized_base_path,
        "/models",
    )?;
    let auth_header = build_auth_header(api_key)?;
    let client = build_discovery_client(&base_url, effective_timeout, wake_detector)?;
    let wake_epoch = client.wake_detector().check_and_advance();

    let response = send_with_connect_retry(
        || {
            let mut builder = client
                .client()
                .get(models_url.clone())
                .timeout(effective_timeout)
                .header(header::ACCEPT, "application/json");
            if let Some(ref auth) = auth_header {
                builder = builder.header(header::AUTHORIZATION, auth.clone());
            }
            builder
        },
        "custom",
        "models",
        wake_epoch,
        retry_delay,
        effective_timeout,
    )
    .await
    .map_err(|err| sanitize_chat_reqwest_error(err.error, "Custom OpenAI"))?;

    let status = response.status();
    let code = status.as_u16();
    if !status.is_success() {
        return match code {
            401 | 403 => Err(ProviderError::AuthExpired(format!(
                "Authentication failed (HTTP {code}) — check API key"
            ))),
            404 | 405 | 501 => Ok(CustomModelsDiscoveryOutcome {
                supported: false,
                normalized_base_url,
                models: Vec::new(),
                message: Some(format!(
                    "Endpoint /models returned HTTP {code} — add models manually"
                )),
            }),
            429 => Err(ProviderError::Upstream(
                "Custom OpenAI rate limit exceeded while fetching /models (HTTP 429)".to_string(),
            )),
            _ => Err(ProviderError::Upstream(format!(
                "Custom OpenAI /models request failed with HTTP {code}"
            ))),
        };
    }

    let body = read_bounded_body_strict(
        response,
        MAX_CUSTOM_DISCOVERY_BODY_BYTES,
        "Custom OpenAI",
        "/models response",
    )
    .await?;

    match parse_custom_models_response(&clean_endpoint_id, &body) {
        Some(models) => Ok(CustomModelsDiscoveryOutcome {
            supported: true,
            normalized_base_url,
            models,
            message: None,
        }),
        None => Ok(CustomModelsDiscoveryOutcome {
            supported: false,
            normalized_base_url,
            models: Vec::new(),
            message: Some(
                "Endpoint /models response format was not recognized — add models manually"
                    .to_string(),
            ),
        }),
    }
}

/// Tests connectivity to a custom OpenAI-compatible endpoint by probing `GET /models`, with an
/// optional minimal non-streaming `POST /chat/completions` (`max_tokens: 1`) fallback when
/// `/models` returns `404`/`405`/`501` and `probe_model` is provided.
///
/// Never reflects raw upstream HTTP error bodies in `message` (C1/S2).
pub async fn test_custom_endpoint_connection(
    endpoint_id: &str,
    raw_base_url: &str,
    api_key: Option<&SecretString>,
    probe_model: Option<&str>,
    timeout: Duration,
    wake_detector: Arc<WakeDetector>,
) -> Result<CustomEndpointTestOutcome, ProviderError> {
    test_custom_endpoint_connection_with_retry_delay(
        endpoint_id,
        raw_base_url,
        api_key,
        probe_model,
        timeout,
        wake_detector,
        PRECOMMIT_CONNECT_RETRY_DELAY,
    )
    .await
}

pub(crate) async fn test_custom_endpoint_connection_with_retry_delay(
    endpoint_id: &str,
    raw_base_url: &str,
    api_key: Option<&SecretString>,
    probe_model: Option<&str>,
    timeout: Duration,
    wake_detector: Arc<WakeDetector>,
    retry_delay: Duration,
) -> Result<CustomEndpointTestOutcome, ProviderError> {
    let clean_endpoint_id = validate_custom_endpoint_id(endpoint_id)
        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
    if timeout.is_zero() {
        return Err(ProviderError::InvalidConfig(
            "timeout must be greater than 0".to_string(),
        ));
    }
    let effective_timeout = timeout.min(DEFAULT_CUSTOM_DISCOVERY_TIMEOUT);

    let clean_probe_model = match probe_model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let clean = validate_custom_model_id(raw)
                .map_err(|err| ProviderError::InvalidRequest(err.to_string()))?;
            validate_custom_endpoint_model_slug(&clean_endpoint_id, &clean)
                .map_err(|err| ProviderError::InvalidRequest(err.to_string()))?;
            Some(clean)
        }
        None => None,
    };

    let (base_url, normalized_base_url, normalized_base_path) =
        normalize_custom_openai_base_url(raw_base_url)?;
    let models_url = build_custom_openai_endpoint_url(
        &base_url,
        &normalized_base_url,
        &normalized_base_path,
        "/models",
    )?;
    let auth_header = build_auth_header(api_key)?;
    let client = build_discovery_client(&base_url, effective_timeout, wake_detector)?;

    let started = Instant::now();
    let wake_epoch = client.wake_detector().check_and_advance();
    let models_resp = match send_with_connect_retry(
        || {
            let mut builder = client
                .client()
                .get(models_url.clone())
                .timeout(effective_timeout)
                .header(header::ACCEPT, "application/json");
            if let Some(ref auth) = auth_header {
                builder = builder.header(header::AUTHORIZATION, auth.clone());
            }
            builder
        },
        "custom",
        "test-models",
        wake_epoch,
        retry_delay,
        effective_timeout,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return Ok(CustomEndpointTestOutcome {
                ok: false,
                discovery_supported: false,
                normalized_base_url,
                latency_ms: None,
                models_found: 0,
                message: sanitize_chat_reqwest_error(err.error, "Custom OpenAI").to_string(),
            });
        }
    };

    let latency_ms = duration_to_ms_u64(started.elapsed());
    let status = models_resp.status();
    let code = status.as_u16();

    if status.is_success() {
        let body = match read_bounded_body_strict(
            models_resp,
            MAX_CUSTOM_DISCOVERY_BODY_BYTES,
            "Custom OpenAI",
            "/models response",
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(err) => {
                return Ok(CustomEndpointTestOutcome {
                    ok: false,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(latency_ms),
                    models_found: 0,
                    message: err.to_string(),
                });
            }
        };
        return match parse_custom_models_response(&clean_endpoint_id, &body) {
            Some(models) => {
                let count = models.len();
                let noun = if count == 1 { "model" } else { "models" };
                Ok(CustomEndpointTestOutcome {
                    ok: true,
                    discovery_supported: true,
                    normalized_base_url,
                    latency_ms: Some(latency_ms),
                    models_found: count,
                    message: format!("Connected · {count} {noun} found"),
                })
            }
            None => Ok(CustomEndpointTestOutcome {
                ok: true,
                discovery_supported: false,
                normalized_base_url,
                latency_ms: Some(latency_ms),
                models_found: 0,
                message: "Endpoint reachable, /models format unrecognized — add models manually"
                    .to_string(),
            }),
        };
    }

    match code {
        401 | 403 => Ok(CustomEndpointTestOutcome {
            ok: false,
            discovery_supported: false,
            normalized_base_url,
            latency_ms: Some(latency_ms),
            models_found: 0,
            message: format!("Authentication failed (HTTP {code}) — check API key"),
        }),
        404 | 405 | 501 => {
            let Some(probe_model_id) = clean_probe_model else {
                return Ok(CustomEndpointTestOutcome {
                    ok: true,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(latency_ms),
                    models_found: 0,
                    message: "Endpoint reachable, /models unsupported — add models manually"
                        .to_string(),
                });
            };

            let completions_url = build_custom_openai_endpoint_url(
                &base_url,
                &normalized_base_url,
                &normalized_base_path,
                "/chat/completions",
            )?;
            let probe_body = Bytes::from(
                serde_json::to_vec(&json!({
                    "model": probe_model_id,
                    "messages": [{ "role": "user", "content": "hi" }],
                    "max_tokens": 1,
                    "stream": false,
                }))
                .map_err(|_| {
                    ProviderError::InvalidRequest("failed to serialize chat probe payload".into())
                })?,
            );

            let wake_epoch = client.wake_detector().check_and_advance();
            let probe_resp = match send_with_connect_retry(
                || {
                    let mut builder = client
                        .client()
                        .post(completions_url.clone())
                        .timeout(effective_timeout)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/json")
                        .body(probe_body.clone());
                    if let Some(ref auth) = auth_header {
                        builder = builder.header(header::AUTHORIZATION, auth.clone());
                    }
                    builder
                },
                "custom",
                "test-chat-probe",
                wake_epoch,
                retry_delay,
                effective_timeout,
            )
            .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    return Ok(CustomEndpointTestOutcome {
                        ok: false,
                        discovery_supported: false,
                        normalized_base_url,
                        latency_ms: None,
                        models_found: 0,
                        message: sanitize_chat_reqwest_error(err.error, "Custom OpenAI")
                            .to_string(),
                    });
                }
            };

            let total_latency_ms = duration_to_ms_u64(started.elapsed());
            let probe_status = probe_resp.status();
            let probe_code = probe_status.as_u16();
            if probe_status.is_success() {
                Ok(CustomEndpointTestOutcome {
                    ok: true,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(total_latency_ms),
                    models_found: 0,
                    message: "Connected · /models unsupported (chat probe succeeded)".to_string(),
                })
            } else if matches!(probe_code, 401 | 403) {
                Ok(CustomEndpointTestOutcome {
                    ok: false,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(total_latency_ms),
                    models_found: 0,
                    message: format!("Authentication failed (HTTP {probe_code}) — check API key"),
                })
            } else if probe_code == 429 {
                Ok(CustomEndpointTestOutcome {
                    ok: false,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(total_latency_ms),
                    models_found: 0,
                    message: "Rate limit exceeded during chat probe (HTTP 429)".to_string(),
                })
            } else {
                Ok(CustomEndpointTestOutcome {
                    ok: false,
                    discovery_supported: false,
                    normalized_base_url,
                    latency_ms: Some(total_latency_ms),
                    models_found: 0,
                    message: format!("Endpoint chat probe failed with HTTP {probe_code}"),
                })
            }
        }
        429 => Ok(CustomEndpointTestOutcome {
            ok: false,
            discovery_supported: false,
            normalized_base_url,
            latency_ms: Some(latency_ms),
            models_found: 0,
            message: "Custom OpenAI rate limit exceeded while probing /models (HTTP 429)"
                .to_string(),
        }),
        _ => Ok(CustomEndpointTestOutcome {
            ok: false,
            discovery_supported: false,
            normalized_base_url,
            latency_ms: Some(latency_ms),
            models_found: 0,
            message: format!("Endpoint /models failed with HTTP {code}"),
        }),
    }
}
