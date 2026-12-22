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

#[test]
fn classify_coding_fitness_enforces_g1_through_g8_and_online_with_zero_mythos_false_positives() {
    let paid = OpenRouterModelPricing {
        prompt: Some(0.000002),
        completion: Some(0.000010),
        ..Default::default()
    };
    let free = OpenRouterModelPricing {
        prompt: Some(0.0),
        completion: Some(0.0),
        ..Default::default()
    };
    let dynamic = OpenRouterModelPricing {
        prompt: None,
        completion: None,
        ..Default::default()
    };

    // Baseline coding-ready model + fail-open missing/empty modalities + None max_output_tokens.
    assert!(
        classify_coding_fitness(
            "anthropic/claude-opus-5.5",
            Some(&["text", "image"]),
            Some(&["text"]),
            true,
            Some(1_000_000),
            Some(128_000),
            &paid,
        )
        .is_empty()
    );
    assert!(
        classify_coding_fitness("z-ai/glm-5.3", None, None, true, Some(64_000), None, &paid,)
            .is_empty()
    );
    assert!(
        classify_coding_fitness(
            "z-ai/glm-5.3",
            Some(&[]),
            Some(&[]),
            true,
            Some(64_000),
            Some(8_192),
            &paid,
        )
        .is_empty()
    );

    // Allowed modifiers when G1-G8 pass.
    for slug in [
        "google/gemma-4-31b-it:free",
        "deepseek/deepseek-v4.1-flash-1017:tee",
        "anthropic/claude-opus-5.5:exacto",
        "anthropic/claude-opus-5.5:nitro",
        "anthropic/claude-opus-5.5:floor",
        "anthropic/claude-opus-5.5:extended",
        "anthropic/claude-sonnet-5.5:thinking",
    ] {
        let price = if slug.ends_with(":free") {
            &free
        } else {
            &paid
        };
        assert!(
            classify_coding_fitness(
                slug,
                Some(&["text"]),
                Some(&["text"]),
                true,
                Some(200_000),
                Some(32_768),
                price,
            )
            .is_empty(),
            "expected coding_ready for {slug}"
        );
    }

    // Zero false positives on Claude Mythos 5* and non-bounded substrings.
    for safe in [
        "anthropic/claude-mythos-5",
        "anthropic/claude-mythos-5.1",
        "anthropic/claude-mythos-5.2",
        "org/personal-coder",
        "org/sonarqube-coder",
        "org/myunslop-coder",
    ] {
        assert!(
            classify_coding_fitness(
                safe,
                Some(&["text", "image"]),
                Some(&["text"]),
                true,
                Some(1_000_000),
                Some(65_536),
                &paid,
            )
            .is_empty(),
            "false positive rejection for {safe}"
        );
    }

    // G1: NonTextInput
    assert_eq!(
        classify_coding_fitness(
            "org/audio-only",
            Some(&["audio", "image"]),
            Some(&["text"]),
            true,
            Some(128_000),
            Some(16_384),
            &paid,
        ),
        vec![CodingFilterReason::NonTextInput]
    );

    // G2: NonTextOutput (missing text or includes image/audio/video)
    for bad_out in [
        &["image"][..],
        &["text", "image"][..],
        &["text", "AUDIO"][..],
        &["text", "video"][..],
        &["embeddings"][..],
    ] {
        assert_eq!(
            classify_coding_fitness(
                "google/gemini-image-gen",
                Some(&["text"]),
                Some(bad_out),
                true,
                Some(128_000),
                Some(16_384),
                &paid,
            ),
            vec![CodingFilterReason::NonTextOutput],
            "expected NonTextOutput for {bad_out:?}"
        );
    }

    // G3: NoTools
    assert_eq!(
        classify_coding_fitness(
            "org/no-tools",
            Some(&["text"]),
            Some(&["text"]),
            false,
            Some(128_000),
            Some(16_384),
            &paid,
        ),
        vec![CodingFilterReason::NoTools]
    );

    // G4: LowContext (fail-closed on None and < 64_000)
    assert_eq!(
        classify_coding_fitness(
            "org/small-ctx",
            Some(&["text"]),
            Some(&["text"]),
            true,
            Some(63_999),
            Some(16_384),
            &paid,
        ),
        vec![CodingFilterReason::LowContext]
    );
    assert_eq!(
        classify_coding_fitness(
            "org/no-ctx",
            Some(&["text"]),
            Some(&["text"]),
            true,
            None,
            Some(16_384),
            &paid,
        ),
        vec![CodingFilterReason::LowContext]
    );

    // G5: LowMaxOutput (< 8_192)
    assert_eq!(
        classify_coding_fitness(
            "cohere/command-r",
            Some(&["text"]),
            Some(&["text"]),
            true,
            Some(128_000),
            Some(8_191),
            &paid,
        ),
        vec![CodingFilterReason::LowMaxOutput]
    );

    // G6: DynamicRouter (`openrouter/*` or missing prompt/completion price)
    assert_eq!(
        classify_coding_fitness(
            "openrouter/auto",
            Some(&["text"]),
            Some(&["text"]),
            true,
            Some(128_000),
            Some(16_384),
            &dynamic,
        ),
        vec![CodingFilterReason::DynamicRouter]
    );
    assert_eq!(
        classify_coding_fitness(
            "OpenRouter/free",
            Some(&["text"]),
            Some(&["text"]),
            true,
            Some(128_000),
            Some(16_384),
            &free,
        ),
        vec![CodingFilterReason::DynamicRouter]
    );

    // G7: BatchOnly (including chained/mixed-case modifiers)
    for batch_id in [
        "openai/gpt-6.2-astra:batch",
        "openai/gpt-6.2-astra:BATCH",
        "openai/gpt-6.2-astra:free:batch",
    ] {
        assert_eq!(
            classify_coding_fitness(
                batch_id,
                Some(&["text"]),
                Some(&["text"]),
                true,
                Some(128_000),
                Some(16_384),
                &paid,
            ),
            vec![CodingFilterReason::BatchOnly],
            "expected BatchOnly for {batch_id}"
        );
    }

    // `:online`: WebSearchSurcharge
    for online_id in [
        "anthropic/claude-opus-5.5:online",
        "anthropic/claude-opus-5.5:ONLINE",
        "google/gemma-4:free:online",
    ] {
        assert_eq!(
            classify_coding_fitness(
                online_id,
                Some(&["text"]),
                Some(&["text"]),
                true,
                Some(128_000),
                Some(16_384),
                &paid,
            ),
            vec![CodingFilterReason::WebSearchSurcharge],
            "expected WebSearchSurcharge for {online_id}"
        );
    }

    // G8: NonCodingSpecialty (token-bounded denylist + prefixes + scaledown/*)
    for denied in [
        "meta-llama/llama-guard-4-12b",
        "openai/gpt-oss-safeguard-20b",
        "org/model-safeguard",
        "openai/text-moderation-v1",
        "google/shieldgemma-2-9b",
        "gryphe/mythomax-l2-13b",
        "sao10k/l3-euryale-70b",
        "thedrummer/rocinante-12b",
        "neversleep/lumimaid-v0.2",
        "thedrummer/unslopnemo-12b",
        "thedrummer/unslop-v3-70b",
        "tencent/hy-mt2-7b",
        "tencent/hy-mt-1.5",
        "inference-net/schematron-3b",
        "openai/o3-deep-research",
        "perplexity/sonar-pro",
        "scaledown/summarize",
        "scaledown/extract:free",
        "scaledown/toolcall:free",
    ] {
        assert_eq!(
            classify_coding_fitness(
                denied,
                Some(&["text"]),
                Some(&["text"]),
                true,
                Some(128_000),
                Some(16_384),
                &paid,
            ),
            vec![CodingFilterReason::NonCodingSpecialty],
            "expected NonCodingSpecialty for {denied}"
        );
    }
}

#[test]
fn parse_openrouter_zdr_endpoints_filters_active_status_and_tracks_safety_retention() {
    let body = serde_json::to_vec(&json!({
        "data": [
            { "model_id": "anthropic/claude-opus-5.5", "status": 0, "safety_retention": false },
            { "model_id": "google/gemini-4-neon", "status": 0, "safety_retention": true },
            { "model_id": "openai/gpt-6.2-astra", "status": 0, "safety_retention": true },
            { "model_id": "openai/gpt-6.2-astra", "status": 0, "safety_retention": false },
            { "model_id": "org/missing-retention", "status": 0 },
            { "model_id": "org/offline-only", "status": -2, "safety_retention": false },
            { "model_id": "org/degraded-only", "status": -5, "safety_retention": false },
            { "model_id": "org/no-status", "safety_retention": false },
            { "model_id": "   ", "status": 0, "safety_retention": false },
            "malformed-entry"
        ]
    }))
    .unwrap();

    let map = parse_openrouter_zdr_endpoints_response(&body).unwrap();
    assert_eq!(
        map.get("anthropic/claude-opus-5.5"),
        Some(&OpenRouterZdrStatus {
            zdr_supported: true,
            zdr_strict: true,
        })
    );
    assert_eq!(
        map.get("google/gemini-4-neon"),
        Some(&OpenRouterZdrStatus {
            zdr_supported: true,
            zdr_strict: false,
        })
    );
    assert_eq!(
        map.get("openai/gpt-6.2-astra"),
        Some(&OpenRouterZdrStatus {
            zdr_supported: true,
            zdr_strict: true,
        })
    );
    // Missing safety_retention is treated fail-safely as non-strict.
    assert_eq!(
        map.get("org/missing-retention"),
        Some(&OpenRouterZdrStatus {
            zdr_supported: true,
            zdr_strict: false,
        })
    );
    // Inactive / missing status endpoints are ignored.
    assert!(!map.contains_key("org/offline-only"));
    assert!(!map.contains_key("org/degraded-only"));
    assert!(!map.contains_key("org/no-status"));

    assert!(matches!(
        parse_openrouter_zdr_endpoints_response(b"not-json"),
        Err(ProviderError::Upstream(_))
    ));
    assert!(matches!(
        parse_openrouter_zdr_endpoints_response(br#"{"not_data":[]}"#),
        Err(ProviderError::Upstream(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_parallel_zdr_join_warm_stale_cold_start_and_unconditional_price_observer() {
    let zdr_mode = Arc::new(Mutex::new("outage"));
    let zdr_saw_auth_header = Arc::new(Mutex::new(false));

    let zm = zdr_mode.clone();
    let za = zdr_saw_auth_header.clone();

    let app = Router::new()
        .route(
            "/api/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    serde_json::to_string(&json!({
                        "data": [
                            {
                                "id": "anthropic/claude-opus-5.5",
                                "name": "Claude Opus 5.5",
                                "context_length": 1_000_000,
                                "top_provider": { "max_completion_tokens": 128_000 },
                                "pricing": { "prompt": "0.000004", "completion": "0.00002" },
                                "supported_parameters": ["tools", "reasoning"],
                                "architecture": {
                                    "input_modalities": ["text", "image"],
                                    "output_modalities": ["text"]
                                }
                            },
                            {
                                "id": "google/gemini-4-neon",
                                "name": "Gemini 4 Neon",
                                "context_length": 1_048_576,
                                "top_provider": { "max_completion_tokens": 65_536 },
                                "pricing": { "prompt": "0.000001", "completion": "0.000005" },
                                "supported_parameters": ["tools", "reasoning"],
                                "architecture": {
                                    "input_modalities": ["text", "image"],
                                    "output_modalities": ["text"]
                                }
                            },
                            {
                                "id": "perplexity/sonar-pro",
                                "name": "Sonar Pro",
                                "context_length": 200_000,
                                "pricing": { "prompt": "0.000003", "completion": "0.000015" },
                                "supported_parameters": ["tools"],
                                "architecture": {
                                    "input_modalities": ["text"],
                                    "output_modalities": ["text"]
                                }
                            }
                        ]
                    }))
                    .unwrap(),
                )
                    .into_response()
            }),
        )
        .route(
            "/api/v1/endpoints/zdr",
            get(move |headers: HeaderMap| {
                let zm = zm.clone();
                let za = za.clone();
                async move {
                    if headers.contains_key(header::AUTHORIZATION) {
                        *za.lock().unwrap() = true;
                    }
                    let mode = *zm.lock().unwrap();
                    if mode == "ok" {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            serde_json::to_string(&json!({
                                "data": [
                                    { "model_id": "anthropic/claude-opus-5.5", "status": 0, "safety_retention": false },
                                    { "model_id": "google/gemini-4-neon", "status": 0, "safety_retention": true },
                                    { "model_id": "perplexity/sonar-pro", "status": -2, "safety_retention": false }
                                ]
                            }))
                            .unwrap(),
                        )
                            .into_response()
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, "zdr down").into_response()
                    }
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let price_obs = Arc::new(RecordingPriceObserver::default());
    let provider = OpenRouterProvider::new(
        format!("http://{addr}/api/v1"),
        Some("sk-or-v1-zdr-catalog-key".into()),
        10,
    )
    .unwrap()
    .with_catalog_price_observer(price_obs.clone());

    // 1. Cold-start /endpoints/zdr outage -> zdr_fetched == false, zdr_error present,
    //    all models preserved (including non-coding sonar-pro) & price_observer gets all 3.
    let cold = provider
        .catalog_cache()
        .force_refresh_snapshot()
        .await
        .unwrap();
    assert!(!cold.zdr_fetched);
    assert!(cold.zdr_error.is_some());
    assert_eq!(cold.models.len(), 3);
    assert!(
        cold.models
            .iter()
            .all(|m| !m.zdr_supported && !m.zdr_strict)
    );
    assert!(cold.models[0].coding_ready);
    assert!(cold.models[1].coding_ready);
    assert!(!cold.models[2].coding_ready);
    assert_eq!(
        cold.models[2].coding_filter_reasons,
        vec![CodingFilterReason::NonCodingSpecialty]
    );
    assert_eq!(price_obs.batches.lock().unwrap().last().unwrap().len(), 3);
    assert!(
        !*zdr_saw_auth_header.lock().unwrap(),
        "/endpoints/zdr must be fetched publicly without Authorization header"
    );

    // 2. Healthy /endpoints/zdr -> zdr_fetched == true, strict vs safety-retention joined.
    *zdr_mode.lock().unwrap() = "ok";
    let fresh = provider
        .catalog_cache()
        .force_refresh_snapshot()
        .await
        .unwrap();
    assert!(fresh.zdr_fetched);
    assert_eq!(fresh.zdr_error, None);
    let opus = fresh
        .models
        .iter()
        .find(|m| m.id == "anthropic/claude-opus-5.5")
        .unwrap();
    assert!(opus.zdr_supported && opus.zdr_strict);
    let neon = fresh
        .models
        .iter()
        .find(|m| m.id == "google/gemini-4-neon")
        .unwrap();
    assert!(neon.zdr_supported && !neon.zdr_strict);
    let sonar = fresh
        .models
        .iter()
        .find(|m| m.id == "perplexity/sonar-pro")
        .unwrap();
    assert!(!sonar.zdr_supported && !sonar.zdr_strict);

    // 3. Subsequent /endpoints/zdr outage -> warm stale re-join preserves zdr_map with zdr_fetched == true + zdr_error.
    *zdr_mode.lock().unwrap() = "outage";
    let warm_stale = provider
        .catalog_cache()
        .force_refresh_snapshot()
        .await
        .unwrap();
    assert!(warm_stale.zdr_fetched);
    assert!(warm_stale.zdr_error.is_some());
    let opus_stale = warm_stale
        .models
        .iter()
        .find(|m| m.id == "anthropic/claude-opus-5.5")
        .unwrap();
    assert!(opus_stale.zdr_supported && opus_stale.zdr_strict);
    let neon_stale = warm_stale
        .models
        .iter()
        .find(|m| m.id == "google/gemini-4-neon")
        .unwrap();
    assert!(neon_stale.zdr_supported && !neon_stale.zdr_strict);

    // cached_snapshot() reflects the stored state without network calls.
    assert_eq!(provider.catalog_cache().cached_snapshot(), Some(warm_stale));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zdr_only_injects_provider_block_propagates_across_constructors_and_augments_404_hint() {
    let captured_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let return_404 = Arc::new(Mutex::new(false));
    let cb = captured_bodies.clone();
    let r404 = return_404.clone();

    let app = Router::new().route(
        "/api/v1/chat/completions",
        post(move |body: Bytes| {
            let cb = cb.clone();
            let r404 = r404.clone();
            async move {
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                cb.lock().unwrap().push(parsed);
                if *r404.lock().unwrap() {
                    return (
                        StatusCode::NOT_FOUND,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"error":{"code":404,"message":"No endpoints found matching your data policy"}}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"id":"gen-zdr-1","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]}"#,
                )
                    .into_response()
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let base_url = format!("http://{addr}/api/v1");
    let creds = OpenRouterCredentials::new(SecretString::new("sk-or-v1-zdr-secret-key-1234"));
    let cfg = OpenRouterConfig {
        base_url: base_url.clone(),
        zdr_only: true,
        ..OpenRouterConfig::default()
    };

    // Every `from_config*` constructor propagates `zdr_only` and Debug exposes `zdr_only` without key.
    let p_cfg = OpenRouterProvider::from_config(&cfg, Some(&creds)).unwrap();
    assert!(p_cfg.zdr_only());
    let dbg = format!("{p_cfg:?}");
    assert!(dbg.contains("zdr_only: true"));
    assert!(!dbg.contains("zdr-secret-key"));

    let p_timeout =
        OpenRouterProvider::from_config_with_timeout(&cfg, Some(&creds), Duration::from_secs(5))
            .unwrap();
    assert!(p_timeout.zdr_only());

    let store = Arc::new(MemoryAuthStore::default());
    store.save_openrouter(&creds).unwrap();
    let p_store = OpenRouterProvider::from_config_and_auth_store(&cfg, store).unwrap();
    assert!(p_store.zdr_only());

    let p_off =
        OpenRouterProvider::new(base_url, Some("sk-or-v1-zdr-secret-key-1234".into()), 10).unwrap();
    assert!(!p_off.zdr_only());

    let slug = openrouter_to_proxy_slug("qwen/qwen4-max", None);
    let make_req = || ForwardRequest {
        path_and_query: format!("/v1beta/models/{slug}:generateContent"),
        body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: None,
    };

    // 1. zdr_only == true injects provider: { zdr: true, data_collection: "deny" }.
    let ok_zdr = p_cfg.forward_gemini(make_req()).await.unwrap();
    assert_eq!(ok_zdr.status, 200);
    // 2. zdr_only == false omits provider block.
    let ok_std = p_off.forward_gemini(make_req()).await.unwrap();
    assert_eq!(ok_std.status, 200);

    {
        let bodies = captured_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 2);
        assert_eq!(
            bodies[0]["provider"],
            json!({ "zdr": true, "data_collection": "deny" })
        );
        assert!(bodies[1].get("provider").is_none());
    }

    // 3. HTTP 404 with zdr_only == true includes actionable ZDR hint; zdr_only == false does not.
    *return_404.lock().unwrap() = true;
    let err_zdr = p_cfg.forward_gemini(make_req()).await.unwrap();
    assert_eq!(err_zdr.status, 404);
    let mut zdr_bytes = Vec::new();
    let mut s = err_zdr.stream;
    while let Some(chunk) = s.next().await {
        zdr_bytes.extend_from_slice(&chunk.unwrap());
    }
    let zdr_json: Value = serde_json::from_slice(&zdr_bytes).unwrap();
    assert_eq!(
        zdr_json["error"]["message"],
        "OpenRouter endpoint or model not found (Zero Data Retention is enabled — this model may have no eligible ZDR endpoint for your account)"
    );

    let err_std = p_off.forward_gemini(make_req()).await.unwrap();
    assert_eq!(err_std.status, 404);
    let mut std_bytes = Vec::new();
    let mut s2 = err_std.stream;
    while let Some(chunk) = s2.next().await {
        std_bytes.extend_from_slice(&chunk.unwrap());
    }
    let std_json: Value = serde_json::from_slice(&std_bytes).unwrap();
    assert_eq!(
        std_json["error"]["message"],
        "OpenRouter endpoint or model not found"
    );

    handle.abort();
}

#[test]
fn openrouter_dialect_maps_routing_efforts_off_on_max_and_rejects_foreign_prefix() {
    use crate::chat_completions::{
        ChatCompletionDialect, translate_gemini_to_chat_completions_request,
    };

    let provider = OpenRouterProvider::new("https://openrouter.ai/api/v1", None, 10).unwrap();
    let dialect = provider.dialect();

    let body_with_high = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let plain_body = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    }))
    .unwrap();

    // `~eoff` omits `reasoning` even when `thinkingConfig` requests HIGH.
    let off = dialect
        .resolve_model("or--anthropic~sclaude-sonnet-5.5~eoff")
        .unwrap();
    assert_eq!(
        off.effort_override,
        Some(companion_core::RoutingEffort::Off)
    );
    let out_off =
        translate_gemini_to_chat_completions_request(dialect, &off, &body_with_high, false)
            .unwrap();
    assert!(out_off.get("reasoning").is_none());

    // `~eon` defers to `thinkingConfig` when present and omits when absent.
    let on = dialect
        .resolve_model("or--anthropic~sclaude-sonnet-5.5~eon")
        .unwrap();
    let out_on_cfg =
        translate_gemini_to_chat_completions_request(dialect, &on, &body_with_high, false).unwrap();
    assert_eq!(out_on_cfg["reasoning"]["effort"], "high");
    let out_on_plain =
        translate_gemini_to_chat_completions_request(dialect, &on, &plain_body, false).unwrap();
    assert!(out_on_plain.get("reasoning").is_none());

    // `~emax` clamps to `"xhigh"` under OpenRouterObject.
    let max = dialect
        .resolve_model("or--anthropic~sclaude-sonnet-5.5~emax")
        .unwrap();
    let out_max =
        translate_gemini_to_chat_completions_request(dialect, &max, &plain_body, false).unwrap();
    assert_eq!(out_max["reasoning"]["effort"], "xhigh");

    // Foreign canonical prefix must fail.
    assert!(dialect.resolve_model("codex--gpt-6.2-sol").is_err());
    assert!(dialect.resolve_model("or--bad~z").is_err());

    // Canonical rolling DeepSeek V4.1 Flash and legacy snapshots resolve to the latest concrete
    // upstream ID while preserving `:tee` custom modifiers.
    for (slug, expected_effort) in [
        (
            "or--deepseek-v4.1-flash~ehigh",
            Some(companion_core::RoutingEffort::High),
        ),
        (
            "or--deepseek~sdeepseek-v4.1-flash~emedium",
            Some(companion_core::RoutingEffort::Medium),
        ),
        (
            "or--deepseek~sdeepseek-v4.1-flash-1017~ehigh",
            Some(companion_core::RoutingEffort::High),
        ),
        ("or--deepseek~sdeepseek-v4.1-flash-1214", None),
    ] {
        let resolved = dialect.resolve_model(slug).expect(slug);
        assert_eq!(resolved.upstream_model, "deepseek/deepseek-v4.1-flash-1214");
        assert_eq!(
            resolved.canonical_model,
            "deepseek/deepseek-v4.1-flash-1214"
        );
        assert_eq!(resolved.effort_override, expected_effort);
    }
    let tee_resolved = dialect
        .resolve_model("or--deepseek~sdeepseek-v4.1-flash~ctee~ehigh")
        .unwrap();
    assert_eq!(
        tee_resolved.upstream_model,
        "deepseek/deepseek-v4.1-flash:tee"
    );
    assert_eq!(
        tee_resolved.canonical_model,
        "deepseek/deepseek-v4.1-flash:tee"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_cache_exposes_observed_at_utc_and_handles_wall_clock_backward_jump() {
    let app = Router::new().route(
        "/api/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"data":[{"id":"anthropic/claude-sonnet-4.6","name":"Claude Sonnet 4.6","context_length":200000,"pricing":{"prompt":"0.000003","completion":"0.000015"},"supported_parameters":["tools"]}]}"#,
            )
        }),
    );
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let provider = OpenRouterProvider::new(format!("http://{addr}/api/v1"), None, 5).unwrap();
    let cache = provider.catalog_cache();
    assert_eq!(cache.cached_observed_at_utc(), None);
    assert_eq!(cache.cached_fetched_at_ms(), None);
    assert!(!cache.is_fresh());

    let snap = cache.get_or_refresh_snapshot().await.unwrap();
    assert_eq!(snap.models.len(), 1);
    let fetched_ms = cache.cached_fetched_at_ms().expect("fetched_at_ms");
    assert_eq!(cache.cached_observed_at_utc(), Some(fetched_ms / 1_000));
    assert!(cache.is_fresh_at(fetched_ms));
    assert!(cache.is_fresh_at(fetched_ms + DEFAULT_OPENROUTER_CATALOG_TTL.as_millis() as u64 - 1));
    assert!(!cache.is_fresh_at(fetched_ms + DEFAULT_OPENROUTER_CATALOG_TTL.as_millis() as u64));
    assert!(
        !cache.is_fresh_at(fetched_ms.saturating_sub(1)),
        "backward clock jump must mark catalog stale"
    );

    handle.abort();
}
