use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use companion_core::{
    AuthStore, MemoryAuthStore, OpenRouterConfig, OpenRouterCredentials,
    OpenRouterModelPriceRecord, PROXY_PLACEHOLDER_API_KEY, SecretString, openrouter_to_proxy_slug,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::chat_completions::{ObservedCallCost, UsageCostObserver};
use crate::{
    ForwardRequest, ProviderAdapter, ProviderError, spawn_instant_connect_fail_https_server,
};

#[derive(Default)]
struct RecordingPriceObserver {
    batches: Mutex<Vec<Vec<OpenRouterModelPriceRecord>>>,
}

impl OpenRouterCatalogPriceObserver for RecordingPriceObserver {
    fn on_catalog_prices(&self, prices: Vec<OpenRouterModelPriceRecord>) {
        self.batches.lock().unwrap().push(prices);
    }
}

#[derive(Default)]
struct RecordingCostObserver {
    calls: Mutex<Vec<ObservedCallCost>>,
}

impl UsageCostObserver for RecordingCostObserver {
    fn on_call_usage(&self, observed: ObservedCallCost) {
        self.calls.lock().unwrap().push(observed);
    }
}

#[test]
fn parse_non_negative_usd_rate_treats_negative_and_non_finite_as_none() {
    assert_eq!(
        parse_non_negative_usd_rate(Some(&json!("0.000003"))),
        Some(0.000003)
    );
    assert_eq!(parse_non_negative_usd_rate(Some(&json!("0"))), Some(0.0));
    assert_eq!(
        parse_non_negative_usd_rate(Some(&json!(0.0015))),
        Some(0.0015)
    );
    // OpenRouter uses "-1" for dynamic/auto-router pricing: MUST be None, never 0.0.
    assert_eq!(parse_non_negative_usd_rate(Some(&json!("-1"))), None);
    assert_eq!(parse_non_negative_usd_rate(Some(&json!(-1.0))), None);
    assert_eq!(parse_non_negative_usd_rate(Some(&json!("NaN"))), None);
    assert_eq!(parse_non_negative_usd_rate(Some(&json!("inf"))), None);
    assert_eq!(parse_non_negative_usd_rate(Some(&json!("-inf"))), None);
    assert_eq!(parse_non_negative_usd_rate(Some(&json!(""))), None);
    assert_eq!(parse_non_negative_usd_rate(None), None);
}

#[test]
fn parse_openrouter_models_handles_dynamic_pricing_capabilities_and_skips_malformed() {
    let body = serde_json::to_vec(&json!({
        "data": [
            {
                "id": "anthropic/claude-sonnet-4.6",
                "name": "Anthropic: Claude Sonnet 4.6",
                "context_length": 200000,
                "top_provider": { "max_completion_tokens": 32768 },
                "pricing": {
                    "prompt": "0.000003",
                    "completion": "0.000015",
                    "input_cache_read": "0.0000003",
                    "input_cache_write": "0.00000375",
                    "request": "0",
                    "image": "0.0048"
                },
                "supported_parameters": ["tools", "reasoning", "structured_outputs"],
                "architecture": { "input_modalities": ["text", "image"] }
            },
            {
                "id": "openrouter/auto",
                "name": "Auto Router",
                "context_length": 128000,
                "pricing": {
                    "prompt": "-1",
                    "completion": "-1"
                },
                "supported_parameters": ["tools"]
            },
            {
                "id": "not-a-valid-slug-without-slash",
                "name": "Should be skipped"
            },
            {
                "id": "anthropic/claude-sonnet-4.6",
                "name": "Duplicate should be skipped"
            }
        ]
    }))
    .unwrap();

    let models = parse_openrouter_models_response(&body).unwrap();
    assert_eq!(models.len(), 2);

    let claude = &models[0];
    assert_eq!(claude.id, "anthropic/claude-sonnet-4.6");
    assert_eq!(claude.context_length, Some(200_000));
    assert_eq!(claude.max_output_tokens, Some(32_768));
    assert_eq!(claude.pricing.prompt, Some(0.000003));
    assert_eq!(claude.pricing.completion, Some(0.000015));
    assert_eq!(claude.pricing.input_cache_read, Some(0.0000003));
    assert_eq!(claude.pricing.input_cache_write, Some(0.00000375));
    assert!(claude.supports_reasoning);
    assert!(claude.supports_vision);
    assert!(claude.supports_tools);
    assert!(claude.supports_structured_outputs);

    let auto = &models[1];
    assert_eq!(auto.id, "openrouter/auto");
    assert_eq!(auto.pricing.prompt, None);
    assert_eq!(auto.pricing.completion, None);
    assert!(!auto.supports_reasoning);
    assert!(!auto.supports_vision);
    assert!(auto.supports_tools);

    let filtered = filter_openrouter_models(&models, Some("SONNET"));
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "anthropic/claude-sonnet-4.6");
}

#[test]
fn parse_openrouter_key_info_sanitizes_floats_and_converts_to_status_record() {
    let body = serde_json::to_vec(&json!({
        "data": {
            "label": "sk-or-v1-abc...xyz",
            "limit": 50.0,
            "limit_remaining": 31.4,
            "limit_reset": "monthly",
            "include_byok_in_limit": true,
            "usage": 18.6,
            "usage_daily": 1.42,
            "usage_weekly": 9.1,
            "usage_monthly": 18.6,
            "byok_usage": -5.0,
            "byok_usage_daily": 0.85,
            "byok_usage_weekly": "2.50",
            "byok_usage_monthly": 4.2,
            "is_free_tier": true,
            "is_provisioning_key": false,
            "rate_limit": { "requests": 200, "interval": "10s" }
        }
    }))
    .unwrap();

    let info = parse_openrouter_key_info(&body, 1_700_000_000_000).unwrap();
    assert_eq!(info.label.as_deref(), Some("sk-or-v1-abc...xyz"));
    assert_eq!(info.limit, Some(50.0));
    assert_eq!(info.limit_remaining, Some(31.4));
    assert_eq!(info.limit_reset.as_deref(), Some("monthly"));
    assert!(info.include_byok_in_limit);
    assert_eq!(info.usage_daily, 1.42);
    // Negative float sanitized to 0.0.
    assert_eq!(info.byok_usage, 0.0);
    assert_eq!(info.byok_usage_daily, 0.85);
    assert_eq!(info.byok_usage_weekly, 2.5);
    assert!(info.is_free_tier);
    assert_eq!(info.rate_limit_requests, Some(200));
    assert_eq!(info.rate_limit_interval.as_deref(), Some("10s"));
    assert_eq!(info.free_model_daily_requests, Some(50));

    let record = info.to_status_record(1_700_000_060_000);
    assert_eq!(record.limit_usd, Some(50.0));
    assert_eq!(record.limit_remaining_usd, Some(31.4));
    assert_eq!(record.usage_monthly_usd, 18.6);
    assert_eq!(record.next_allowed_poll_at_ms, 1_700_000_060_000);
}

#[tokio::test]
async fn s3_guards_and_placeholder_key_quarantine_and_debug_redaction() {
    for bad_url in [
        "http://openrouter.ai/api/v1",
        "http://[::1]:8080/api/v1",
        "https://user:pass@openrouter.ai/api/v1",
    ] {
        assert!(
            matches!(
                OpenRouterProvider::new(bad_url, Some("sk-or-v1-valid".into()), 30),
                Err(ProviderError::InvalidConfig(_))
            ),
            "expected InvalidConfig for {bad_url}"
        );
    }

    assert!(matches!(
        OpenRouterProvider::new("https://openrouter.ai/api/v1", None, 0),
        Err(ProviderError::InvalidConfig(_))
    ));

    let quarantined = OpenRouterProvider::new(
        "http://127.0.0.1:9/api/v1",
        Some(PROXY_PLACEHOLDER_API_KEY.into()),
        5,
    )
    .unwrap();
    assert!(matches!(
        quarantined.health_check().await,
        Err(ProviderError::NotAuthenticated(_))
    ));

    let store = Arc::new(MemoryAuthStore::default());
    let secret = "sk-or-v1-supersecretkeyvalue9999";
    store
        .save_openrouter(&OpenRouterCredentials::new(SecretString::new(secret)))
        .unwrap();
    let cfg = OpenRouterConfig {
        base_url: "http://127.0.0.1:9/api/v1".into(),
        ..OpenRouterConfig::default()
    };
    let provider = OpenRouterProvider::from_config_and_auth_store(&cfg, store).unwrap();
    let debug_str = format!("{provider:?}");
    assert!(!debug_str.contains(secret));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_end_to_end_streaming_catalog_ttl_stale_fallback_and_key_info() {
    let models_hits = Arc::new(AtomicUsize::new(0));
    let fail_models = Arc::new(Mutex::new(false));
    let key_status = Arc::new(Mutex::new(StatusCode::OK));
    let captured_chat_req: Arc<Mutex<Option<(HeaderMap, Value)>>> = Arc::new(Mutex::new(None));

    let mh = models_hits.clone();
    let fm = fail_models.clone();
    let ks = key_status.clone();
    let cr = captured_chat_req.clone();

    let app = Router::new()
        .route(
            "/api/v1/chat/completions",
            post(move |headers: HeaderMap, body: Bytes| {
                let cr = cr.clone();
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    *cr.lock().unwrap() = Some((headers, parsed));
                    let sse = concat!(
                        ": OPENROUTER PROCESSING\n\n",
                        "data: {\"id\":\"gen-or-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.summary\",\"index\":0,\"summary\":\"Check\"}]}}]}\n\n",
                        "data: {\"id\":\"gen-or-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Done\"}}]}\n\n",
                        "data: {\"id\":\"gen-or-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"id\":\"gen-or-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":10,\"cost\":0.00021,\"is_byok\":false}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        sse,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v1/models",
            get(move || {
                let mh = mh.clone();
                let fm = fm.clone();
                async move {
                    mh.fetch_add(1, Ordering::SeqCst);
                    if *fm.lock().unwrap() {
                        return (StatusCode::SERVICE_UNAVAILABLE, "down").into_response();
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"data":[{"id":"anthropic/claude-sonnet-4.6","name":"Claude Sonnet 4.6","context_length":200000,"pricing":{"prompt":"0.000003","completion":"0.000015"},"supported_parameters":["reasoning","tools"]},{"id":"meta-llama/llama-4-maverick:free","name":"Llama 4 Maverick (Free)","context_length":1048576,"pricing":{"prompt":"0","completion":"0"}}]}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v1/key",
            get(move |headers: HeaderMap| {
                let ks = ks.clone();
                async move {
                    let status = *ks.lock().unwrap();
                    let auth_ok = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        == Some("Bearer sk-or-v1-testkey");
                    if !auth_ok || status != StatusCode::OK {
                        return (status, r#"{"error":{"code":401}}"#).into_response();
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"data":{"label":"test","limit":25.0,"limit_remaining":20.0,"usage":5.0,"usage_daily":1.0,"usage_weekly":3.0,"usage_monthly":5.0,"byok_usage":0.0,"byok_usage_daily":0.0,"byok_usage_weekly":0.0,"byok_usage_monthly":0.0,"is_free_tier":false}}"#,
                    )
                        .into_response()
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let price_obs = Arc::new(RecordingPriceObserver::default());
    let cost_obs = Arc::new(RecordingCostObserver::default());

    let provider = OpenRouterProvider::new(
        format!("http://{addr}/api/v1"),
        Some("sk-or-v1-testkey".into()),
        10,
    )
    .unwrap()
    .with_catalog_price_observer(price_obs.clone())
    .with_usage_cost_observer(cost_obs.clone());

    // 1. Streaming call using bijective proxy slug with effort override (~ehigh).
    let slug = openrouter_to_proxy_slug(
        "anthropic/claude-sonnet-4.6",
        Some(companion_core::OpenRouterReasoningEffort::High),
    );
    let resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: format!("/v1beta/models/{slug}:streamGenerateContent?alt=sse"),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: Some("AIzaIgnoredKey".into()),
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let mut stream = resp.stream;
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
    }

    // Verify OpenRouter headers & body customization (`usage.include: true` + `reasoning.effort: high`).
    let (hdrs, req_json) = captured_chat_req.lock().unwrap().clone().unwrap();
    assert_eq!(
        hdrs.get(header::AUTHORIZATION).unwrap().to_str().unwrap(),
        "Bearer sk-or-v1-testkey"
    );
    assert_eq!(
        hdrs.get("http-referer").unwrap().to_str().unwrap(),
        OPENROUTER_HTTP_REFERER
    );
    assert_eq!(
        hdrs.get("x-title").unwrap().to_str().unwrap(),
        OPENROUTER_X_TITLE
    );
    assert_eq!(req_json["model"], "anthropic/claude-sonnet-4.6");
    assert_eq!(req_json["usage"]["include"], true);
    assert_eq!(req_json["reasoning"]["effort"], "high");

    // Cost observer fired once.
    {
        let costs = cost_obs.calls.lock().unwrap();
        assert_eq!(costs.len(), 1);
        assert_eq!(costs[0].canonical_model, "anthropic/claude-sonnet-4.6");
        assert_eq!(costs[0].cost_usd, Some(0.00021));
    }

    // 2. Catalog fetch, TTL cache hit, price observer callback, and stale-while-error fallback.
    let first = provider.list_catalog_models(None).await.unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(models_hits.load(Ordering::SeqCst), 1);
    assert_eq!(price_obs.batches.lock().unwrap().len(), 1);

    // Second call hits 15-min TTL cache (still 1 HTTP hit).
    let filtered = provider.list_catalog_models(Some(":free")).await.unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "meta-llama/llama-4-maverick:free");
    assert_eq!(models_hits.load(Ordering::SeqCst), 1);

    // Zero-TTL cache clone exercises stale-while-error fallback.
    let expiring_cache = provider
        .catalog_cache()
        .clone()
        .with_ttl(Duration::from_millis(1));
    tokio::time::sleep(Duration::from_millis(5)).await;
    *fail_models.lock().unwrap() = true;
    let stale = expiring_cache.get_or_refresh().await.unwrap();
    assert_eq!(stale.len(), 2);
    assert_eq!(models_hits.load(Ordering::SeqCst), 2);

    // 3. /api/v1/key health_check + 401 -> AuthExpired.
    provider.health_check().await.unwrap();
    let key_info = provider.fetch_key_info().await.unwrap();
    assert_eq!(key_info.limit, Some(25.0));
    assert_eq!(key_info.limit_remaining, Some(20.0));

    *key_status.lock().unwrap() = StatusCode::UNAUTHORIZED;
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::AuthExpired(_))
    ));
}

#[tokio::test]
async fn key_info_retries_transient_connect_once() {
    let (url, accepted, handle) = spawn_instant_connect_fail_https_server().await;
    let provider = OpenRouterProvider::new(
        format!("{url}/api/v1"),
        Some("sk-or-v1-retrytest".into()),
        5,
    )
    .unwrap()
    .with_connect_retry_delay(Duration::from_millis(5));

    let err = provider.fetch_key_info().await.unwrap_err();
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_and_openrouter_reject_302_redirect_without_following() {
    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = redirect_hits.clone();

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let target_url = format!("http://{addr}/redirect-target");

    let t1 = target_url.clone();
    let t2 = target_url.clone();
    let t3 = target_url.clone();
    let app = Router::new()
        .route(
            "/redirect-target",
            get(move || {
                let hits = hits_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, r#"{"data":[]}"#)
                }
            })
            .post({
                let hits = redirect_hits.clone();
                move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::OK, r#"{"choices":[]}"#)
                    }
                }
            }),
        )
        .route(
            "/api/v1/chat/completions",
            post(move || {
                let loc = t1.clone();
                async move {
                    axum::response::Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, loc)
                        .body(axum::body::Body::empty())
                        .unwrap()
                }
            }),
        )
        .route(
            "/api/v1/models",
            get(move || {
                let loc = t2.clone();
                async move {
                    axum::response::Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, loc)
                        .body(axum::body::Body::empty())
                        .unwrap()
                }
            }),
        )
        .route(
            "/api/v1/key",
            get(move || {
                let loc = t3.clone();
                async move {
                    axum::response::Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, loc)
                        .body(axum::body::Body::empty())
                        .unwrap()
                }
            }),
        );

    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let provider = OpenRouterProvider::new(
        format!("http://{addr}/api/v1"),
        Some("sk-or-v1-redirect-test".into()),
        5,
    )
    .unwrap();

    // 1. /chat/completions returns sanitized non-2xx (503) without following 302.
    let slug = openrouter_to_proxy_slug("anthropic/claude-sonnet-4.6", None);
    let chat_resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: format!("/v1beta/models/{slug}:generateContent"),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(chat_resp.status, 503);

    // 2. /models fails with Upstream error without following 302.
    assert!(matches!(
        provider.list_catalog_models(None).await,
        Err(ProviderError::Upstream(_))
    ));

    // 3. /key fails with Upstream error without following 302.
    assert!(matches!(
        provider.fetch_key_info().await,
        Err(ProviderError::Upstream(_))
    ));

    // Confirm redirect target was NEVER contacted (S3 Policy::none()).
    assert_eq!(redirect_hits.load(Ordering::SeqCst), 0);
    handle.abort();
}
