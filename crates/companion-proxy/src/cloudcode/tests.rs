use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::routing::{
    AccountRoute, CloudCodeRoutingCache, detect_auth_method_from_headers,
    detect_prod_from_load_code_assist, is_loopback_url,
};
use super::slots::ollama_variants_for_model;
use super::*;

#[test]
fn validates_cloudcode_paths_and_rejects_traversal() {
    assert!(validate_cloudcode_path("/v1internal:fetchAvailableModels").is_ok());
    assert!(validate_cloudcode_path("/v1internal:streamGenerateContent?alt=sse").is_ok());
    assert!(validate_cloudcode_path("/v1internal:loadCodeAssist").is_ok());
    assert!(validate_cloudcode_path("/v1internal/projects/p1/locations/global").is_ok());

    for bad in [
        "/v1beta/models",
        "/v1internal:loadCodeAssist/../secret",
        "/v1internal/foo/..%2fbar",
        "/v1internal/%2e%2e/secret",
        "/v1internal\\evil",
        "/v1internal:foo#frag",
        "/v1internal:foo?a=1#frag",
        "/v1internal:foo\r\nbar",
    ] {
        assert!(
            validate_cloudcode_path(bad).is_err(),
            "expected {bad:?} to be rejected"
        );
    }
}

#[test]
fn pretty_model_name_formats_gemini_ids_cleanly() {
    assert_eq!(pretty_model_name("gemini-helium"), "Gemini Helium");
    assert_eq!(pretty_model_name("gemini-3.8-flash"), "Gemini 3.8 Flash");
    assert_eq!(
        pretty_model_name("gemini-3.1-pro-preview"),
        "Gemini 3.1 Pro Preview"
    );
}

#[test]
fn detects_prod_vs_daily_from_load_code_assist_response() {
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"paidTier":{"usesGcpTos":true}}"#),
        Some(true)
    );
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"currentTier":{"id":"agy-business-paygo-tier"}}"#),
        Some(true)
    );
    assert_eq!(
        detect_prod_from_load_code_assist(
            br#"{"paidTier":{"id":"g1-pro-tier","usesGcpTos":false}}"#
        ),
        Some(false)
    );
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"currentTier":{"id":"free-tier"}}"#),
        Some(false)
    );
    // First-pass loadCodeAssist responses without paidTier/currentTier must not force daily.
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"cloudaicompanionProject":"sample-project"}"#),
        None
    );
    assert_eq!(detect_prod_from_load_code_assist(br#"{}"#), None);
}

#[test]
fn merge_available_models_appends_to_recommended_group0_with_ai_studio_suffix_and_effort_labels() {
    let upstream = json!({
        "models": {
            "gemini-4-carbon-low": {
                "model": "MODEL_PLACEHOLDER_M438",
                "displayName": "Gemini 4 Carbon (Low)",
                "thinkingLevel": 1
            },
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3
            },
            "custom-existing": {
                "model": "MODEL_PLACEHOLDER_M334",
                "displayName": "Existing Custom"
            }
        },
        "defaultAgentModelId": "gemini-4-carbon-high",
        "agentModelSorts": [
            {
                "displayName": "Recommended",
                "groups": [
                    {
                        "displayName": "Google AI Pro",
                        "modelIds": ["gemini-4-carbon-low", "gemini-4-carbon-high"]
                    }
                ]
            }
        ],
        "groupedModels": {
            "gemini-4-carbon": {
                "displayName": "Gemini 4 Carbon",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "low", "thinkingDisplayName": "Low" },
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" }
                ]
            }
        }
    });

    let proxy_models = vec![
        "models/gemini-3.8-flash".to_string(),
        "gemini-helium".to_string(),
        "gemini-2.5-pro".to_string(), // unsupported legacy model must be skipped
    ];

    let merged_bytes = merge_available_models(
        &serde_json::to_vec(&upstream).expect("serialize upstream"),
        &proxy_models,
        "gemini-helium",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).expect("parse merged");

    // Original fields, models, and groupedModels remain intact.
    assert_eq!(merged["defaultAgentModelId"], "gemini-4-carbon-high");
    assert_eq!(
        merged["models"]["gemini-4-carbon-high"]["displayName"],
        "Gemini 4 Carbon (High)"
    );
    assert_eq!(
        merged["groupedModels"]["gemini-4-carbon"]["displayName"],
        "Gemini 4 Carbon"
    );

    // Google AI Studio models use "(AI Studio) (Low|Medium|High|XHigh)" labels so Antigravity's
    // parseLabelSlug collapses them into one "(AI Studio)" row with Thinking effort submenu.
    let h_low = &merged["models"]["companion/gemini-helium-low"];
    let h_xhigh = &merged["models"]["companion/gemini-helium-xhigh"];
    assert_eq!(h_low["modelUrl"], "gemini-api://gemini--gemini-helium~elow");
    assert_eq!(h_low["thinkingLevel"], 1);
    assert_eq!(h_low["displayName"], "Gemini Helium (AI Studio) (Low)");
    assert_eq!(
        h_xhigh["modelUrl"],
        "gemini-api://gemini--gemini-helium~exhigh"
    );
    assert_eq!(h_xhigh["thinkingLevel"], 7);
    assert_eq!(h_xhigh["displayName"], "Gemini Helium (AI Studio) (XHigh)");

    // Helium occupies its dedicated disjoint band M1000..=M1003 regardless of upstream M334.
    assert_eq!(h_low["model"], "MODEL_PLACEHOLDER_M1000");
    assert_eq!(
        merged["models"]["companion/gemini-helium-medium"]["model"],
        "MODEL_PLACEHOLDER_M1001"
    );
    assert_eq!(
        merged["models"]["companion/gemini-helium-high"]["model"],
        "MODEL_PLACEHOLDER_M1002"
    );
    assert_eq!(h_xhigh["model"], "MODEL_PLACEHOLDER_M1003");

    // Legacy 2.5 model must not be injected.
    assert!(
        merged["models"]
            .get("companion/gemini-2.5-pro-low")
            .is_none()
    );

    // groupedModels stays in sync with "(AI Studio)" base name and "Extra" display label.
    let h_group = &merged["groupedModels"]["companion/gemini-helium"];
    assert_eq!(h_group["displayName"], "Gemini Helium (AI Studio)");
    assert_eq!(
        h_group["supportedThinkingLevels"][0]["thinkingSuffix"],
        "low"
    );
    assert_eq!(
        h_group["supportedThinkingLevels"][3]["thinkingSuffix"],
        "xhigh"
    );
    assert_eq!(
        h_group["supportedThinkingLevels"][3]["thinkingDisplayName"],
        "Extra"
    );

    let f_group = &merged["groupedModels"]["companion/gemini-3.8-flash"];
    assert_eq!(f_group["displayName"], "Gemini 3.8 Flash (AI Studio)");
    assert_eq!(
        f_group["supportedThinkingLevels"].as_array().unwrap().len(),
        3
    );

    // Injected model IDs are appended directly to Recommended groups[0] right after originals!
    assert_eq!(
        merged["agentModelSorts"][0]["groups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        ids,
        vec![
            "gemini-4-carbon-low",
            "gemini-4-carbon-high",
            "companion/gemini-helium-low",
            "companion/gemini-helium-medium",
            "companion/gemini-helium-high",
            "companion/gemini-helium-xhigh",
            "companion/gemini-3.8-flash-low",
            "companion/gemini-3.8-flash-medium",
            "companion/gemini-3.8-flash-high",
        ]
    );
}

#[tokio::test]
async fn auto_mode_falls_back_between_daily_and_prod_to_preserve_original_models() {
    use axum::Router;
    use tokio::net::TcpListener;

    // Mock daily returns empty models (simulating a PayGo/Business token hitting daily).
    let mock_daily = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"models":{}}"#,
            )
        }),
    );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    // Mock prod returns real original models.
    let mock_prod = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"models":{"gemini-4-neon-high":{"displayName":"Gemini 4 Neon (High)"}}}"#,
            )
        }),
    );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    // Request without project tries daily first, sees empty models, and automatically falls back to prod!
    let resp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &HeaderMap::new(),
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("auto fallback succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(
        parsed["models"]["gemini-4-neon-high"]["displayName"],
        "Gemini 4 Neon (High)"
    );
    assert_eq!(client.base_url(), format!("http://{prod_addr}"));

    daily_srv.abort();
    prod_srv.abort();
}

#[test]
fn merge_available_models_synthesizes_grouped_models_when_upstream_omits_or_empties_it() {
    for upstream in [
        json!({
            "models": {
                "gemini-4-neon-xhigh": { "model": "MODEL_PLACEHOLDER_M402", "displayName": "Gemini 4 Neon (XHigh)" },
                "gemini-4-neon-low": { "model": "MODEL_PLACEHOLDER_M400", "displayName": "Gemini 4 Neon (Low)" },
                "gemini-4-neon-high": { "model": "MODEL_PLACEHOLDER_M401", "displayName": "Gemini 4 Neon (High)" },
                "gemini-pro-orchestrator": { "model": "MODEL_PLACEHOLDER_M403", "displayName": "Orchestrator" }
            },
            "agentModelSorts": [{
                "displayName": "Recommended",
                "groups": [{ "displayName": "Models", "modelIds": ["gemini-4-neon-low", "gemini-4-neon-high", "gemini-4-neon-xhigh", "gemini-pro-orchestrator"] }]
            }]
        }),
        json!({
            "models": {
                "gemini-4-neon-xhigh": { "model": "MODEL_PLACEHOLDER_M402", "displayName": "Gemini 4 Neon (XHigh)" },
                "gemini-4-neon-low": { "model": "MODEL_PLACEHOLDER_M400", "displayName": "Gemini 4 Neon (Low)" },
                "gemini-4-neon-high": { "model": "MODEL_PLACEHOLDER_M401", "displayName": "Gemini 4 Neon (High)" },
                "gemini-pro-orchestrator": { "model": "MODEL_PLACEHOLDER_M403", "displayName": "Orchestrator" }
            },
            "agentModelSorts": [{
                "displayName": "Recommended",
                "groups": [{ "displayName": "Models", "modelIds": ["gemini-4-neon-low", "gemini-4-neon-high", "gemini-4-neon-xhigh", "gemini-pro-orchestrator"] }]
            }],
            "groupedModels": {}
        }),
    ] {
        let merged_bytes = merge_available_models_all_providers(
            &serde_json::to_vec(&upstream).unwrap(),
            &["gemini-helium".to_string()],
            "gemini-helium",
            &[],
            "",
            &["gemma4:31b".to_string(), "glm-5.3".to_string()],
            "gemma4:31b",
        )
        .expect("merge succeeds");
        let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
        let grouped = merged["groupedModels"]
            .as_object()
            .expect("synthesized groupedModels map");

        // Upstream multi-variant built-ins are synthesized in canonical low..max order with
        // Antigravity's EFFORT_LABELS ("Extra" for xhigh) and no defaultThinkingSuffix override.
        assert_eq!(
            grouped["gemini-4-neon"],
            json!({
                "displayName": "Gemini 4 Neon",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "low", "thinkingDisplayName": "Low" },
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" },
                    { "thinkingSuffix": "xhigh", "thinkingDisplayName": "Extra" }
                ]
            })
        );
        // Standalone non-effort upstream models remain ungrouped plain rows.
        assert!(!grouped.contains_key("gemini-pro-orchestrator"));

        // Injected Gemini + Ollama Bool (Off/On) + Ollama Levels (High default) groups are emitted.
        assert_eq!(
            grouped["companion/gemini-helium"]["displayName"],
            "Gemini Helium (AI Studio)"
        );
        assert_eq!(
            grouped["companion/gemma4:31b"],
            json!({
                "displayName": "Gemma 4 31B (Ollama)",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "off", "thinkingDisplayName": "Off" },
                    { "thinkingSuffix": "on", "thinkingDisplayName": "On" }
                ],
                "defaultThinkingSuffix": "off"
            })
        );
        assert_eq!(
            grouped["companion/glm-5.3"]["defaultThinkingSuffix"],
            json!("max")
        );

        let group0 = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
            .as_array()
            .unwrap();
        assert_eq!(group0[0], "gemini-4-neon-low");
        assert!(group0.iter().any(|v| v == "companion/gemini-helium-xhigh"));
    }
}

#[test]
fn merge_available_models_omits_grouped_models_when_upstream_ids_do_not_match_effort_suffixes() {
    // Legacy catalog where display labels form a multi-variant family ("Gemini 3.5 Flash")
    // but model IDs do not decompose as `<baseId>-<effort>` (no `-high` suffix).
    let upstream = json!({
        "models": {
            "gemini-3.5-flash": { "model": "MODEL_PLACEHOLDER_M400", "displayName": "Gemini 3.5 Flash (High)" },
            "gemini-3.5-flash-low": { "model": "MODEL_PLACEHOLDER_M401", "displayName": "Gemini 3.5 Flash (Medium)" },
            "gemini-3.5-flash-extra-low": { "model": "MODEL_PLACEHOLDER_M402", "displayName": "Gemini 3.5 Flash (Low)" }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["gemini-3.5-flash-extra-low", "gemini-3.5-flash-low", "gemini-3.5-flash"] }]
        }]
    });

    let merged_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&upstream).unwrap(),
        &["gemini-helium".to_string()],
        "gemini-helium",
        &[],
        "",
        &["gemma4:31b".to_string()],
        "gemma4:31b",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

    // Must fail closed and omit groupedModels so Antigravity's legacy label parser stays active
    // rather than flattening the legacy built-in family.
    assert!(
        merged
            .get("groupedModels")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty),
        "expected absent/empty groupedModels on legacy non-suffix upstream IDs, got: {:?}",
        merged.get("groupedModels")
    );
}

#[tokio::test]
async fn fetch_available_models_defaults_to_daily_even_with_non_empty_project_field() {
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let daily_hits = Arc::new(AtomicUsize::new(0));
    let prod_hits = Arc::new(AtomicUsize::new(0));

    let daily_hits_c = Arc::clone(&daily_hits);
    let mock_daily = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move || {
            let daily_hits = Arc::clone(&daily_hits_c);
            async move {
                daily_hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"gemini-4-carbon-high":{"displayName":"Gemini 4 Carbon (High)"}}}"#,
                )
            }
        }),
    );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let prod_hits_c = Arc::clone(&prod_hits);
    let mock_prod = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move || {
            let prod_hits = Arc::clone(&prod_hits_c);
            async move {
                prod_hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"prod-only":{"displayName":"Prod Only"}}}"#,
                )
            }
        }),
    );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");
    assert_eq!(client.mode_label(), "auto");
    assert_eq!(client.resolved_upstream_url(), None);

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer ai-pro-consumer-token"),
    );

    // Consumer Google AI Pro accounts send a non-empty managed `project` field;
    // unresolved auto must still try daily first and never touch prod.
    let resp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &headers,
            Bytes::from_static(br#"{"project":"managed-caic-123"}"#),
        )
        .await
        .expect("daily request succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 1);
    assert_eq!(prod_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{daily_addr}").as_str())
    );

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn fetch_available_models_routes_enterprise_entitlement_and_strips_user_project() {
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let daily_hits = Arc::new(AtomicUsize::new(0));
    let prod_hits = Arc::new(AtomicUsize::new(0));
    let saw_user_project = Arc::new(Mutex::new(Vec::<Option<String>>::new()));

    let daily_hits_c = Arc::clone(&daily_hits);
    let mock_daily = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move || {
            let daily_hits = Arc::clone(&daily_hits_c);
            async move {
                daily_hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::INTERNAL_SERVER_ERROR, "unexpected daily hit")
            }
        }),
    );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let prod_hits_c = Arc::clone(&prod_hits);
    let saw_up_c = Arc::clone(&saw_user_project);
    let mock_prod = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move |headers: HeaderMap| {
            let prod_hits = Arc::clone(&prod_hits_c);
            let saw_up = Arc::clone(&saw_up_c);
            async move {
                prod_hits.fetch_add(1, Ordering::SeqCst);
                let up = headers
                    .get("x-goog-user-project")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                saw_up.lock().unwrap().push(up);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"enterprise-model":{"displayName":"Enterprise Model"}}}"#,
                )
            }
        }),
    );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer enterprise-token"),
    );
    headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("org-project-1"),
    );

    let resp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &headers,
            Bytes::from_static(br#"{"entitlement":{"userTier":"ENTERPRISE"}}"#),
        )
        .await
        .expect("enterprise request succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 0);
    assert_eq!(prod_hits.load(Ordering::SeqCst), 1);
    assert_eq!(*saw_user_project.lock().unwrap(), vec![None]);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{prod_addr}").as_str())
    );

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn fetch_available_models_honors_user_agent_auth_method_gcp_adc_and_consumer() {
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    // Unit check boundary parsing first.
    let check_ua = |ua: &str| {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, HeaderValue::from_str(ua).unwrap());
        detect_auth_method_from_headers(&h)
    };
    assert_eq!(check_ua("antigravity/2.34.0 auth_method=gcp"), Some(true));
    assert_eq!(
        check_ua("antigravity/2.34.0 (auth_method=ADC; macos)"),
        Some(true)
    );
    assert_eq!(
        check_ua("antigravity/2.34.0 auth_method=consumer"),
        Some(false)
    );
    assert_eq!(check_ua("antigravity/2.34.0 custom_auth_method=gcp"), None);
    assert_eq!(check_ua("antigravity/2.34.0 auth_method=gcpx"), None);

    let daily_hits = Arc::new(AtomicUsize::new(0));
    let prod_hits = Arc::new(AtomicUsize::new(0));

    let daily_hits_c = Arc::clone(&daily_hits);
    let mock_daily = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move || {
            let daily_hits = Arc::clone(&daily_hits_c);
            async move {
                daily_hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"daily-model":{"displayName":"Daily"}}}"#,
                )
            }
        }),
    );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let prod_hits_c = Arc::clone(&prod_hits);
    let mock_prod = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(move || {
            let prod_hits = Arc::clone(&prod_hits_c);
            async move {
                prod_hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"prod-model":{"displayName":"Prod"}}}"#,
                )
            }
        }),
    );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    // auth_method=gcp -> prod directly (0 daily hits).
    let mut gcp_headers = HeaderMap::new();
    gcp_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer gcp-acct"),
    );
    gcp_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=gcp"),
    );
    let r_gcp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &gcp_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&r_gcp.body).contains("prod-model"));
    assert_eq!(prod_hits.load(Ordering::SeqCst), 1);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 0);

    // auth_method=adc -> prod directly.
    let mut adc_headers = HeaderMap::new();
    adc_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer adc-acct"),
    );
    adc_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=adc"),
    );
    let r_adc = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &adc_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&r_adc.body).contains("prod-model"));
    assert_eq!(prod_hits.load(Ordering::SeqCst), 2);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 0);

    // auth_method=consumer -> daily directly (even though last_resolved_prod is true!).
    let mut consumer_headers = HeaderMap::new();
    consumer_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer consumer-acct"),
    );
    consumer_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=consumer"),
    );
    let r_consumer = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &consumer_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&r_consumer.body).contains("daily-model"));
    assert_eq!(daily_hits.load(Ordering::SeqCst), 1);
    assert_eq!(prod_hits.load(Ordering::SeqCst), 2);

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn load_code_assist_detects_current_tier_uses_gcp_tos_and_gcp_prefix_and_falls_back_prod_to_daily()
 {
    use axum::Router;
    use tokio::net::TcpListener;

    // Pure detection checks for currentTier.usesGcpTos and gcp-* prefixes.
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"currentTier":{"usesGcpTos":true}}"#),
        Some(true)
    );
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"currentTier":{"id":"gcp-standard-tier"}}"#),
        Some(true)
    );
    assert_eq!(
        detect_prod_from_load_code_assist(br#"{"paidTier":{"id":"gcp-ge-1"}}"#),
        Some(true)
    );

    // Prod returns 500 -> loadCodeAssist must fall back to daily and preserve Content-Encoding.
    let mock_prod = Router::new().route(
        "/v1internal:loadCodeAssist",
        axum::routing::post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "prod down") }),
    );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let mock_daily = Router::new().route(
        "/v1internal:loadCodeAssist",
        axum::routing::post(|| async {
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CONTENT_ENCODING, "gzip"),
                ],
                r#"{"currentTier":{"id":"free-tier"}}"#,
            )
        }),
    );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fallback-acct"),
    );

    let resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:loadCodeAssist",
            &headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("prod -> daily fallback succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        resp.headers
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "Content-Encoding must be preserved verbatim on loadCodeAssist pass-through"
    );
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{daily_addr}").as_str())
    );

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn enterprise_403_retries_once_without_user_project_on_metadata_rpcs_only_and_caches_per_account()
 {
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let fetch_attempts = Arc::new(AtomicUsize::new(0));
    let lca_attempts = Arc::new(AtomicUsize::new(0));
    let stream_attempts = Arc::new(AtomicUsize::new(0));
    let stream_seen_user_projects = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let daily_stream_hits = Arc::new(AtomicUsize::new(0));

    let daily_stream_c = Arc::clone(&daily_stream_hits);
    let mock_daily = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            axum::routing::post(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{}}"#,
                )
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            axum::routing::post(move || {
                let daily_stream = Arc::clone(&daily_stream_c);
                async move {
                    daily_stream.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "daily-stream")
                }
            }),
        );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let fetch_attempts_c = Arc::clone(&fetch_attempts);
    let lca_attempts_c = Arc::clone(&lca_attempts);
    let stream_attempts_c = Arc::clone(&stream_attempts);
    let stream_up_c = Arc::clone(&stream_seen_user_projects);
    let mock_prod = Router::new()
        .route(
            "/v1internal:loadCodeAssist",
            axum::routing::post(move |headers: HeaderMap| {
                let lca_attempts = Arc::clone(&lca_attempts_c);
                async move {
                    lca_attempts.fetch_add(1, Ordering::SeqCst);
                    if headers.contains_key("x-goog-user-project") {
                        return (
                            StatusCode::FORBIDDEN,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"error":{"status":"PERMISSION_DENIED"}}"#,
                        );
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"currentTier":{"id":"gcp-ge-enterprise","usesGcpTos":true}}"#,
                    )
                }
            }),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            axum::routing::post(move |headers: HeaderMap| {
                let fetch_attempts = Arc::clone(&fetch_attempts_c);
                async move {
                    fetch_attempts.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let has_up = headers.contains_key("x-goog-user-project");
                    // Enterprise account gets 403 whenever x-goog-user-project is present.
                    if auth == "Bearer ent-403-acct" && has_up {
                        return (
                            StatusCode::FORBIDDEN,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"error":{"status":"PERMISSION_DENIED"}}"#,
                        );
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"models":{"prod-model":{"displayName":"Prod Model"}}}"#,
                    )
                }
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            axum::routing::post(move |headers: HeaderMap| {
                let stream_attempts = Arc::clone(&stream_attempts_c);
                let stream_up = Arc::clone(&stream_up_c);
                async move {
                    stream_attempts.fetch_add(1, Ordering::SeqCst);
                    let up = headers
                        .get("x-goog-user-project")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    stream_up.lock().unwrap().push(up.clone());
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer uncached-403-acct" {
                        // Even on 403 with x-goog-user-project present, generation RPC must NEVER retry!
                        return (StatusCode::FORBIDDEN, "no retry on generation");
                    }
                    (StatusCode::OK, "ok-stream")
                }
            }),
        );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    // 1. Enterprise account hits prod -> 403 -> retries ONCE without x-goog-user-project -> 200.
    let mut ent_headers = HeaderMap::new();
    ent_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer ent-403-acct"),
    );
    ent_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=gcp"),
    );
    ent_headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("billing-proj"),
    );
    let resp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &ent_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("403 retry succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(fetch_attempts.load(Ordering::SeqCst), 2);

    // 2. Subsequent forward_raw for ent-403-acct strips x-goog-user-project on attempt 1!
    let stream_resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &ent_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("cached enterprise stream succeeds");
    assert_eq!(stream_resp.status, StatusCode::OK);
    assert_eq!(stream_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(*stream_seen_user_projects.lock().unwrap(), vec![None]);

    // 3. Separate Workspace account keeps x-goog-user-project intact (per-account isolation!).
    let mut ws_headers = HeaderMap::new();
    ws_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer workspace-acct"),
    );
    ws_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=gcp"),
    );
    ws_headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("ws-proj"),
    );
    let ws_fetch = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &ws_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert_eq!(ws_fetch.status, StatusCode::OK);
    let ws_stream = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &ws_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert_eq!(ws_stream.status, StatusCode::OK);
    assert_eq!(
        *stream_seen_user_projects.lock().unwrap(),
        vec![None, Some("ws-proj".to_string())]
    );

    // 4. Uncached account getting 403 on streamGenerateContent must NEVER retry or fall back to daily!
    let mut no_retry_headers = HeaderMap::new();
    no_retry_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer uncached-403-acct"),
    );
    no_retry_headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.34.0 auth_method=gcp"),
    );
    no_retry_headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("some-proj"),
    );
    let before = stream_attempts.load(Ordering::SeqCst);
    let err_stream = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &no_retry_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert_eq!(err_stream.status, StatusCode::FORBIDDEN);
    assert_eq!(
        stream_attempts.load(Ordering::SeqCst),
        before + 1,
        "generation RPC must execute at most once (zero retries)"
    );
    assert_eq!(
        daily_stream_hits.load(Ordering::SeqCst),
        0,
        "generation RPC must never fall back across hosts"
    );

    // 5. loadCodeAssist also retries ONCE on 403 without x-goog-user-project and caches strip_user_project!
    let mut lca_headers = HeaderMap::new();
    lca_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer ent-lca-acct"),
    );
    lca_headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("org-lca-proj"),
    );
    let lca_resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:loadCodeAssist",
            &lca_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("loadCodeAssist 403 retry succeeds");
    assert_eq!(lca_resp.status, StatusCode::OK);
    assert_eq!(lca_attempts.load(Ordering::SeqCst), 2);
    let lca_stream = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &lca_headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("cached loadCodeAssist enterprise stream succeeds");
    assert_eq!(lca_stream.status, StatusCode::OK);
    assert_eq!(
        stream_seen_user_projects.lock().unwrap().last().cloned(),
        Some(None),
        "loadCodeAssist 403 retry must cache strip_user_project for subsequent forward_raw"
    );

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn per_account_lru_evicts_after_8_entries_and_preserves_last_resolved_prod_on_oauth_refresh()
{
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    // Direct LRU capacity test (8 entries max, evicts least-recently-used).
    let cache = CloudCodeRoutingCache::new();
    let fp = |tok: &str| {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_str(tok).unwrap());
        cache.auth_fingerprint(&h).unwrap()
    };
    for i in 0..8 {
        cache.put(
            fp(&format!("Bearer tok-{i}")),
            AccountRoute {
                use_prod: i % 2 == 0,
                strip_user_project: false,
                authoritative: true,
            },
        );
    }
    // Touch tok-0 so tok-1 becomes LRU.
    assert!(cache.get(fp("Bearer tok-0")).is_some());
    cache.put(
        fp("Bearer tok-8"),
        AccountRoute {
            use_prod: true,
            strip_user_project: true,
            authoritative: true,
        },
    );
    assert!(cache.get(fp("Bearer tok-0")).is_some());
    assert!(
        cache.get(fp("Bearer tok-1")).is_none(),
        "tok-1 should be evicted"
    );
    assert!(cache.get(fp("Bearer tok-8")).is_some());

    // End-to-end OAuth token refresh check:
    // PayGo resolves to prod -> hourly OAuth token rotates -> forward_raw still routes to prod via last_resolved_prod,
    // while a new account's fetchAvailableModels still probes daily first.
    let daily_fetch_hits = Arc::new(AtomicUsize::new(0));
    let daily_stream_hits = Arc::new(AtomicUsize::new(0));
    let prod_stream_hits = Arc::new(AtomicUsize::new(0));

    let df_c = Arc::clone(&daily_fetch_hits);
    let ds_c = Arc::clone(&daily_stream_hits);
    let mock_daily = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            axum::routing::post(move |headers: HeaderMap| {
                let df = Arc::clone(&df_c);
                async move {
                    df.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer personal-pro-new" {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"models":{"pro-model":{"displayName":"Pro"}}}"#,
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"models":{}}"#,
                        )
                    }
                }
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            axum::routing::post(move || {
                let ds = Arc::clone(&ds_c);
                async move {
                    ds.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "daily")
                }
            }),
        );
    let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_srv = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, mock_daily).await;
    });

    let ps_c = Arc::clone(&prod_stream_hits);
    let mock_prod = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            axum::routing::post(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":{"paygo-model":{"displayName":"PayGo"}}}"#,
                )
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            axum::routing::post(move || {
                let ps = Arc::clone(&ps_c);
                async move {
                    ps.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "prod")
                }
            }),
        );
    let prod_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_srv = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, mock_prod).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .expect("auto client");

    // PayGo resolves to prod.
    let mut h1 = HeaderMap::new();
    h1.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer paygo-hour-1"),
    );
    client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &h1,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{prod_addr}").as_str())
    );

    // OAuth token rotates -> forward_raw with new token (no UA auth_method) hits prod via last_resolved_prod.
    let mut h2 = HeaderMap::new();
    h2.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer paygo-hour-2"),
    );
    let r = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &h2,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(prod_stream_hits.load(Ordering::SeqCst), 1);
    assert_eq!(daily_stream_hits.load(Ordering::SeqCst), 0);

    // New personal account fetchAvailableModels still probes daily first (does NOT get stuck on last_resolved_prod).
    let mut h3 = HeaderMap::new();
    h3.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer personal-pro-new"),
    );
    let r3 = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &h3,
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&r3.body).contains("pro-model"));
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{daily_addr}").as_str())
    );
    assert_eq!(daily_fetch_hits.load(Ordering::SeqCst), 2);

    daily_srv.abort();
    prod_srv.abort();
}

#[tokio::test]
async fn allowed_request_headers_forwards_request_reason_and_content_encoding() {
    use axum::Router;
    use tokio::net::TcpListener;

    let seen = Arc::new(Mutex::new((None::<String>, None::<String>)));
    let seen_c = Arc::clone(&seen);
    let mock = Router::new().route(
        "/v1internal:streamGenerateContent",
        axum::routing::post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_c);
            async move {
                let reason = headers
                    .get("x-goog-request-reason")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let ce = headers
                    .get(header::CONTENT_ENCODING)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                *seen.lock().unwrap() = (reason, ce);
                (StatusCode::OK, "ok")
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let client = CloudCodeClient::new(&format!("http://{addr}"), 30).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-goog-request-reason"),
        HeaderValue::from_static("ide-chat"),
    );
    headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));

    let resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent",
            &headers,
            Bytes::from_static(b"raw-compressed"),
        )
        .await
        .unwrap();
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        *seen.lock().unwrap(),
        (Some("ide-chat".to_string()), Some("gzip".to_string()))
    );

    srv.abort();
}

#[tokio::test]
async fn send_buffered_enforces_metadata_timeout() {
    use axum::Router;
    use tokio::net::TcpListener;

    let mock = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            (StatusCode::OK, r#"{"models":{}}"#)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let client = CloudCodeClient::new(&format!("http://{addr}"), 30)
        .unwrap()
        .with_buffered_timeout(Duration::from_millis(100));

    let err = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &HeaderMap::new(),
            Bytes::from_static(b"{}"),
        )
        .await
        .err()
        .expect("slowloris metadata call must time out");
    assert!(
        matches!(err, CloudCodeError::Upstream(ref msg) if msg.contains("timed out")),
        "unexpected error: {err:?}"
    );

    srv.abort();
}

#[cfg(feature = "dev-debug")]
#[tokio::test]
async fn metadata_timeout_preserves_specific_attempt_error() {
    use axum::Router;
    use companion_core::dev_debug::CapturedBodyFormat;
    use companion_providers::dev_debug::{ACTIVE_DEBUG_RECORDER, UpstreamDebugRecorder};
    use tokio::net::TcpListener;

    let mock = Router::new().route(
        "/v1internal:fetchAvailableModels",
        axum::routing::post(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            (StatusCode::OK, r#"{"models":{}}"#)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let client = CloudCodeClient::new(&format!("http://{addr}"), 30)
        .unwrap()
        .with_buffered_timeout(Duration::from_millis(100));
    let recorder = Arc::new(UpstreamDebugRecorder::new());
    let err = ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&recorder), async {
            client
                .forward_fetch_available_models(
                    "/v1internal:fetchAvailableModels",
                    &HeaderMap::new(),
                    Bytes::from_static(b"{}"),
                )
                .await
        })
        .await
        .err()
        .expect("slow metadata call must time out");
    assert!(
        matches!(err, CloudCodeError::Upstream(ref msg) if msg.contains("timed out")),
        "unexpected error: {err:?}"
    );

    let attempts = recorder.snapshot_attempts();
    assert_eq!(attempts.len(), 1);
    assert!(
        attempts[0]
            .request
            .url
            .ends_with("/v1internal:fetchAvailableModels")
    );
    assert_eq!(
        attempts[0].request.body.as_ref().unwrap().format,
        CapturedBodyFormat::Omitted
    );
    assert!(
        attempts[0]
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("cloudcode metadata request timed out after 100ms")),
        "specific per-attempt timeout error must be preserved, got {:?}",
        attempts[0].error
    );

    srv.abort();
}

#[test]
fn is_loopback_url_distinguishes_loopback_from_remote_https() {
    assert!(is_loopback_url("http://127.0.0.1:4141"));
    assert!(is_loopback_url("http://localhost:4141"));
    assert!(is_loopback_url("http://LOCALHOST:4141"));
    assert!(is_loopback_url("http://[::1]:4141"));
    assert!(!is_loopback_url("https://cloudcode-pa.googleapis.com"));
    assert!(!is_loopback_url(
        "https://daily-cloudcode-pa.googleapis.com"
    ));
    assert!(!is_loopback_url("not-a-url"));
}

#[test]
fn merge_available_models_assigns_deterministic_slots_independent_of_default_model_and_adds_neon_xhigh()
 {
    let upstream = json!({
        "models": {
            "custom-existing": {
                "model": "MODEL_PLACEHOLDER_M334",
                "displayName": "Existing Custom"
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();
    let proxy_models = vec![
        "gemini-helium".to_string(),
        "gemini-4-hydrogen".to_string(),
        "gemini-4-argon".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-4-carbon".to_string(),
        "gemini-3.8-flash".to_string(),
        "gemini-4-discovered-zeta".to_string(),
    ];

    let extract_slots = |default_model: &str| -> (Value, HashMap<String, String>) {
        let merged_bytes = merge_available_models(&upstream_bytes, &proxy_models, default_model)
            .expect("merge succeeds");
        let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
        let mut map = HashMap::new();
        for (k, v) in merged["models"].as_object().unwrap() {
            if k.starts_with("companion/") {
                map.insert(k.clone(), v["model"].as_str().unwrap().to_string());
            }
        }
        (merged, map)
    };

    let (m_helium, slots_helium) = extract_slots("gemini-helium");
    let (_, slots_neon) = extract_slots("gemini-4-neon");
    let (_, slots_flash) = extract_slots("gemini-3.8-flash");
    let (_, slots_discovered) = extract_slots("gemini-4-discovered-zeta");

    // All slots must remain 100% identical regardless of default_model ordering!
    assert_eq!(slots_helium, slots_neon);
    assert_eq!(slots_helium, slots_flash);
    assert_eq!(slots_helium, slots_discovered);

    // Every assigned slot must be unique and never reuse upstream M334.
    let unique: HashSet<&String> = slots_helium.values().collect();
    assert_eq!(unique.len(), slots_helium.len());
    assert!(!unique.contains(&"MODEL_PLACEHOLDER_M334".to_string()));
    assert_eq!(
        slots_helium
            .get("companion/gemini-helium-low")
            .map(String::as_str),
        Some("MODEL_PLACEHOLDER_M1000")
    );
    assert_eq!(
        slots_helium
            .get("companion/gemini-4-hydrogen-low")
            .map(String::as_str),
        Some("MODEL_PLACEHOLDER_M335")
    );

    // gemini-4-neon must include XHigh (thinkingLevel: 7).
    let neon_xhigh = &m_helium["models"]["companion/gemini-4-neon-xhigh"];
    assert_eq!(neon_xhigh["thinkingLevel"], 7);
    assert_eq!(
        neon_xhigh["displayName"],
        "Gemini 4 Neon (AI Studio) (XHigh)"
    );
    assert_eq!(
        neon_xhigh["modelUrl"],
        "gemini-api://gemini--gemini-4-neon~exhigh"
    );
}

#[test]
fn detect_auth_method_from_headers_routes_corp_and_paygo_to_prod_and_consumer_to_daily() {
    for ua in [
        "antigravity/2.35.1 (antigravity-client; auth_method=corp)",
        "antigravity/2.35.1 (antigravity-client; auth_method=gcp)",
        "antigravity/2.35.1 (antigravity-client; auth_method=adc)",
        "antigravity/2.35.1 (antigravity-client; auth_method=paygo)",
        "antigravity/2.35.1 (antigravity-client; auth_method=enterprise)",
        "antigravity/2.35.1 (antigravity-client; auth_method=business)",
    ] {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, HeaderValue::from_str(ua).unwrap());
        assert_eq!(
            detect_auth_method_from_headers(&h),
            Some(true),
            "expected prod for {ua}"
        );
    }

    let mut h_consumer = HeaderMap::new();
    h_consumer.insert(
        header::USER_AGENT,
        HeaderValue::from_static("antigravity/2.35.1 (antigravity-client; auth_method=consumer)"),
    );
    assert_eq!(detect_auth_method_from_headers(&h_consumer), Some(false));
}

#[test]
fn merge_available_models_inherits_upstream_compaction_experiments_and_strips_vertex_fields() {
    let upstream = json!({
        "models": {
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M467",
                "displayName": "Gemini 4 Neon (High)",
                "vertexModelId": "gemini-4-neon",
                "maxTokens": 1048576,
                "maxOutputTokens": 65536,
                "tokenizerType": "TOKENIZER_TYPE_GEMINI",
                "supportsCumulativeContext": true,
                "supportsThoughtCirculation": true,
                "supportsDeferredToolLoading": true,
                "promptTemplaterType": "PROMPT_TEMPLATER_TYPE_GEMINI_V2",
                "modelExperimentIds": ["shared_gemini4_checkpointer"],
                "modelExperiments": {
                    "experiments": {
                        "CASCADE_USE_EXPERIMENT_CHECKPOINTER": { "stringValue": "1m-window" }
                    }
                },
                "ignoreExperimentNames": ["legacy_small_window"],
                "tagTitle": "New",
                "disabled": true,
                "isInternal": true
            }
        },
        "sharedModelExperiments": {
            "shared_gemini4_checkpointer": {
                "experiments": {
                    "context-window-options": { "stringValue": "{}" }
                }
            }
        },
        "agentModelSorts": [
            {
                "displayName": "Recommended",
                "groups": [{ "modelIds": ["gemini-4-neon-high"] }]
            }
        ]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();
    let merged_bytes = merge_available_models(
        &upstream_bytes,
        &["gemini-4-neon".to_string(), "gemini-4-new".to_string()],
        "gemini-4-neon",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

    let neon_proxy = &merged["models"]["companion/gemini-4-neon-high"];
    assert_eq!(
        neon_proxy["displayName"],
        "Gemini 4 Neon (AI Studio) (High)"
    );
    assert_eq!(
        neon_proxy["modelUrl"],
        "gemini-api://gemini--gemini-4-neon~ehigh"
    );
    assert_eq!(neon_proxy["apiProvider"], "API_PROVIDER_GOOGLE_GEMINI");
    assert_eq!(neon_proxy["maxTokens"], 1048576);
    assert_eq!(neon_proxy["maxOutputTokens"], 65536);
    assert_eq!(neon_proxy["tokenizerType"], "TOKENIZER_TYPE_GEMINI");
    assert_eq!(neon_proxy["supportsCumulativeContext"], true);
    assert_eq!(neon_proxy["supportsThoughtCirculation"], true);
    assert_eq!(neon_proxy["supportsDeferredToolLoading"], true);
    assert_eq!(
        neon_proxy["promptTemplaterType"],
        "PROMPT_TEMPLATER_TYPE_GEMINI_V2"
    );
    assert_eq!(
        neon_proxy["modelExperimentIds"],
        json!(["shared_gemini4_checkpointer"])
    );
    let checkpointer_raw = neon_proxy["modelExperiments"]["experiments"]
        ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
        .as_str()
        .expect("neon proxy checkpointer stringValue");
    let checkpointer: Value =
        serde_json::from_str(checkpointer_raw).expect("valid neon checkpointer JSON");
    assert_eq!(checkpointer["maxTokenLimit"], 835_584);
    assert_eq!(
        neon_proxy["ignoreExperimentNames"],
        json!(["legacy_small_window"])
    );
    // Upstream-only routing/UI flags must be stripped so the proxy entry routes cleanly.
    assert!(neon_proxy.get("vertexModelId").is_none());
    assert!(neon_proxy.get("tagTitle").is_none());
    assert!(neon_proxy.get("disabled").is_none());
    assert!(neon_proxy.get("isInternal").is_none());

    // Even a newly discovered Gemini 4 model inherits the Gemini 4 checkpointer experiments.
    let new_proxy = &merged["models"]["companion/gemini-4-new-medium"];
    assert_eq!(
        new_proxy["modelExperimentIds"],
        json!(["shared_gemini4_checkpointer"])
    );
    assert_eq!(new_proxy["supportsCumulativeContext"], true);
}

#[tokio::test]
async fn list_experiments_probes_prod_first_with_daily_fallback_and_caches_account_route() {
    use axum::routing::post;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let daily_hits = Arc::new(AtomicUsize::new(0));
    let prod_hits = Arc::new(AtomicUsize::new(0));
    let prod_models_hits = Arc::new(AtomicUsize::new(0));

    let daily_hits_c = Arc::clone(&daily_hits);
    let daily_app = axum::Router::new().route(
        "/v1internal:listExperiments",
        post(move || {
            let hits = Arc::clone(&daily_hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    r#"{"flags":[{"name":"sample-feature-flag","boolValue":true}]}"#,
                )
            }
        }),
    );
    let prod_hits_c = Arc::clone(&prod_hits);
    let prod_models_hits_c = Arc::clone(&prod_models_hits);
    let prod_app = axum::Router::new()
        .route(
            "/v1internal:listExperiments",
            post(move |headers: HeaderMap| {
                let hits = Arc::clone(&prod_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let is_consumer = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.contains("consumer-token"));
                    if is_consumer {
                        (StatusCode::FORBIDDEN, r#"{"error":"use daily"}"#)
                    } else {
                        (
                            StatusCode::OK,
                            r#"{"flags":[{"name":"sample-feature-flag","boolValue":true}]}"#,
                        )
                    }
                }
            }),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            post(move || {
                let hits = Arc::clone(&prod_models_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        r#"{"models":{"gemini-4-neon-high":{"model":"MODEL_PLACEHOLDER_M467"}}}"#,
                    )
                }
            }),
        );

    let daily_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_server = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, daily_app).await;
    });

    let prod_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_server = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, prod_app).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .unwrap();

    let mut paygo_headers = HeaderMap::new();
    paygo_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer paygo-token-1"),
    );
    paygo_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let exp_resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &paygo_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    assert_eq!(exp_resp.status, StatusCode::OK);
    assert_eq!(prod_hits.load(Ordering::SeqCst), 1);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{prod_addr}").as_str())
    );

    // Subsequent fetchAvailableModels for the same PayGo account goes directly to cached prod.
    let models_resp = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &paygo_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    assert_eq!(models_resp.status, StatusCode::OK);
    assert_eq!(prod_models_hits.load(Ordering::SeqCst), 1);

    // Consumer account rejected on prod falls back cleanly to daily and caches daily.
    let mut consumer_headers = HeaderMap::new();
    consumer_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer consumer-token-1"),
    );
    consumer_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let consumer_resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &consumer_headers,
            Bytes::from_static(br#"{}"#),
        )
        .await
        .unwrap();
    assert_eq!(consumer_resp.status, StatusCode::OK);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{daily_addr}").as_str())
    );

    daily_server.abort();
    prod_server.abort();
}

#[test]
fn merge_available_models_orders_proxy_models_from_most_to_least_capable() {
    let upstream = json!({
        "models": {
            "gemini-4-carbon-medium": {
                "model": "MODEL_PLACEHOLDER_M460",
                "displayName": "Gemini 4 Carbon (Medium)"
            }
        },
        "agentModelSorts": [
            {
                "displayName": "Recommended",
                "groups": [{ "modelIds": ["gemini-4-carbon-medium"] }]
            }
        ]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();
    let merged_bytes = merge_available_models(
        &upstream_bytes,
        &[
            "gemini-3.8-flash".to_string(),
            "gemini-4-argon".to_string(),
            "gemini-helium".to_string(),
            "gemini-4-hydrogen".to_string(),
            "gemini-4-neon".to_string(),
            "gemini-4-carbon".to_string(),
        ],
        "gemini-helium",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let model_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();

    // Extract distinct proxy base model order after the upstream model.
    let mut proxy_base_order: Vec<&str> = Vec::new();
    for id in model_ids.iter().skip(1) {
        let base = id
            .strip_prefix("companion/")
            .unwrap()
            .rsplit_once('-')
            .unwrap()
            .0;
        if proxy_base_order.last().copied() != Some(base) {
            proxy_base_order.push(base);
        }
    }
    assert_eq!(
        proxy_base_order,
        vec![
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-helium",
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-3.8-flash",
        ]
    );
}

#[tokio::test]
async fn speculative_daily_fetch_models_never_downgrades_paygo_list_experiments() {
    use axum::routing::post;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    let daily_exp_hits = Arc::new(AtomicUsize::new(0));
    let prod_exp_hits = Arc::new(AtomicUsize::new(0));
    let daily_models_started = Arc::new(Notify::new());
    let allow_daily_models_reply = Arc::new(Notify::new());

    let daily_exp_hits_c = Arc::clone(&daily_exp_hits);
    let daily_models_started_c = Arc::clone(&daily_models_started);
    let allow_daily_models_reply_c = Arc::clone(&allow_daily_models_reply);
    let daily_app = axum::Router::new()
        .route(
            "/v1internal:listExperiments",
            post(move || {
                let hits = Arc::clone(&daily_exp_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        r#"{"flags":[{"name":"sample-feature-flag","boolValue":false}]}"#,
                    )
                }
            }),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            post(move |headers: HeaderMap| {
                let started = Arc::clone(&daily_models_started_c);
                let allow = Arc::clone(&allow_daily_models_reply_c);
                async move {
                    let is_race = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.contains("paygo-race"));
                    if is_race {
                        started.notify_one();
                        allow.notified().await;
                    }
                    (
                        StatusCode::OK,
                        r#"{"models":{"gemini-4-carbon-high":{"model":"MODEL_PLACEHOLDER_M460"}}}"#,
                    )
                }
            }),
        );

    let prod_exp_hits_c = Arc::clone(&prod_exp_hits);
    let prod_app = axum::Router::new()
        .route(
            "/v1internal:listExperiments",
            post(move || {
                let hits = Arc::clone(&prod_exp_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        r#"{"flags":[{"name":"sample-feature-flag","boolValue":true}]}"#,
                    )
                }
            }),
        )
        .route(
            "/v1internal:loadCodeAssist",
            post(move || async {
                (
                    StatusCode::OK,
                    r#"{"currentTier":{"id":"g1-pro-tier","usesGcpTos":false}}"#,
                )
            }),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            post(move || async {
                (
                    StatusCode::OK,
                    r#"{"models":{"gemini-4-carbon-high":{"model":"MODEL_PLACEHOLDER_M460"}}}"#,
                )
            }),
        );

    let daily_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_addr = daily_listener.local_addr().unwrap();
    let daily_server = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, daily_app).await;
    });

    let prod_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_addr = prod_listener.local_addr().unwrap();
    let prod_server = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, prod_app).await;
    });

    let client = CloudCodeClient::new_auto_with_urls(
        &format!("http://{daily_addr}"),
        &format!("http://{prod_addr}"),
        30,
    )
    .unwrap();

    // Case A: Startup race — fetchAvailableModels starts with empty cache (hits daily),
    // listExperiments completes on prod first, then fetchAvailableModels completes on daily.
    // The speculative daily 200 OK must NOT downgrade the PayGo account to daily.
    let mut race_headers = HeaderMap::new();
    race_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer paygo-race-token"),
    );
    race_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let client_clone = client.clone();
    let race_headers_clone = race_headers.clone();
    let fetch_task = tokio::spawn(async move {
        client_clone
            .forward_fetch_available_models(
                "/v1internal:fetchAvailableModels",
                &race_headers_clone,
                Bytes::from_static(br#"{"project":"sample-project"}"#),
            )
            .await
            .unwrap()
    });
    daily_models_started.notified().await;

    let exp1 = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &race_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    assert_eq!(exp1.status, StatusCode::OK);
    assert_eq!(prod_exp_hits.load(Ordering::SeqCst), 1);
    assert_eq!(daily_exp_hits.load(Ordering::SeqCst), 0);

    allow_daily_models_reply.notify_one();
    let _ = fetch_task.await.unwrap();

    // Next 60s listExperiments poll MUST remain on prod (never downgraded to daily).
    let exp2 = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &race_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    assert_eq!(exp2.status, StatusCode::OK);
    assert_eq!(prod_exp_hits.load(Ordering::SeqCst), 2);
    assert_eq!(daily_exp_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(format!("http://{prod_addr}").as_str())
    );

    // Case B: Reverse order — speculative daily fetchAvailableModels completes FIRST,
    // then listExperiments runs. listExperiments must ignore non-authoritative daily
    // and still probe prod first so PayGo keeps official prod experiment flags.
    let mut reverse_headers = HeaderMap::new();
    reverse_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer paygo-reverse-token"),
    );
    reverse_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let _ = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &reverse_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    let exp3 = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &reverse_headers,
            Bytes::from_static(br#"{"project":"sample-project"}"#),
        )
        .await
        .unwrap();
    assert_eq!(exp3.status, StatusCode::OK);
    assert_eq!(prod_exp_hits.load(Ordering::SeqCst), 3);
    assert_eq!(daily_exp_hits.load(Ordering::SeqCst), 0);

    // Case C: Authoritative consumer resolution via loadCodeAssist (usesGcpTos: false)
    // DOES route subsequent listExperiments directly to daily.
    let mut pro_headers = HeaderMap::new();
    pro_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer consumer-pro-token"),
    );
    pro_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let _ = client
        .forward_raw(
            Method::POST,
            "/v1internal:loadCodeAssist",
            &pro_headers,
            Bytes::from_static(br#"{}"#),
        )
        .await
        .unwrap();
    let exp4 = client
        .forward_raw(
            Method::POST,
            "/v1internal:listExperiments",
            &pro_headers,
            Bytes::from_static(br#"{}"#),
        )
        .await
        .unwrap();
    assert_eq!(exp4.status, StatusCode::OK);
    assert_eq!(daily_exp_hits.load(Ordering::SeqCst), 1);
    assert_eq!(prod_exp_hits.load(Ordering::SeqCst), 3);

    daily_server.abort();
    prod_server.abort();
}

#[test]
fn merge_available_models_accepts_gemini_5_and_3_9_with_template_inheritance_and_rejects_bare_gemini_5()
 {
    let upstream = serde_json::to_vec(&json!({
        "models": {
            "gemini-5-pro-high": {
                "model": "MODEL_PLACEHOLDER_M501",
                "displayName": "Gemini 5 Pro (High)",
                "thinkingLevel": 3,
                "supportsCumulativeContext": true,
                "modelExperimentIds": ["exp-gemini-5-checkpointer"]
            }
        },
        "defaultAgentModelId": "gemini-5-pro-high",
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Google AI Pro",
                "modelIds": ["gemini-5-pro-high"]
            }]
        }],
        "groupedModels": {}
    }))
    .unwrap();

    let proxy_models = vec![
        "gemini-5-pro".to_string(),
        "gemini-3.9-pro".to_string(),
        "gemini-5".to_string(),
    ];
    let merged_bytes = merge_available_models(&upstream, &proxy_models, "gemini-5-pro").unwrap();
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().expect("models object");

    // gemini-5-pro & gemini-3.9-pro must be injected; bare gemini-5 must be excluded.
    assert!(
        models.contains_key("companion/gemini-5-pro-high"),
        "expected companion/gemini-5-pro-high in merged models"
    );
    assert!(
        models.contains_key("companion/gemini-3.9-pro-high"),
        "expected companion/gemini-3.9-pro-high in merged models"
    );
    assert!(
        !models
            .keys()
            .any(|k| k == "companion/gemini-5" || k == "companion/gemini-5-high"),
        "bare gemini-5 must not be injected into merged catalog"
    );

    // Verify template inheritance (step 4 fallback via is_supported_gemini_model) worked for
    // gemini-3.9-pro even when upstream only carried a gemini-5-pro-high template.
    let inherited = &models["companion/gemini-3.9-pro-high"];
    assert_eq!(inherited["supportsCumulativeContext"], json!(true));
    assert_eq!(
        inherited["modelExperimentIds"],
        json!(["exp-gemini-5-checkpointer"])
    );
}

#[test]
fn merge_available_models_reserves_default_model_under_slot_pressure_and_sorts_display_order() {
    let make_upstream_with_occupied = |end_slot: u32| -> Vec<u8> {
        let mut models = Map::new();
        for slot in 334..=end_slot {
            models.insert(
                format!("upstream-model-{slot}"),
                json!({
                    "model": format!("MODEL_PLACEHOLDER_M{slot}"),
                    "displayName": format!("Upstream {slot}")
                }),
            );
        }
        serde_json::to_vec(&json!({
            "models": Value::Object(models),
            "agentModelSorts": [{
                "displayName": "Recommended",
                "groups": [{
                    "displayName": "Models",
                    "modelIds": ["upstream-model-334"]
                }]
            }]
        }))
        .unwrap()
    };

    let proxy_models = vec![
        "gemini-4-carbon".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-helium".to_string(),
        "gemini-4-hydrogen".to_string(),
        "gemini-4-argon".to_string(),
        "gemini-3.8-flash".to_string(),
    ];

    let assert_helium_slots = |models: &serde_json::Map<String, Value>| {
        for (suffix, slot) in [
            ("low", "MODEL_PLACEHOLDER_M1000"),
            ("medium", "MODEL_PLACEHOLDER_M1001"),
            ("high", "MODEL_PLACEHOLDER_M1002"),
            ("xhigh", "MODEL_PLACEHOLDER_M1003"),
        ] {
            let key = format!("companion/gemini-helium-{suffix}");
            assert_eq!(
                models
                    .get(&key)
                    .and_then(|v| v.get("model"))
                    .and_then(Value::as_str),
                Some(slot),
                "expected {key} in dedicated Helium band"
            );
        }
    };

    // Subcase 1: 60 occupied slots (M334..=M393, 6 free out of 66), default_model = gemini-3.8-flash.
    // default_model must be reserved first, then gemini-4-carbon fills remaining 3 slots;
    // gemini-helium is admitted independently in M1000..=M1003.
    let upstream_26 = make_upstream_with_occupied(393);
    let merged_bytes =
        merge_available_models(&upstream_26, &proxy_models, "gemini-3.8-flash").unwrap();
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().expect("models object");
    assert_helium_slots(models);
    let expected_subcase1 = [
        "companion/gemini-4-carbon-low",
        "companion/gemini-4-carbon-medium",
        "companion/gemini-4-carbon-high",
        "companion/gemini-helium-low",
        "companion/gemini-helium-medium",
        "companion/gemini-helium-high",
        "companion/gemini-helium-xhigh",
        "companion/gemini-3.8-flash-low",
        "companion/gemini-3.8-flash-medium",
        "companion/gemini-3.8-flash-high",
    ];
    let mut assigned_enums = HashSet::new();
    for key in expected_subcase1 {
        let enum_val = models
            .get(key)
            .and_then(|v| v.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("expected {key} to be injected"));
        if key.contains("gemini-helium") {
            assert!(
                (1000..=1003).any(|n| enum_val == format!("MODEL_PLACEHOLDER_M{n}")),
                "unexpected helium enum {enum_val} for {key}"
            );
        } else {
            assert!(
                (394..=399).any(|n| enum_val == format!("MODEL_PLACEHOLDER_M{n}")),
                "unexpected enum {enum_val} for {key}"
            );
            assert!(
                assigned_enums.insert(enum_val.to_string()),
                "duplicate enum {enum_val}"
            );
        }
    }
    assert_eq!(assigned_enums.len(), 6);
    assert!(!models.contains_key("companion/gemini-4-neon-low"));
    assert!(!models.contains_key("companion/gemini-4-hydrogen-low"));
    assert!(!models.contains_key("companion/gemini-4-argon-low"));

    let sort_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let injected_order: Vec<&str> = sort_ids
        .into_iter()
        .filter(|id| id.starts_with("companion/"))
        .collect();
    assert_eq!(injected_order, expected_subcase1);

    // Subcase 2: 26 occupied slots (6 free), default_model = gemini-4-carbon.
    // 4-variant neon/hydrogen must be skipped via `continue` so 3-variant argon fills
    // the remaining 3 slots, with display order carbon -> helium -> argon.
    let merged2_bytes =
        merge_available_models(&upstream_26, &proxy_models, "gemini-4-carbon").unwrap();
    let merged2: Value = serde_json::from_slice(&merged2_bytes).unwrap();
    let models2 = merged2["models"].as_object().expect("models object");
    assert_helium_slots(models2);
    let expected_subcase2 = [
        "companion/gemini-4-carbon-low",
        "companion/gemini-4-carbon-medium",
        "companion/gemini-4-carbon-high",
        "companion/gemini-helium-low",
        "companion/gemini-helium-medium",
        "companion/gemini-helium-high",
        "companion/gemini-helium-xhigh",
        "companion/gemini-4-argon-low",
        "companion/gemini-4-argon-medium",
        "companion/gemini-4-argon-high",
    ];
    for key in expected_subcase2 {
        assert!(
            models2.contains_key(key),
            "expected {key} to be injected when 4-variant models are skipped"
        );
    }
    assert!(!models2.contains_key("companion/gemini-4-neon-low"));
    assert!(!models2.contains_key("companion/gemini-4-hydrogen-low"));
    assert!(!models2.contains_key("companion/gemini-3.8-flash-low"));
    let injected_order2: Vec<&str> = merged2["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| id.starts_with("companion/"))
        .collect();
    assert_eq!(injected_order2, expected_subcase2);

    // Subcase 3: 63 occupied slots (M334..=M396, 3 free out of 66), default_model = gemini-3.8-flash.
    // Only gemini-3.8-flash-{low,medium,high} fit in M397..=M399; Helium remains M1000..=M1003.
    let upstream_29 = make_upstream_with_occupied(396);
    let merged3_bytes =
        merge_available_models(&upstream_29, &proxy_models, "gemini-3.8-flash").unwrap();
    let merged3: Value = serde_json::from_slice(&merged3_bytes).unwrap();
    let models3 = merged3["models"].as_object().expect("models object");
    assert_helium_slots(models3);
    let injected_keys3: Vec<&str> = models3
        .keys()
        .map(String::as_str)
        .filter(|k| k.starts_with("companion/"))
        .collect();
    assert_eq!(injected_keys3.len(), 7);
    let mut enums3 = HashSet::new();
    for suffix in ["low", "medium", "high"] {
        let key = format!("companion/gemini-3.8-flash-{suffix}");
        let enum_val = models3
            .get(&key)
            .and_then(|v| v.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("expected {key} to be injected"));
        assert!(
            (397..=399).any(|n| enum_val == format!("MODEL_PLACEHOLDER_M{n}")),
            "unexpected enum {enum_val} for {key}"
        );
        assert!(enums3.insert(enum_val.to_string()));
    }
    assert_eq!(enums3.len(), 3);
}

#[test]
fn merge_available_models_inherits_gemini_3_9_template_for_gemini_5_model() {
    let upstream = serde_json::to_vec(&json!({
        "models": {
            "gemini-3.9-pro-high": {
                "model": "MODEL_PLACEHOLDER_M502",
                "displayName": "Gemini 3.9 Pro (High)",
                "thinkingLevel": 3,
                "supportsCumulativeContext": true,
                "modelExperimentIds": ["exp-gemini-39-checkpointer"]
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Google AI Pro",
                "modelIds": ["gemini-3.9-pro-high"]
            }]
        }],
        "groupedModels": {}
    }))
    .unwrap();

    let proxy_models = vec!["gemini-5-alpha".to_string()];
    let merged_bytes = merge_available_models(&upstream, &proxy_models, "gemini-5-alpha").unwrap();
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().expect("models object");
    let inherited = models
        .get("companion/gemini-5-alpha-high")
        .expect("expected companion/gemini-5-alpha-high");
    assert_eq!(inherited["supportsCumulativeContext"], json!(true));
    assert_eq!(
        inherited["modelExperimentIds"],
        json!(["exp-gemini-39-checkpointer"])
    );
}

#[test]
fn validate_cloudcode_path_enforces_rfc3986_percent_decoding_and_preserves_colons() {
    for good in [
        "/v1internal:fetchAvailableModels",
        "/v1internal:streamGenerateContent?alt=sse",
        "/v1internal/foo:bar",
        "/v1internal/foo%2Dbar",
        "/v1internal:loadCodeAssist?$alt=json%3Benum-encoding%3Dint",
    ] {
        assert!(
            validate_cloudcode_path(good).is_ok(),
            "expected {good:?} to be accepted"
        );
    }

    for bad in [
        "/v1internal/%252e%252e/secret",
        "/v1internal/%2",
        "/v1internal/%zz",
        "/v1internal/foo%3bbar",
        "/v1internal/foo;bar",
        "/v1internal/foo%00bar",
        "/v1internal/foo%0d%0abar",
        "/v1internal/foo%20bar",
        "/v1internal/%2e/secret",
        "/v1internal/.",
        "/v1internal:fetchAvailableModels?alt=%2",
        "/v1internal:fetchAvailableModels?alt=%zz",
        "/v1internal:fetchAvailableModels?alt=%00",
    ] {
        assert!(
            validate_cloudcode_path(bad).is_err(),
            "expected {bad:?} to be rejected"
        );
    }
}

#[tokio::test]
async fn cloudcode_transport_errors_strip_upstream_url_and_query() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let client = CloudCodeClient::new(&format!("http://{addr}"), 5).unwrap();
    let headers = HeaderMap::new();

    let fetch_err = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels?secret_token=topsecret123",
            &headers,
            Bytes::from_static(br#"{}"#),
        )
        .await
        .err()
        .expect("expected closed upstream to return Err");
    let raw_err = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?secret_token=topsecret123",
            &headers,
            Bytes::from_static(br#"{}"#),
        )
        .await
        .err()
        .expect("expected closed upstream to return Err");

    for (label, err) in [("fetch", fetch_err), ("raw", raw_err)] {
        let CloudCodeError::Upstream(msg) = err else {
            panic!("expected CloudCodeError::Upstream for {label}, got {err:?}");
        };
        for forbidden in [
            addr.to_string().as_str(),
            "127.0.0.1",
            "secret_token",
            "topsecret123",
            "fetchAvailableModels",
            "streamGenerateContent",
        ] {
            assert!(
                !msg.contains(forbidden),
                "{label} error leaked {forbidden:?} in {msg:?}"
            );
        }
    }
}

#[test]
fn merge_available_models_empty_proxy_models_injects_zero_models_even_with_valid_default_model() {
    let upstream = serde_json::to_vec(&json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3
            }
        },
        "defaultAgentModelId": "gemini-4-carbon-high"
    }))
    .unwrap();

    let merged = merge_available_models(&upstream, &[], "gemini-helium").unwrap();
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().unwrap();
    assert!(
        !models.keys().any(|k| k.starts_with("companion/")),
        "empty enabled_models must inject 0 companion/ models: {models:?}"
    );
    assert!(parsed.get("groupedModels").is_none());
    assert!(parsed.get("agentModelSorts").is_none());
}

#[test]
fn merge_available_models_does_not_force_default_model_when_omitted_from_enabled_models() {
    let upstream = serde_json::to_vec(&json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3
            }
        },
        "defaultAgentModelId": "gemini-4-carbon-high"
    }))
    .unwrap();

    let merged =
        merge_available_models(&upstream, &["gemini-4-carbon".to_string()], "gemini-helium")
            .unwrap();
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let injected: Vec<&String> = parsed["models"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| k.starts_with("companion/"))
        .collect();
    assert_eq!(
        injected.len(),
        3,
        "only Carbon's 3 variants should exist: {injected:?}"
    );
    for suffix in ["low", "medium", "high"] {
        assert!(
            parsed["models"]
                .as_object()
                .unwrap()
                .contains_key(&format!("companion/gemini-4-carbon-{suffix}"))
        );
    }
    assert!(
        !injected.iter().any(|k| k.contains("gemini-helium")),
        "default_model omitted from enabled_models must not be injected: {injected:?}"
    );
}

#[test]
fn merge_available_models_default_enabled_models_use_neon_and_helium_slots() {
    let upstream = serde_json::to_vec(&json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3
            }
        },
        "defaultAgentModelId": "gemini-4-carbon-high",
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "modelIds": ["gemini-4-carbon-high"] }]
        }]
    }))
    .unwrap();

    let enabled = companion_core::default_enabled_gemini_models();
    let merged = merge_available_models(&upstream, &enabled, "gemini-helium").unwrap();
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().unwrap();

    let mut assigned_slots: Vec<String> = models
        .iter()
        .filter(|(k, _)| k.starts_with("companion/"))
        .map(|(_, v)| v["model"].as_str().unwrap().to_string())
        .collect();
    assigned_slots.sort();

    assert_eq!(
        assigned_slots.len(),
        8,
        "default enabled Neon and Helium use 8 slots"
    );
    assert_eq!(
        assigned_slots,
        vec![
            "MODEL_PLACEHOLDER_M1000",
            "MODEL_PLACEHOLDER_M1001",
            "MODEL_PLACEHOLDER_M1002",
            "MODEL_PLACEHOLDER_M1003",
            "MODEL_PLACEHOLDER_M341",
            "MODEL_PLACEHOLDER_M342",
            "MODEL_PLACEHOLDER_M343",
            "MODEL_PLACEHOLDER_M344",
        ]
    );
    for disabled in ["carbon", "hydrogen", "argon", "3.8-flash"] {
        assert!(
            !models
                .keys()
                .any(|k| k.starts_with("companion/") && k.contains(disabled)),
            "disabled curated model {disabled} must not be injected"
        );
    }

    let sort_ids: Vec<&str> = parsed["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| id.starts_with("companion/"))
        .collect();
    assert_eq!(
        sort_ids,
        vec![
            "companion/gemini-4-neon-low",
            "companion/gemini-4-neon-medium",
            "companion/gemini-4-neon-high",
            "companion/gemini-4-neon-xhigh",
            "companion/gemini-helium-low",
            "companion/gemini-helium-medium",
            "companion/gemini-helium-high",
            "companion/gemini-helium-xhigh",
        ]
    );
}

#[test]
fn build_request_headers_reports_sorted_dropped_names_and_respects_overrides() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test"),
    );
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:24141"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("999"));
    headers.insert(
        header::CONNECTION,
        HeaderValue::from_static("keep-alive, x-hop-only"),
    );
    headers.insert(
        HeaderName::from_static("x-hop-only"),
        HeaderValue::from_static("hop"),
    );
    headers.insert(
        HeaderName::from_static("x-sidecar-token"),
        HeaderValue::from_static("sidecar"),
    );
    headers.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
    headers.insert(
        HeaderName::from_static("x-antigravity-csrf-token"),
        HeaderValue::from_static("csrf-ag"),
    );
    headers.insert(
        HeaderName::from_static("x-codeium-csrf-token"),
        HeaderValue::from_static("csrf-codeium"),
    );
    headers.insert(
        HeaderName::from_static("http2-settings"),
        HeaderValue::from_static("AAMAAABkAAQAAP__"),
    );
    headers.insert(
        HeaderName::from_static("x-aicode-account-track"),
        HeaderValue::from_static("consumer"),
    );
    headers.insert(
        HeaderName::from_static("x-z-future-header"),
        HeaderValue::from_static("z"),
    );
    headers.insert(
        HeaderName::from_static("x-a-future-header"),
        HeaderValue::from_static("a"),
    );
    headers.insert(
        HeaderName::from_static("x-m-future-header"),
        HeaderValue::from_static("m"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_bytes(b"\x80bad").expect("raw header bytes"),
    );
    headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_bytes(b"\x80bad").expect("raw header bytes"),
    );
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_bytes(b"\x80bad").expect("raw header bytes"),
    );

    let built = super::routing::build_request_headers(
        &headers,
        super::routing::RequestHeaderPolicy::Allowlist,
        true,
        true,
    );
    assert_eq!(
        built.dropped.unallowlisted,
        vec![
            HeaderName::from_static("x-a-future-header"),
            HeaderName::from_static("x-m-future-header"),
            HeaderName::from_static("x-z-future-header"),
        ],
        "unknown headers must be sorted deterministically and never-forwarded headers excluded"
    );
    assert_eq!(
        built.dropped.invalid_value,
        vec![header::USER_AGENT],
        "overridden/stripped headers must not be reported as invalid-value drops"
    );
    let forwarded_names: Vec<&str> = built.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert!(forwarded_names.contains(&"x-aicode-account-track"));
    assert!(!forwarded_names.contains(&"x-goog-user-project"));
    assert!(!forwarded_names.contains(&"x-hop-only"));
    assert!(!forwarded_names.contains(&"cookie"));
    assert!(!forwarded_names.contains(&"x-sidecar-token"));
    assert!(!forwarded_names.contains(&"x-antigravity-csrf-token"));
    assert!(!forwarded_names.contains(&"x-codeium-csrf-token"));
    assert!(!forwarded_names.contains(&"http2-settings"));
    let accept_encoding: Vec<&str> = built
        .headers
        .iter()
        .filter(|(n, _)| n.as_str() == "accept-encoding")
        .map(|(_, v)| v.to_str().expect("ascii"))
        .collect();
    assert_eq!(accept_encoding, vec!["identity"]);

    let mut benign = HeaderMap::new();
    benign.insert(header::HOST, HeaderValue::from_static("127.0.0.1:24141"));
    benign.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    benign.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
    benign.insert(
        HeaderName::from_static("x-codeium-csrf-token"),
        HeaderValue::from_static("csrf"),
    );
    benign.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test"),
    );
    assert!(
        super::routing::build_request_headers(
            &benign,
            super::routing::RequestHeaderPolicy::Allowlist,
            false,
            false,
        )
        .dropped
        .is_empty(),
        "expected transport/local-only headers must not produce a dropped-header warning"
    );
}

#[test]
fn request_header_policy_uses_passthrough_only_for_official_cloudcode_hosts() {
    let official = super::routing::RequestHeaderPolicy::OfficialFilteredPassthrough;
    let allowlist = super::routing::RequestHeaderPolicy::Allowlist;
    for url in [
        companion_core::CLOUDCODE_DAILY_UPSTREAM_URL,
        companion_core::CLOUDCODE_PROD_UPSTREAM_URL,
        "https://cloudcode-pa.googleapis.com/",
        "https://cloudcode-pa.googleapis.com:443",
        "https://daily-cloudcode-pa.googleapis.com:443/",
    ] {
        assert_eq!(
            super::routing::request_header_policy_for_base_url(url),
            official,
            "expected official CloudCode target {url:?} to use filtered passthrough"
        );
    }
    for url in [
        "http://127.0.0.1:9999",
        "http://cloudcode-pa.googleapis.com",
        "https://cloudcode-pa.googleapis.com:8443",
        "https://cloudcode-pa.googleapis.com/extra",
        "https://daily-cloudcode-pa.googleapis.com.evil.com",
        "https://user@cloudcode-pa.googleapis.com",
        "https://cloudcode-pa.googleapis.com?key=1",
        "https://cloudcode-pa.googleapis.com#frag",
        "https://proxy.example.com",
        "not a url",
    ] {
        assert_eq!(
            super::routing::request_header_policy_for_base_url(url),
            allowlist,
            "expected non-official CloudCode target {url:?} to stay on allowlist"
        );
    }
}

#[test]
fn official_cloudcode_policy_passes_through_unknown_headers_and_strips_hop_by_hop() {
    use super::routing::{RequestHeaderPolicy, build_request_headers};

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test"),
    );
    headers.insert(
        HeaderName::from_static("x-aicode-account-track"),
        HeaderValue::from_static("consumer"),
    );
    headers.insert(
        HeaderName::from_static("x-future-required-header"),
        HeaderValue::from_static("future"),
    );
    headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("en"));
    headers.append(header::ACCEPT_LANGUAGE, HeaderValue::from_static("zh"));
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:24141"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("2"));
    headers.insert(
        header::CONNECTION,
        HeaderValue::from_static("keep-alive, x-hop-only"),
    );
    headers.insert(
        HeaderName::from_static("x-hop-only"),
        HeaderValue::from_static("hop"),
    );
    headers.insert(
        HeaderName::from_static("x-sidecar-token"),
        HeaderValue::from_static("secret"),
    );
    headers.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
    headers.insert(
        HeaderName::from_static("x-antigravity-csrf-token"),
        HeaderValue::from_static("csrf-ag"),
    );
    headers.insert(
        HeaderName::from_static("x-codeium-csrf-token"),
        HeaderValue::from_static("csrf-codeium"),
    );
    headers.insert(
        HeaderName::from_static("http2-settings"),
        HeaderValue::from_static("AAMAAABkAAQAAP__"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, br"),
    );
    headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("billing-proj"),
    );

    let built = build_request_headers(
        &headers,
        RequestHeaderPolicy::OfficialFilteredPassthrough,
        true,
        true,
    );
    assert!(built.dropped.is_empty());
    let names: Vec<&str> = built.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"x-future-required-header"));
    assert!(names.contains(&"x-aicode-account-track"));
    assert!(!names.contains(&"host"));
    assert!(!names.contains(&"content-length"));
    assert!(!names.contains(&"connection"));
    assert!(!names.contains(&"x-hop-only"));
    assert!(!names.contains(&"x-sidecar-token"));
    assert!(!names.contains(&"cookie"));
    assert!(!names.contains(&"x-antigravity-csrf-token"));
    assert!(!names.contains(&"x-codeium-csrf-token"));
    assert!(!names.contains(&"http2-settings"));
    assert!(!names.contains(&"x-goog-user-project"));
    let accept_encoding: Vec<&str> = built
        .headers
        .iter()
        .filter(|(n, _)| n.as_str() == "accept-encoding")
        .map(|(_, v)| v.to_str().expect("ascii"))
        .collect();
    assert_eq!(accept_encoding, vec!["identity"]);
    let langs: Vec<&str> = built
        .headers
        .iter()
        .filter(|(n, _)| n.as_str() == "accept-language")
        .map(|(_, v)| v.to_str().expect("ascii"))
        .collect();
    assert_eq!(langs, vec!["en", "zh"]);

    let allowlisted = build_request_headers(&headers, RequestHeaderPolicy::Allowlist, false, false);
    let names: Vec<&str> = allowlisted
        .headers
        .iter()
        .map(|(n, _)| n.as_str())
        .collect();
    assert!(names.contains(&"x-aicode-account-track"));
    assert!(!names.contains(&"x-future-required-header"));
    assert!(!names.contains(&"x-hop-only"));
    assert!(names.contains(&"x-goog-user-project"));
}

#[tokio::test]
async fn official_filtered_passthrough_wire_forwards_unknown_and_multi_value_headers() {
    use axum::Router;
    use axum::extract::OriginalUri;
    use axum::routing::post;
    use tokio::net::TcpListener;

    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_headers: Arc<Mutex<Vec<HeaderMap>>> = Arc::new(Mutex::new(Vec::new()));
    let fetch_uri = Arc::clone(&captured);
    let fetch_headers = Arc::clone(&captured_headers);
    let stream_uri = Arc::clone(&captured);
    let stream_headers = Arc::clone(&captured_headers);
    let mock = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            post(move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
                let uri_sink = Arc::clone(&fetch_uri);
                let headers_sink = Arc::clone(&fetch_headers);
                async move {
                    uri_sink.lock().unwrap().push(uri.to_string());
                    headers_sink.lock().unwrap().push(headers);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"models":{"gemini-4-neon":{"displayName":"Gemini 4 Neon","model":"gemini-4-neon"}}}"#,
                    )
                }
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            post(move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
                let uri_sink = Arc::clone(&stream_uri);
                let headers_sink = Arc::clone(&stream_headers);
                async move {
                    uri_sink.lock().unwrap().push(uri.to_string());
                    headers_sink.lock().unwrap().push(headers);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {}\n\n",
                    )
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let base = format!("http://{addr}");
    let client = CloudCodeClient::new_auto_with_urls(&base, &base, 30)
        .unwrap()
        .with_header_policy_override(
            super::routing::RequestHeaderPolicy::OfficialFilteredPassthrough,
        );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer enterprise-acct"),
    );
    headers.insert(
        HeaderName::from_static("x-future-required-header"),
        HeaderValue::from_static("future"),
    );
    headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("en"));
    headers.append(header::ACCEPT_LANGUAGE, HeaderValue::from_static("zh"));
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:24141"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("999"));
    headers.insert(
        header::CONNECTION,
        HeaderValue::from_static("keep-alive, x-hop-only"),
    );
    headers.insert(
        HeaderName::from_static("x-hop-only"),
        HeaderValue::from_static("hop"),
    );
    headers.insert(
        HeaderName::from_static("x-sidecar-token"),
        HeaderValue::from_static("sidecar-secret"),
    );
    headers.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
    headers.insert(
        HeaderName::from_static("x-antigravity-csrf-token"),
        HeaderValue::from_static("csrf-ag"),
    );
    headers.insert(
        HeaderName::from_static("x-codeium-csrf-token"),
        HeaderValue::from_static("csrf-codeium"),
    );
    headers.insert(
        HeaderName::from_static("http2-settings"),
        HeaderValue::from_static("AAMAAABkAAQAAP__"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, br"),
    );
    headers.insert(
        HeaderName::from_static("x-goog-user-project"),
        HeaderValue::from_static("billing-proj"),
    );

    let fetch = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &headers,
            Bytes::from_static(br#"{"entitlement":{"userTier":"STANDARD"}}"#),
        )
        .await
        .expect("fetchAvailableModels succeeds");
    assert_eq!(fetch.status, StatusCode::OK);

    let stream = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent?alt=sse",
            &headers,
            Bytes::from_static(br#"{"a":1}"#),
        )
        .await
        .expect("streamGenerateContent succeeds");
    assert_eq!(stream.status, StatusCode::OK);

    let headers_seen = captured_headers.lock().unwrap().clone();
    let uris_seen = captured.lock().unwrap().clone();
    assert_eq!(headers_seen.len(), 2, "uris: {uris_seen:?}");
    assert!(uris_seen[0].starts_with("/v1internal:fetchAvailableModels"));
    assert!(uris_seen[1].starts_with("/v1internal:streamGenerateContent"));

    let fetch_seen = &headers_seen[0];
    assert_eq!(
        fetch_seen
            .get("x-future-required-header")
            .and_then(|v| v.to_str().ok()),
        Some("future")
    );
    let langs: Vec<&str> = fetch_seen
        .get_all("accept-language")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(
        langs,
        vec!["en", "zh"],
        "reqwest must append multi-value headers"
    );
    assert_eq!(
        fetch_seen
            .get("accept-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("identity"),
        "metadata RPC must force identity encoding"
    );
    for name in [
        "x-goog-user-project",
        "cookie",
        "x-sidecar-token",
        "x-antigravity-csrf-token",
        "x-codeium-csrf-token",
        "x-hop-only",
        "http2-settings",
    ] {
        assert!(
            !fetch_seen.contains_key(name),
            "fetchAvailableModels wire request must not carry {name}"
        );
    }
    assert_ne!(
        fetch_seen.get("host").and_then(|v| v.to_str().ok()),
        Some("127.0.0.1:24141")
    );
    assert_ne!(
        fetch_seen
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("999")
    );

    let stream_seen = &headers_seen[1];
    assert_eq!(
        stream_seen
            .get("x-future-required-header")
            .and_then(|v| v.to_str().ok()),
        Some("future")
    );
    let langs: Vec<&str> = stream_seen
        .get_all("accept-language")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(
        langs,
        vec!["en", "zh"],
        "reqwest must append multi-value headers"
    );
    assert_eq!(
        stream_seen
            .get("accept-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip, br"),
        "generation RPC should forward accept-encoding"
    );
    for name in [
        "x-goog-user-project",
        "cookie",
        "x-sidecar-token",
        "x-antigravity-csrf-token",
        "x-codeium-csrf-token",
        "x-hop-only",
        "http2-settings",
    ] {
        assert!(
            !stream_seen.contains_key(name),
            "streamGenerateContent wire request must not carry {name}"
        );
    }
    assert_ne!(
        stream_seen.get("host").and_then(|v| v.to_str().ok()),
        Some("127.0.0.1:24141")
    );
    assert_ne!(
        stream_seen
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("999")
    );

    srv.abort();
}

#[test]
fn copy_safe_response_headers_preserves_multiple_content_encoding_headers() {
    let mut upstream = HeaderMap::new();
    upstream.append(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    upstream.append(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    upstream.append(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );

    let copied = super::routing::copy_safe_response_headers(&upstream);
    let encodings: Vec<&str> = copied
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .map(|v| v.to_str().expect("ascii"))
        .collect();
    assert_eq!(
        encodings,
        vec!["identity", "br"],
        "must preserve all Content-Encoding headers for S4 fidelity"
    );
    assert_eq!(
        copied
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert!(!super::routing::is_uncompressed_content_encoding(&upstream));
    assert!(!super::routing::is_uncompressed_content_encoding(&copied));

    // Non-ASCII Content-Encoding is stripped by copy_safe_response_headers, so
    // is_uncompressed_content_encoding MUST be evaluated on raw upstream headers before filtering.
    let mut non_ascii = HeaderMap::new();
    non_ascii.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_bytes(b"\x80br").expect("raw header bytes"),
    );
    assert!(!super::routing::is_uncompressed_content_encoding(
        &non_ascii
    ));
    assert!(
        super::routing::copy_safe_response_headers(&non_ascii)
            .get(header::CONTENT_ENCODING)
            .is_none()
    );

    // Absent or strictly identity headers are uncompressed.
    let mut identity_only = HeaderMap::new();
    assert!(super::routing::is_uncompressed_content_encoding(
        &identity_only
    ));
    identity_only.append(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("Identity"),
    );
    identity_only.append(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("identity, "),
    );
    assert!(super::routing::is_uncompressed_content_encoding(
        &identity_only
    ));
}

#[test]
fn merge_available_models_multi_provider_allocates_35_slots_with_explicit_codex_metadata() {
    let upstream = json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3,
                "supportsThoughtCirculation": true,
                "modelExperimentIds": ["exp-gemini-only-123"]
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Google AI Pro",
                "modelIds": ["gemini-4-carbon-high"]
            }]
        }],
        "groupedModels": {
            "gemini-4-carbon": {
                "displayName": "Gemini 4 Carbon",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" }
                ]
            }
        }
    });

    let all_gemini: Vec<String> = companion_core::CURATED_GEMINI_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_codex: Vec<String> = companion_core::CURATED_CODEX_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();

    let merged_bytes = merge_available_models_multi_provider(
        &serde_json::to_vec(&upstream).unwrap(),
        &all_gemini,
        "gemini-helium",
        &all_codex,
        "gpt-6.2-sol",
    )
    .expect("merge all 6 gemini + 4 codex");
    let merged: Value = serde_json::from_slice(&merged_bytes).expect("valid json");
    let models = merged["models"].as_object().expect("models");

    // Verify exact slot partition: 17 Gemini (M334..=M350) + 4 Helium (M1000..=M1003) + 14 Codex (M351..=M364) = 35 unique slots.
    let expected_codex_slots = [
        (
            "companion/gpt-6.3-astra-low",
            "MODEL_PLACEHOLDER_M351",
            "GPT-6.3 Astra (Codex) (Low)",
            1,
            1_050_000u64,
        ),
        (
            "companion/gpt-6.3-astra-medium",
            "MODEL_PLACEHOLDER_M352",
            "GPT-6.3 Astra (Codex) (Medium)",
            2,
            1_050_000,
        ),
        (
            "companion/gpt-6.3-astra-high",
            "MODEL_PLACEHOLDER_M353",
            "GPT-6.3 Astra (Codex) (High)",
            3,
            1_050_000,
        ),
        (
            "companion/gpt-6.3-astra-xhigh",
            "MODEL_PLACEHOLDER_M354",
            "GPT-6.3 Astra (Codex) (XHigh)",
            7,
            1_050_000,
        ),
        (
            "companion/gpt-6.2-sol-low",
            "MODEL_PLACEHOLDER_M355",
            "GPT-6.2 Sol (Codex) (Low)",
            1,
            1_050_000,
        ),
        (
            "companion/gpt-6.2-sol-medium",
            "MODEL_PLACEHOLDER_M356",
            "GPT-6.2 Sol (Codex) (Medium)",
            2,
            1_050_000,
        ),
        (
            "companion/gpt-6.2-sol-high",
            "MODEL_PLACEHOLDER_M357",
            "GPT-6.2 Sol (Codex) (High)",
            3,
            1_050_000,
        ),
        (
            "companion/gpt-6.2-sol-xhigh",
            "MODEL_PLACEHOLDER_M358",
            "GPT-6.2 Sol (Codex) (XHigh)",
            7,
            1_050_000,
        ),
        (
            "companion/gpt-6.1-terra-low",
            "MODEL_PLACEHOLDER_M359",
            "GPT-6.1 Terra (Codex) (Low)",
            1,
            1_050_000,
        ),
        (
            "companion/gpt-6.1-terra-medium",
            "MODEL_PLACEHOLDER_M360",
            "GPT-6.1 Terra (Codex) (Medium)",
            2,
            1_050_000,
        ),
        (
            "companion/gpt-6.1-terra-high",
            "MODEL_PLACEHOLDER_M361",
            "GPT-6.1 Terra (Codex) (High)",
            3,
            1_050_000,
        ),
        (
            "companion/gpt-6-luna-low",
            "MODEL_PLACEHOLDER_M362",
            "GPT-6 Luna (Codex) (Low)",
            1,
            1_050_000,
        ),
        (
            "companion/gpt-6-luna-medium",
            "MODEL_PLACEHOLDER_M363",
            "GPT-6 Luna (Codex) (Medium)",
            2,
            1_050_000,
        ),
        (
            "companion/gpt-6-luna-high",
            "MODEL_PLACEHOLDER_M364",
            "GPT-6 Luna (Codex) (High)",
            3,
            1_050_000,
        ),
    ];

    let mut seen_enums = HashSet::new();
    for (id, details) in models {
        if id.starts_with("companion/") {
            let slot = details["model"].as_str().expect("slot string").to_string();
            assert!(
                seen_enums.insert(slot.clone()),
                "duplicate slot {slot} for {id}"
            );
        }
    }
    assert_eq!(
        seen_enums.len(),
        35,
        "17 Gemini + 4 Helium + 14 Codex = 35 slots"
    );
    assert_eq!(
        models["companion/gemini-4-hydrogen-low"]["model"],
        "MODEL_PLACEHOLDER_M334"
    );
    assert_eq!(
        models["companion/gemini-helium-low"]["model"],
        "MODEL_PLACEHOLDER_M1000"
    );
    assert_eq!(
        models["companion/gemini-helium-xhigh"]["model"],
        "MODEL_PLACEHOLDER_M1003"
    );
    assert!(
        !seen_enums.contains("MODEL_PLACEHOLDER_M365"),
        "M365 remains spare"
    );

    for (variant_id, expected_slot, expected_name, expected_level, expected_max_tokens) in
        expected_codex_slots
    {
        let entry = models
            .get(variant_id)
            .unwrap_or_else(|| panic!("missing Codex variant {variant_id}"));
        let (raw_model_id, suffix) = variant_id
            .strip_prefix("companion/")
            .unwrap()
            .rsplit_once('-')
            .unwrap();
        assert_eq!(entry["model"], expected_slot);
        assert_eq!(entry["displayName"], expected_name);
        assert_eq!(
            entry["modelUrl"],
            format!("gemini-api://codex--{raw_model_id}~e{suffix}")
        );
        assert_eq!(entry["maxTokens"], expected_max_tokens);
        assert_eq!(entry["maxOutputTokens"], 128_000);
        assert_eq!(entry["supportsThinking"], true);
        assert_eq!(entry["thinkingLevel"], expected_level);
        assert_eq!(entry["supportsThoughtCirculation"], true);
        assert_eq!(entry["supportsImages"], true);
        assert_eq!(entry["supportsVideo"], false);
        assert_eq!(entry["supportsPdf"], false);
        assert_eq!(
            entry["supportedMimeTypes"],
            json!({
                "text/plain": true,
                "image/png": true,
                "image/jpeg": true,
                "image/webp": true
            })
        );
        assert_eq!(entry["quotaInfo"], json!({ "remainingFraction": 1.0 }));
        assert!(entry.get("modelExperimentIds").is_none());
        let checkpointer_raw = entry["modelExperiments"]["experiments"]
            ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
            .as_str()
            .expect("codex checkpointer stringValue");
        let checkpointer: Value =
            serde_json::from_str(checkpointer_raw).expect("valid checkpointer JSON");
        assert_eq!(checkpointer["maxTokenLimit"], 258_000);
    }

    // Grouped models include Codex base entries with proper display names.
    let grouped = merged["groupedModels"].as_object().expect("groupedModels");
    assert_eq!(
        grouped["companion/gpt-6.3-astra"]["displayName"],
        "GPT-6.3 Astra (Codex)"
    );
    assert_eq!(
        grouped["companion/gpt-6.3-astra"]["supportedThinkingLevels"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        grouped["companion/gpt-6.1-terra"]["supportedThinkingLevels"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn merge_available_models_multi_provider_codex_only_and_slot_pressure_default_reservation() {
    let upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });

    // Codex-only merge injects ONLY enabled Codex models (no Gemini models).
    let codex_only_bytes = merge_available_models_multi_provider(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &["gpt-6.2-astra".to_string(), "gpt-6.2-sol".to_string()],
        "gpt-6.2-sol",
    )
    .expect("codex only merge");
    let codex_only: Value = serde_json::from_slice(&codex_only_bytes).unwrap();
    let model_keys: Vec<&String> = codex_only["models"].as_object().unwrap().keys().collect();
    assert_eq!(model_keys.len(), 8);
    assert!(model_keys.iter().all(|k| k.contains("gpt-6.2-")));

    // Under tight slot pressure (only 8 slots free out of 66), both Gemini default and Codex default are reserved.
    let mut busy_models = Map::new();
    for m in 334..=391 {
        busy_models.insert(
            format!("occupied-{m}"),
            json!({ "model": format!("MODEL_PLACEHOLDER_M{m}") }),
        );
    }
    let tight_upstream = json!({
        "models": busy_models,
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let tight_bytes = merge_available_models_multi_provider(
        &serde_json::to_vec(&tight_upstream).unwrap(),
        &["gemini-4-carbon".to_string(), "gemini-helium".to_string()],
        "gemini-helium",
        &["gpt-6.2-astra".to_string(), "gpt-6.2-sol".to_string()],
        "gpt-6.2-sol",
    )
    .expect("tight merge");
    let tight: Value = serde_json::from_slice(&tight_bytes).unwrap();
    let models = tight["models"].as_object().unwrap();
    assert!(models.contains_key("companion/gemini-helium-high"));
    assert!(models.contains_key("companion/gpt-6.2-sol-high"));
    assert!(models.contains_key("companion/gemini-4-carbon-high"));
    assert!(!models.contains_key("companion/gpt-6.2-astra-high"));
}

#[test]
fn merge_available_models_multi_provider_fallback_codex_sets_computed_compaction_window() {
    let upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });

    let merged_bytes = merge_available_models_multi_provider(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &["gpt-6.3-preview".to_string()],
        "gpt-6.3-preview",
    )
    .expect("fallback codex merge");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let entry = merged["models"]
        .get("companion/gpt-6.3-preview-high")
        .expect("fallback codex high variant");
    assert_eq!(entry["maxTokens"], 272_000);
    assert_eq!(entry["maxOutputTokens"], 128_000);
    assert!(entry.get("modelExperimentIds").is_none());
    let checkpointer_raw = entry["modelExperiments"]["experiments"]
        ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
        .as_str()
        .expect("fallback codex checkpointer stringValue");
    let checkpointer: Value =
        serde_json::from_str(checkpointer_raw).expect("valid fallback checkpointer JSON");
    assert_eq!(checkpointer["maxTokenLimit"], 122_400);
}

#[test]
fn merge_available_models_with_codex_compaction_applies_presets_and_clamps_fallback() {
    let upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();
    let codex_models = vec!["gpt-6.2-sol".to_string(), "gpt-6.3-preview".to_string()];

    for (configured, expected_curated) in [
        (None, 258_000u64),
        (Some(258_000), 258_000),
        (Some(500_000), 500_000),
        (Some(783_700), 783_700),
    ] {
        let merged_bytes = merge_available_models_with_codex_compaction(
            &upstream_bytes,
            &[],
            "",
            &codex_models,
            "gpt-6.2-sol",
            &[],
            "",
            &[],
            &HashMap::new(),
            &[],
            &[],
            &HashMap::new(),
            None,
            configured,
        )
        .expect("merge with codex compaction succeeds");
        let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

        let curated_raw = merged["models"]["companion/gpt-6.2-sol-high"]["modelExperiments"]
            ["experiments"]["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
            .as_str()
            .expect("curated codex checkpointer");
        let curated_ckpt: Value = serde_json::from_str(curated_raw).unwrap();
        assert_eq!(
            curated_ckpt["maxTokenLimit"], expected_curated,
            "curated gpt-6.2-sol maxTokenLimit for configured={configured:?}"
        );

        let fallback_raw = merged["models"]["companion/gpt-6.3-preview-high"]["modelExperiments"]
            ["experiments"]["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
            .as_str()
            .expect("fallback codex checkpointer");
        let fallback_ckpt: Value = serde_json::from_str(fallback_raw).unwrap();
        assert_eq!(
            fallback_ckpt["maxTokenLimit"], 122_400,
            "fallback uncurated codex model must remain clamped to 122_400 for configured={configured:?}"
        );
    }
}

#[test]
fn merge_available_models_overrides_gemini_checkpointer_across_shared_variants_and_empty_upstream()
{
    // 1. Upstream Neon with 512K base + 512K /sync shared variant + context-window_512K option
    //    + ignoreExperimentNames attempting to suppress CASCADE_USE_EXPERIMENT_CHECKPOINTER.
    let upstream = json!({
        "models": {
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M467",
                "displayName": "Gemini 4 Neon (High)",
                "maxTokens": 1048576,
                "maxOutputTokens": 65536,
                "modelExperimentIds": ["shared_gemini4_checkpointer"],
                "modelExperiments": {
                    "experiments": {
                        "CASCADE_USE_EXPERIMENT_CHECKPOINTER": {
                            "stringValue": "{\"maxTokenLimit\":512000,\"maxOverheadRatio\":0.15}"
                        },
                        "unrelated-exp": { "boolValue": true }
                    }
                },
                "ignoreExperimentNames": [
                    "CASCADE_USE_EXPERIMENT_CHECKPOINTER",
                    "legacy_small_window"
                ]
            }
        },
        "sharedModelExperiments": {
            "shared_gemini4_checkpointer": {
                "experiments": {
                    "CASCADE_USE_EXPERIMENT_CHECKPOINTER/sync": {
                        "stringValue": "{\"maxTokenLimit\":512000,\"enableFallback\":true}"
                    },
                    "CASCADE_USE_EXPERIMENT_CHECKPOINTER/context-window_512K": {
                        "stringValue": "{\"maxTokenLimit\":512000}"
                    },
                    "context-window-options": { "stringValue": "{\"options\":[{\"name\":\"512K\"}]}" }
                }
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "modelIds": ["gemini-4-neon-high"] }]
        }]
    });

    let merged_bytes = merge_available_models(
        &serde_json::to_vec(&upstream).unwrap(),
        &["gemini-4-neon".to_string()],
        "gemini-4-neon",
    )
    .expect("gemini merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let neon = &merged["models"]["companion/gemini-4-neon-high"];
    let exps = neon["modelExperiments"]["experiments"]
        .as_object()
        .expect("modelExperiments.experiments object");

    // Base checkpointer overridden to 835,584 while preserving extra fields.
    let base_ckpt: Value = serde_json::from_str(
        exps["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
            .as_str()
            .expect("base checkpointer stringValue"),
    )
    .expect("valid base checkpointer JSON");
    assert_eq!(base_ckpt["maxTokenLimit"], 835_584);
    assert_eq!(base_ckpt["maxOverheadRatio"], 0.15);

    // Shared `/sync` checkpointer variant overridden on modelExperiments too, preserving extra fields.
    let sync_ckpt: Value = serde_json::from_str(
        exps["CASCADE_USE_EXPERIMENT_CHECKPOINTER/sync"]["stringValue"]
            .as_str()
            .expect("sync checkpointer stringValue"),
    )
    .expect("valid sync checkpointer JSON");
    assert_eq!(sync_ckpt["maxTokenLimit"], 835_584);
    assert_eq!(sync_ckpt["enableFallback"], true);

    // User-selectable `context-window_*` variant is not clobbered, and unrelated experiments remain.
    assert!(!exps.contains_key("CASCADE_USE_EXPERIMENT_CHECKPOINTER/context-window_512K"));
    assert_eq!(exps["unrelated-exp"]["boolValue"], true);

    // `CASCADE_USE_EXPERIMENT_CHECKPOINTER` is scrubbed from `ignoreExperimentNames`, others kept.
    assert_eq!(
        neon["ignoreExperimentNames"],
        json!(["legacy_small_window"])
    );

    // 2. Empty upstream (no template at all) still gets 835,584 instead of falling back to 256K.
    let empty_upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let empty_merged_bytes = merge_available_models(
        &serde_json::to_vec(&empty_upstream).unwrap(),
        &["gemini-4-neon".to_string()],
        "gemini-4-neon",
    )
    .expect("empty upstream gemini merge succeeds");
    let empty_merged: Value = serde_json::from_slice(&empty_merged_bytes).unwrap();
    let empty_neon = &empty_merged["models"]["companion/gemini-4-neon-high"];
    assert_eq!(empty_neon["maxTokens"], 1_048_576);
    assert_eq!(empty_neon["maxOutputTokens"], 65_536);
    let empty_ckpt: Value = serde_json::from_str(
        empty_neon["modelExperiments"]["experiments"]["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]
            ["stringValue"]
            .as_str()
            .expect("empty upstream checkpointer stringValue"),
    )
    .expect("valid empty upstream checkpointer JSON");
    assert_eq!(empty_ckpt["maxTokenLimit"], 835_584);
}

#[test]
fn merge_available_models_removes_snake_case_max_token_limit_and_clamps_token_threshold() {
    let upstream = json!({
        "models": {
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M467",
                "displayName": "Gemini 4 Neon (High)",
                "maxTokens": 1048576,
                "maxOutputTokens": 65536,
                "modelExperimentIds": ["shared_gemini4_checkpointer"],
                "modelExperiments": {
                    "experiments": {
                        "CASCADE_USE_EXPERIMENT_CHECKPOINTER": {
                            "stringValue": "{\"max_token_limit\":\"512000\",\"token_threshold\":\"840000\",\"max_overhead_ratio\":\"0.15\"}"
                        }
                    }
                }
            }
        },
        "sharedModelExperiments": {
            "shared_gemini4_checkpointer": {
                "experiments": {
                    "CASCADE_USE_EXPERIMENT_CHECKPOINTER/sync": {
                        "stringValue": "{\"max_token_limit\":\"512000\",\"is_sync\":true}"
                    }
                }
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "modelIds": ["gemini-4-neon-high"] }]
        }]
    });

    let merged_bytes = merge_available_models(
        &serde_json::to_vec(&upstream).unwrap(),
        &["gemini-4-neon".to_string()],
        "gemini-4-neon",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let exps = merged["models"]["companion/gemini-4-neon-high"]["modelExperiments"]["experiments"]
        .as_object()
        .expect("experiments object");

    let base: Value = serde_json::from_str(
        exps["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(base["maxTokenLimit"], 835_584);
    assert!(
        base.get("max_token_limit").is_none(),
        "snake_case max_token_limit must be removed to avoid protojson duplicate-field error"
    );
    assert_eq!(base["max_overhead_ratio"], "0.15");
    assert_eq!(base["token_threshold"], 835_584);

    let sync: Value = serde_json::from_str(
        exps["CASCADE_USE_EXPERIMENT_CHECKPOINTER/sync"]["stringValue"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sync["maxTokenLimit"], 835_584);
    assert!(
        sync.get("max_token_limit").is_none(),
        "snake_case max_token_limit must be removed on /sync variant too"
    );
    assert_eq!(sync["is_sync"], true);
}

#[test]
fn merge_available_models_caps_ai_studio_gemini_max_output_tokens_at_64k() {
    let upstream = json!({
        "models": {
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M467",
                "displayName": "Gemini 4 Neon (High)",
                "maxTokens": 1048576,
                "maxOutputTokens": 262144
            },
            "gemini-3.8-flash-high": {
                "model": "MODEL_PLACEHOLDER_M468",
                "displayName": "Gemini 3.8 Flash (High)",
                "maxTokens": 1048576,
                "maxOutputTokens": 32768
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "modelIds": ["gemini-4-neon-high", "gemini-3.8-flash-high"] }]
        }]
    });

    let merged_bytes = merge_available_models(
        &serde_json::to_vec(&upstream).unwrap(),
        &["gemini-4-neon".to_string(), "gemini-3.8-flash".to_string()],
        "gemini-4-neon",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

    // Upstream 262,144 (long-decode) is capped to AI Studio's 65,536 streaming limit,
    // yielding the 835,584 (~836K) compaction window instead of 668,467.
    let neon = &merged["models"]["companion/gemini-4-neon-high"];
    assert_eq!(neon["maxTokens"], 1_048_576);
    assert_eq!(neon["maxOutputTokens"], 65_536);
    let neon_ckpt: Value = serde_json::from_str(
        neon["modelExperiments"]["experiments"]["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]
            ["stringValue"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(neon_ckpt["maxTokenLimit"], 835_584);

    // Smaller upstream maxOutputTokens (32,768) is preserved and not inflated.
    let flash = &merged["models"]["companion/gemini-3.8-flash-high"];
    assert_eq!(flash["maxOutputTokens"], 32_768);
}

#[test]
fn merge_available_models_all_providers_pins_ollama_effort_variants_m365_to_m392_and_preserves_m334_to_m376()
 {
    let upstream = json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3,
                "supportsThoughtCirculation": true,
                "modelExperimentIds": ["exp-gemini-only-123"]
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Google AI Pro",
                "modelIds": ["gemini-4-carbon-high"]
            }]
        }],
        "groupedModels": {
            "gemini-4-carbon": {
                "displayName": "Gemini 4 Carbon",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" }
                ]
            }
        }
    });

    let all_gemini: Vec<String> = companion_core::CURATED_GEMINI_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_codex: Vec<String> = companion_core::CURATED_CODEX_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_ollama: Vec<String> = companion_core::CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();

    let merged_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&upstream).unwrap(),
        &all_gemini,
        "gemini-helium",
        &all_codex,
        "gpt-6.2-sol",
        &all_ollama,
        "kimi-k3.1-pro",
    )
    .expect("merge all 6 gemini + 4 codex + 12 ollama");
    let merged: Value = serde_json::from_slice(&merged_bytes).expect("valid json");
    let models = merged["models"].as_object().expect("models");

    let mut seen_enums = HashSet::new();
    for (id, details) in models {
        if id.starts_with("companion/") {
            let slot = details["model"].as_str().expect("slot string").to_string();
            assert!(
                seen_enums.insert(slot.clone()),
                "duplicate slot {slot} for {id}"
            );
        }
    }
    assert_eq!(
        seen_enums.len(),
        70,
        "17 Gemini + 4 Helium + 14 Codex + 12 Ollama base/default + 16 Ollama extra effort + 3 Ollama Bool Off + 4 Ollama Levels Off = 70 slots"
    );

    // Gemini M334..=M350, Helium M1000..=M1003, and Codex M351..=M364 remain untouched.
    assert_eq!(
        models["companion/gemini-4-hydrogen-low"]["model"],
        "MODEL_PLACEHOLDER_M334"
    );
    assert_eq!(
        models["companion/gemini-helium-low"]["model"],
        "MODEL_PLACEHOLDER_M1000"
    );
    assert_eq!(
        models["companion/gemini-helium-xhigh"]["model"],
        "MODEL_PLACEHOLDER_M1003"
    );
    assert_eq!(
        models["companion/gpt-6.3-astra-low"]["model"],
        "MODEL_PLACEHOLDER_M351"
    );
    assert_eq!(
        models["companion/gpt-6-luna-high"]["model"],
        "MODEL_PLACEHOLDER_M364"
    );

    // M365..=M376 remain pinned to each curated Ollama model's default effort variant (On for Bool, base for None).
    let expected_m365_to_m376 = [
        ("companion/kimi-k3.1-pro-max", "MODEL_PLACEHOLDER_M365"),
        ("companion/glm-5.3-max", "MODEL_PLACEHOLDER_M366"),
        (
            "companion/deepseek-v4-pro:0813-low",
            "MODEL_PLACEHOLDER_M367",
        ),
        ("companion/hy4-on", "MODEL_PLACEHOLDER_M368"),
        ("companion/muse-spark-open-xhigh", "MODEL_PLACEHOLDER_M369"),
        ("companion/mimo-v2.6-pro-on", "MODEL_PLACEHOLDER_M370"),
        ("companion/mistral-large-4", "MODEL_PLACEHOLDER_M371"),
        (
            "companion/deepseek-v4.1-flash-high",
            "MODEL_PLACEHOLDER_M372",
        ),
        ("companion/glm-5.3-flash-max", "MODEL_PLACEHOLDER_M373"),
        ("companion/minimax-m3.1-flash", "MODEL_PLACEHOLDER_M374"),
        ("companion/gemma4:31b-on", "MODEL_PLACEHOLDER_M375"),
        ("companion/gpt-oss:120b-medium", "MODEL_PLACEHOLDER_M376"),
    ];
    for (key, slot) in expected_m365_to_m376 {
        assert_eq!(
            models[key]["model"], slot,
            "default/base Ollama slot shifted for {key}"
        );
    }

    // M377..=M392 pin all 16 non-default effort variants; M393..=M395 pin Bool Off variants.
    let expected_m377_to_m395 = [
        ("companion/kimi-k3.1-pro-low", "MODEL_PLACEHOLDER_M377"),
        ("companion/kimi-k3.1-pro-medium", "MODEL_PLACEHOLDER_M378"),
        ("companion/kimi-k3.1-pro-high", "MODEL_PLACEHOLDER_M379"),
        ("companion/glm-5.3-low", "MODEL_PLACEHOLDER_M380"),
        ("companion/glm-5.3-high", "MODEL_PLACEHOLDER_M381"),
        (
            "companion/deepseek-v4-pro:0813-high",
            "MODEL_PLACEHOLDER_M382",
        ),
        (
            "companion/deepseek-v4-pro:0813-max",
            "MODEL_PLACEHOLDER_M383",
        ),
        ("companion/muse-spark-open-low", "MODEL_PLACEHOLDER_M384"),
        ("companion/muse-spark-open-medium", "MODEL_PLACEHOLDER_M385"),
        ("companion/muse-spark-open-high", "MODEL_PLACEHOLDER_M386"),
        (
            "companion/deepseek-v4.1-flash-low",
            "MODEL_PLACEHOLDER_M387",
        ),
        (
            "companion/deepseek-v4.1-flash-max",
            "MODEL_PLACEHOLDER_M388",
        ),
        ("companion/glm-5.3-flash-low", "MODEL_PLACEHOLDER_M389"),
        ("companion/glm-5.3-flash-high", "MODEL_PLACEHOLDER_M390"),
        ("companion/gpt-oss:120b-low", "MODEL_PLACEHOLDER_M391"),
        ("companion/gpt-oss:120b-high", "MODEL_PLACEHOLDER_M392"),
        ("companion/hy4-off", "MODEL_PLACEHOLDER_M393"),
        ("companion/mimo-v2.6-pro-off", "MODEL_PLACEHOLDER_M394"),
        ("companion/gemma4:31b-off", "MODEL_PLACEHOLDER_M395"),
    ];
    for (key, slot) in expected_m377_to_m395 {
        assert_eq!(
            models[key]["model"], slot,
            "extra Ollama effort/toggle slot shifted for {key}"
        );
    }

    // M1100..=M1103 pin the 4 curated Ollama Cloud Levels { allow_disable: true } Off variants.
    let expected_m1100_to_m1103 = [
        ("companion/kimi-k3.1-pro-off", "MODEL_PLACEHOLDER_M1100"),
        (
            "companion/deepseek-v4.1-flash-off",
            "MODEL_PLACEHOLDER_M1101",
        ),
        (
            "companion/deepseek-v4-pro:0813-off",
            "MODEL_PLACEHOLDER_M1102",
        ),
        ("companion/muse-spark-open-off", "MODEL_PLACEHOLDER_M1103"),
    ];
    for (key, slot) in expected_m1100_to_m1103 {
        assert_eq!(
            models[key]["model"], slot,
            "Ollama Levels Off slot shifted for {key}"
        );
        assert_eq!(models[key]["supportsThinking"], false, "{key}");
        assert!(models[key].get("thinkingLevel").is_none(), "{key}");
        assert!(
            models[key].get("supportsThoughtCirculation").is_none(),
            "{key}"
        );
    }

    let effort_label_for = |suffix: &str| -> (&'static str, &'static str, Option<i32>) {
        match suffix {
            "off" => ("Off", "Off", None),
            "low" => ("Low", "Low", Some(1)),
            "medium" => ("Medium", "Medium", Some(2)),
            "high" => ("High", "High", Some(3)),
            "max" => ("Max", "Max", Some(6)),
            "xhigh" => ("XHigh", "Extra", Some(7)),
            other => panic!("unexpected effort suffix {other}"),
        }
    };

    for curated in companion_core::CURATED_OLLAMA_MODELS {
        let base_key = format!("companion/{}", curated.id);
        match curated.thinking {
            companion_core::OllamaThinkingSupport::Levels {
                values,
                default,
                allow_disable,
            } => {
                assert!(
                    !models.contains_key(&base_key),
                    "Levels model {base_key} must emit effort variants instead of bare key"
                );
                let expected_suffixes: Vec<&str> = if allow_disable {
                    std::iter::once("off")
                        .chain(values.iter().copied())
                        .collect()
                } else {
                    values.to_vec()
                };
                let variants = ollama_variants_for_model(curated.id);
                assert_eq!(variants.len(), expected_suffixes.len());
                let group = merged["groupedModels"]
                    .get(&base_key)
                    .unwrap_or_else(|| panic!("missing groupedModels entry for {base_key}"));
                assert_eq!(
                    group["displayName"],
                    format!("{} (Ollama)", curated.display_name)
                );
                assert_eq!(
                    group["defaultThinkingSuffix"], default,
                    "unexpected defaultThinkingSuffix for {base_key}"
                );
                let supported_levels = group["supportedThinkingLevels"]
                    .as_array()
                    .expect("supportedThinkingLevels");
                assert_eq!(supported_levels.len(), expected_suffixes.len());

                for (idx, suffix) in expected_suffixes.iter().enumerate() {
                    let (label_effort, grouped_name, thinking_level) = effort_label_for(suffix);
                    assert_eq!(variants[idx].suffix, *suffix);
                    assert_eq!(
                        supported_levels[idx],
                        json!({
                            "thinkingSuffix": suffix,
                            "thinkingDisplayName": grouped_name
                        })
                    );
                    let variant_key = format!("{base_key}-{suffix}");
                    let entry = models
                        .get(&variant_key)
                        .unwrap_or_else(|| panic!("missing Ollama variant {variant_key}"));
                    assert_eq!(
                        entry["displayName"],
                        format!("{} (Ollama) ({label_effort})", curated.display_name)
                    );
                    assert_eq!(
                        entry["modelUrl"],
                        format!(
                            "gemini-api://ollama--{}~e{suffix}",
                            curated.id.replace(':', "~c")
                        )
                    );
                    assert_eq!(entry["maxTokens"], curated.context_window);
                    assert_eq!(entry["maxOutputTokens"], curated.max_output_tokens);
                    let expected_thinking = *suffix != "off";
                    assert_eq!(entry["supportsThinking"], expected_thinking);
                    assert_eq!(
                        entry.get("thinkingLevel").and_then(Value::as_i64),
                        thinking_level.map(i64::from)
                    );
                    if expected_thinking {
                        assert_eq!(entry["supportsThoughtCirculation"], true);
                    } else {
                        assert!(entry.get("supportsThoughtCirculation").is_none());
                    }
                    assert_eq!(entry["supportsImages"], curated.supports_vision);
                    assert_eq!(entry["supportsVideo"], false);
                    assert_eq!(entry["supportsPdf"], false);
                    assert_eq!(entry["apiProvider"], "API_PROVIDER_GOOGLE_GEMINI");
                    assert_eq!(entry["modelProvider"], "MODEL_PROVIDER_GOOGLE");
                    assert_eq!(entry["toolFormatterType"], "TOOL_FORMATTER_TYPE_NONE");
                    assert!(entry.get("modelExperimentIds").is_none());
                    let checkpointer_raw = entry["modelExperiments"]["experiments"]
                        ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
                        .as_str()
                        .expect("ollama checkpointer stringValue");
                    let checkpointer: Value =
                        serde_json::from_str(checkpointer_raw).expect("valid checkpointer JSON");
                    assert_eq!(checkpointer["maxTokenLimit"], curated.compaction_window);
                }
            }
            companion_core::OllamaThinkingSupport::Bool { default } => {
                assert!(
                    !models.contains_key(&base_key),
                    "Bool model {base_key} must emit -off/-on variants instead of bare key"
                );
                let variants = ollama_variants_for_model(curated.id);
                assert_eq!(variants.len(), 2);
                let group = merged["groupedModels"]
                    .get(&base_key)
                    .unwrap_or_else(|| panic!("missing Bool groupedModels entry for {base_key}"));
                assert_eq!(
                    group["displayName"],
                    format!("{} (Ollama)", curated.display_name)
                );
                assert_eq!(
                    group["defaultThinkingSuffix"],
                    if default { "on" } else { "off" }
                );
                assert_eq!(
                    group["supportedThinkingLevels"],
                    json!([
                        { "thinkingSuffix": "off", "thinkingDisplayName": "Off" },
                        { "thinkingSuffix": "on", "thinkingDisplayName": "On" }
                    ])
                );

                let off_entry = models
                    .get(&format!("{base_key}-off"))
                    .unwrap_or_else(|| panic!("missing Bool Off entry {base_key}-off"));
                assert_eq!(
                    off_entry["displayName"],
                    format!("{} (Ollama) (Off)", curated.display_name)
                );
                assert_eq!(
                    off_entry["modelUrl"],
                    format!(
                        "gemini-api://ollama--{}~eoff",
                        curated.id.replace(':', "~c")
                    )
                );
                assert_eq!(off_entry["supportsThinking"], false);
                assert!(off_entry.get("thinkingLevel").is_none());
                assert!(off_entry.get("supportsThoughtCirculation").is_none());

                let on_entry = models
                    .get(&format!("{base_key}-on"))
                    .unwrap_or_else(|| panic!("missing Bool On entry {base_key}-on"));
                assert_eq!(
                    on_entry["displayName"],
                    format!("{} (Ollama) (On)", curated.display_name)
                );
                assert_eq!(
                    on_entry["modelUrl"],
                    format!("gemini-api://ollama--{}~eon", curated.id.replace(':', "~c"))
                );
                assert_eq!(on_entry["supportsThinking"], true);
                assert!(on_entry.get("thinkingLevel").is_none());
                assert_eq!(on_entry["supportsThoughtCirculation"], true);
            }
            companion_core::OllamaThinkingSupport::None => {
                assert!(ollama_variants_for_model(curated.id).is_empty());
                let entry = models
                    .get(&base_key)
                    .unwrap_or_else(|| panic!("missing None Ollama entry {base_key}"));
                assert_eq!(
                    entry["displayName"],
                    format!("{} (Ollama)", curated.display_name)
                );
                assert_eq!(entry["supportsThinking"], false);
                assert!(entry.get("thinkingLevel").is_none());
                assert!(entry.get("supportsThoughtCirculation").is_none());
                assert!(merged["groupedModels"].get(&base_key).is_none());
            }
        }
    }

    let sort_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(sort_ids.contains(&"companion/gemma4:31b-off"));
    assert!(sort_ids.contains(&"companion/gemma4:31b-on"));
    assert!(sort_ids.contains(&"companion/kimi-k3.1-pro-max"));
    assert!(sort_ids.contains(&"companion/muse-spark-open-xhigh"));
    assert!(sort_ids.contains(&"companion/gpt-oss:120b-medium"));
}

#[test]
fn merge_available_models_all_providers_maps_dynamic_ollama_to_m396_plus_and_reserves_default_under_pressure()
 {
    // 1. Dynamic non-curated Ollama model maps deterministically into M396..=M399.
    let empty_upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let dyn_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&empty_upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &["qwen3.5:32b".to_string()],
        "qwen3.5:32b",
    )
    .expect("dynamic ollama merge");
    let dyn_merged: Value = serde_json::from_slice(&dyn_bytes).unwrap();
    let dyn_entry = &dyn_merged["models"]["companion/qwen3.5:32b"];
    let dyn_slot = dyn_entry["model"].as_str().expect("slot");
    let slot_num: u32 = dyn_slot
        .strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (396..=399).contains(&slot_num),
        "dynamic Ollama model must map into M396..=M399, got {dyn_slot}"
    );
    assert_eq!(
        dyn_entry["maxTokens"],
        companion_core::FALLBACK_OLLAMA_CONTEXT_WINDOW
    );
    assert_eq!(
        dyn_entry["maxOutputTokens"],
        companion_core::FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS
    );
    assert_eq!(dyn_entry["supportsThinking"], false);
    assert!(dyn_entry.get("supportsThoughtCirculation").is_none());
    assert_eq!(dyn_entry["supportsImages"], false);
    assert_eq!(dyn_entry["modelUrl"], "gemini-api://ollama--qwen3.5~c32b");

    // 2. Slot pressure: 60 occupied slots (M334..=M393, 6 free) reserves ollama_default_model
    // (gemma4:31b = 2 slots: -off/-on) + glm-5.3 (3 slots, alphabetically before kimi-k3.1-pro),
    // dropping kimi-k3.1-pro (4 slots).
    let mut busy_models = Map::new();
    for m in 334..=393 {
        busy_models.insert(
            format!("occupied-{m}"),
            json!({ "model": format!("MODEL_PLACEHOLDER_M{m}") }),
        );
    }
    let tight_upstream = json!({
        "models": busy_models,
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let tight_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&tight_upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[
            "kimi-k3.1-pro".to_string(),
            "glm-5.3".to_string(),
            "gemma4:31b".to_string(),
        ],
        "gemma4:31b",
    )
    .expect("tight ollama merge");
    let tight: Value = serde_json::from_slice(&tight_bytes).unwrap();
    let tight_models = tight["models"].as_object().unwrap();
    assert!(tight_models.contains_key("companion/gemma4:31b-on"));
    assert!(tight_models.contains_key("companion/gemma4:31b-off"));
    assert!(tight_models.contains_key("companion/glm-5.3-max"));
    assert!(tight_models.contains_key("companion/glm-5.3-low"));
    assert!(!tight_models.contains_key("companion/kimi-k3.1-pro-max"));
}

fn parse_hex_rgb(hex: &str) -> (u8, u8, u8) {
    let digits = hex
        .strip_prefix('#')
        .unwrap_or_else(|| panic!("expected #RRGGBB hex color, got {hex:?}"));
    assert_eq!(digits.len(), 6, "expected 6-digit hex color, got {hex:?}");
    let r = u8::from_str_radix(&digits[0..2], 16).expect("valid red hex");
    let g = u8::from_str_radix(&digits[2..4], 16).expect("valid green hex");
    let b = u8::from_str_radix(&digits[4..6], 16).expect("valid blue hex");
    (r, g, b)
}

fn relative_luminance(hex: &str) -> f64 {
    let (r, g, b) = parse_hex_rgb(hex);
    let linear = |channel: u8| -> f64 {
        let srgb = f64::from(channel) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn wcag_contrast_ratio(hex_a: &str, hex_b: &str) -> f64 {
    let lum_a = relative_luminance(hex_a);
    let lum_b = relative_luminance(hex_b);
    (lum_a.max(lum_b) + 0.05) / (lum_a.min(lum_b) + 0.05)
}

fn decode_svg_icon_data_uri(uri: &str) -> String {
    const PREFIX: &str = "data:image/svg+xml;utf8,";
    assert!(
        uri.len() <= super::icons::MAX_ICON_DATA_URI_BYTES,
        "icon URI exceeded {} bytes: {} bytes",
        super::icons::MAX_ICON_DATA_URI_BYTES,
        uri.len()
    );
    assert!(
        !uri.chars().any(char::is_whitespace),
        "icon URI must not contain whitespace: {uri:?}"
    );
    assert!(
        !uri.bytes().any(|b| b <= 0x20 || b >= 0x7F),
        "icon URI must be printable ASCII without control bytes: {uri:?}"
    );
    assert!(
        super::icons::is_valid_antigravity_icon_uri(uri),
        "icon URI rejected by Antigravity validator: {uri:?}"
    );

    let payload = uri
        .strip_prefix(PREFIX)
        .unwrap_or_else(|| panic!("expected {PREFIX} prefix, got {uri:?}"));
    assert!(!payload.is_empty(), "icon URI payload must not be empty");
    for forbidden in ['#', '?', '<', '>', '"'] {
        assert!(
            !payload.contains(forbidden),
            "unescaped {forbidden:?} found in icon URI payload: {payload:?}"
        );
    }

    let bytes = payload.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            assert!(
                idx + 2 < bytes.len(),
                "truncated percent escape at index {idx} in {payload:?}"
            );
            let hi = bytes[idx + 1];
            let lo = bytes[idx + 2];
            assert!(
                (hi.is_ascii_digit() || (b'A'..=b'F').contains(&hi))
                    && (lo.is_ascii_digit() || (b'A'..=b'F').contains(&lo)),
                "percent escape must use uppercase hex digits at {idx}: {payload:?}"
            );
            let hex_pair = std::str::from_utf8(&bytes[idx + 1..idx + 3]).unwrap();
            decoded.push(u8::from_str_radix(hex_pair, 16).unwrap());
            idx += 3;
        } else {
            decoded.push(bytes[idx]);
            idx += 1;
        }
    }

    String::from_utf8(decoded).expect("decoded SVG payload must be valid UTF-8")
}

fn validate_strict_svg_and_collect_colors(svg: &str) -> Vec<String> {
    const ALLOWED_TAGS: &[&str] = &["svg", "defs", "linearGradient", "stop", "path", "circle"];
    const ALLOWED_ATTRS: &[&str] = &[
        "xmlns",
        "width",
        "height",
        "viewBox",
        "fill",
        "fill-rule",
        "stroke",
        "stroke-linejoin",
        "stroke-width",
        "d",
        "id",
        "gradientUnits",
        "x1",
        "x2",
        "y1",
        "y2",
        "offset",
        "stop-color",
        "stop-opacity",
        "cx",
        "cy",
        "r",
    ];

    assert!(
        svg.starts_with("<svg "),
        "SVG must start with <svg : {svg:?}"
    );
    assert!(svg.ends_with("</svg>"), "SVG must end with </svg>: {svg:?}");
    assert!(
        !svg.contains("__INK__"),
        "unexpanded __INK__ token in {svg:?}"
    );
    assert!(
        !svg.to_ascii_lowercase().contains("currentcolor"),
        "SVG must never use currentColor: {svg:?}"
    );
    for forbidden_seq in ["<!--", "<![", "<?", "<!"] {
        assert!(
            !svg.contains(forbidden_seq),
            "forbidden XML construct {forbidden_seq:?} in {svg:?}"
        );
    }

    let mut stack: Vec<&str> = Vec::new();
    let mut colors: Vec<String> = Vec::new();
    let mut cursor = svg;

    while !cursor.is_empty() {
        assert!(
            cursor.starts_with('<'),
            "unexpected text outside SVG tags at {cursor:?}"
        );
        let end = cursor
            .find('>')
            .unwrap_or_else(|| panic!("unclosed '<' in {svg:?}"));
        let inside = &cursor[1..end];
        cursor = &cursor[end + 1..];

        if let Some(close_name) = inside.strip_prefix('/') {
            let open_name = stack
                .pop()
                .unwrap_or_else(|| panic!("unexpected closing tag </{close_name}> in {svg:?}"));
            assert_eq!(
                open_name, close_name,
                "mismatched closing tag </{close_name}> for <{open_name}>"
            );
            continue;
        }

        let (tag_body, self_closing) = match inside.strip_suffix('/') {
            Some(stripped) => (stripped.trim_end_matches(' '), true),
            None => (inside, false),
        };

        let name_end = tag_body.find(' ').unwrap_or(tag_body.len());
        let tag_name = &tag_body[..name_end];
        assert!(
            ALLOWED_TAGS.contains(&tag_name),
            "disallowed SVG element <{tag_name}> in {svg:?}"
        );

        let mut attrs = tag_body[name_end..].trim_start_matches(' ');
        while !attrs.is_empty() {
            let eq_pos = attrs
                .find('=')
                .unwrap_or_else(|| panic!("malformed attribute in <{tag_name}>: {attrs:?}"));
            let attr_name = &attrs[..eq_pos];
            let lower_attr = attr_name.to_ascii_lowercase();
            assert!(
                !lower_attr.starts_with("on")
                    && lower_attr != "style"
                    && lower_attr != "href"
                    && !lower_attr.ends_with(":href"),
                "forbidden SVG attribute {attr_name:?} on <{tag_name}>"
            );
            assert!(
                ALLOWED_ATTRS.contains(&attr_name),
                "unallowlisted SVG attribute {attr_name:?} on <{tag_name}>"
            );

            let after_eq = attrs[eq_pos + 1..].strip_prefix('\'').unwrap_or_else(|| {
                panic!("attribute {attr_name:?} must use single quotes in {svg:?}")
            });
            let quote_end = after_eq.find('\'').unwrap_or_else(|| {
                panic!("unterminated single-quoted value for {attr_name:?} in {svg:?}")
            });
            let attr_val = &after_eq[..quote_end];
            assert!(
                !attr_val.contains('"'),
                "attribute {attr_name:?} value must not contain double quotes"
            );

            if attr_name == "fill" || attr_name == "stroke" || attr_name == "stop-color" {
                if attr_val.starts_with('#') {
                    let _ = parse_hex_rgb(attr_val);
                    colors.push(attr_val.to_string());
                } else {
                    assert!(
                        attr_name == "fill"
                            && matches!(attr_val, "url(#g0)" | "url(#g1)" | "url(#g2)"),
                        "unexpected color value {attr_val:?} on {attr_name}"
                    );
                }
            } else if attr_name == "stroke-width" {
                let w: f64 = attr_val
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid stroke-width {attr_val:?}"));
                assert!(
                    w.is_finite() && (0.5..=4.0).contains(&w),
                    "stroke-width {w} out of legible 0.5..=4.0 range in {svg:?}"
                );
            } else if attr_name == "stroke-linejoin" {
                assert!(
                    matches!(attr_val, "round" | "miter" | "bevel"),
                    "unexpected stroke-linejoin {attr_val:?} in {svg:?}"
                );
            }

            attrs = after_eq[quote_end + 1..].trim_start_matches(' ');
        }

        if !self_closing {
            stack.push(tag_name);
        }
    }

    assert!(stack.is_empty(), "unclosed SVG tags remaining: {stack:?}");
    assert!(
        !colors.is_empty(),
        "SVG must declare at least one #RRGGBB color"
    );
    colors
}

#[test]
fn model_icon_families_enforce_svg_allowlist_encoding_caps_and_wcag_contrast() {
    use super::icons::{
        ModelIconFamily, dual_theme_inks, model_icon_details_json, svg_to_data_uri,
    };

    // Direct svg_to_data_uri byte-level percent-encoding contract.
    let encoded_probe = svg_to_data_uri("<svg id='a' data-q='?#' fill=\"#FF\" x='\t\n \x7fé'/>");
    assert_eq!(
        encoded_probe,
        "data:image/svg+xml;utf8,%3Csvg%20id='a'%20data-q='%3F%23'%20fill=%22%23FF%22%20x='%09%0A%20%7F%C3%A9'/%3E"
    );
    assert_eq!(svg_to_data_uri("100%"), "data:image/svg+xml;utf8,100%25");

    let expected_dual_inks: HashMap<ModelIconFamily, (&str, &str)> = HashMap::from([
        (ModelIconFamily::OpenAi, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::Gemma, ("#1D5BD6", "#5B9BFF")),
        (ModelIconFamily::Zai, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::Kimi, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::Xiaomi, ("#EA580C", "#FF6900")),
        (ModelIconFamily::Qwen, ("#082DFF", "#7C78FF")),
        (ModelIconFamily::Nvidia, ("#5A9312", "#74B71B")),
        (ModelIconFamily::Ollama, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::OpenRouter, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::OpenCode, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::Xai, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::LongCat, ("#18181B", "#F4F4F5")),
        (ModelIconFamily::Reflection, ("#1E3207", "#84CC16")),
        (ModelIconFamily::Custom, ("#18181B", "#F4F4F5")),
    ]);

    assert_eq!(ModelIconFamily::ALL.len(), 22);
    let unique_families: HashSet<ModelIconFamily> = ModelIconFamily::ALL.into_iter().collect();
    assert_eq!(unique_families.len(), 22);

    for family in ModelIconFamily::ALL {
        assert_eq!(
            dual_theme_inks(family),
            expected_dual_inks.get(&family).copied(),
            "unexpected dual_theme_inks for {family:?}"
        );
        let icon_json = model_icon_details_json(family);
        assert_eq!(icon_json, model_icon_details_json(family));
        let serialized = serde_json::to_string(&icon_json).expect("serialize iconDetails");
        assert!(
            !serialized.contains("\\\""),
            "{family:?} iconDetails must not require JSON quote escaping: {serialized}"
        );

        let obj = icon_json.as_object().expect("iconDetails object");
        let uri = obj
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{family:?} missing string uri"));
        let light_svg = decode_svg_icon_data_uri(uri);
        let light_colors = validate_strict_svg_and_collect_colors(&light_svg);

        let max_light_contrast = light_colors
            .iter()
            .map(|c| wcag_contrast_ratio(c, "#FFFFFF"))
            .fold(0.0_f64, f64::max);
        assert!(
            max_light_contrast >= 3.0,
            "{family:?} light URI max contrast {max_light_contrast:.2}:1 < 3.0:1 on #FFFFFF"
        );

        let effective_dark_colors = if let Some(&(light_ink, dark_ink)) =
            expected_dual_inks.get(&family)
        {
            assert_eq!(obj.len(), 2, "{family:?} must emit {{uri, darkUri}}");
            let dark_uri = obj
                .get("darkUri")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{family:?} missing string darkUri"));
            assert_ne!(uri, dark_uri, "{family:?} uri and darkUri must differ");
            let dark_svg = decode_svg_icon_data_uri(dark_uri);
            let dark_colors = validate_strict_svg_and_collect_colors(&dark_svg);

            // Direct dual-theme ink contrast rule (§3.3 rule 2).
            assert!(
                light_svg.contains(light_ink),
                "{family:?} light SVG missing expected {light_ink}"
            );
            assert!(
                dark_svg.contains(dark_ink),
                "{family:?} dark SVG missing expected {dark_ink}"
            );
            if family == ModelIconFamily::Gemma {
                assert!(
                    light_svg.contains("stroke-width='0.8'")
                        && dark_svg.contains("stroke-width='0.8'"),
                    "Gemma SVGs must declare stroke-width='0.8' for 14px legibility"
                );
            }
            let direct_light = wcag_contrast_ratio(light_ink, "#FFFFFF");
            let direct_dark = wcag_contrast_ratio(dark_ink, "#18181B");
            assert!(
                direct_light >= 3.0,
                "{family:?} light_ink {light_ink} contrast {direct_light:.2}:1 < 3.0:1 on #FFFFFF"
            );
            assert!(
                direct_dark >= 3.0,
                "{family:?} dark_ink {dark_ink} contrast {direct_dark:.2}:1 < 3.0:1 on #18181B"
            );
            dark_colors
        } else {
            assert_eq!(obj.len(), 1, "{family:?} must emit universal {{uri}} only");
            assert!(obj.get("darkUri").is_none());
            light_colors
        };

        let max_dark_contrast = effective_dark_colors
            .iter()
            .map(|c| wcag_contrast_ratio(c, "#18181B"))
            .fold(0.0_f64, f64::max);
        assert!(
            max_dark_contrast >= 3.0,
            "{family:?} dark contrast {max_dark_contrast:.2}:1 < 3.0:1 on #18181B"
        );
    }
}

#[test]
fn antigravity_icon_uri_and_upstream_icon_sanitizer_enforce_boundary_matrix() {
    use super::icons::{is_valid_antigravity_icon_uri, sanitize_upstream_icon_details};

    let valid_uris = [
        "https://www.gstatic.com/images/branding/productlogos/gemini_2026/v1/192px.svg",
        "  HTTPS://www.gstatic.com/vertexaisearch/icons/svg/claude.svg  ",
        "\u{00A0}https://example.com/icons/model.svg\u{00A0}",
        "data:image/svg+xml;utf8,%3Csvg/%3E",
        "DATA:IMAGE/PNG;BASE64,iVBORw0KGgo=",
        "data:image/vnd.microsoft.icon;charset=utf-8,abc",
    ];
    for uri in valid_uris {
        assert!(
            is_valid_antigravity_icon_uri(uri),
            "expected valid icon URI to be accepted: {uri:?}"
        );
    }

    let invalid_uris = [
        "",
        "   ",
        " \u{00A0}\u{2003} ",
        "https://example.com/a.svg\n",
        "\thttps://example.com/a.svg",
        "https://example.com/\ra.svg",
        "https://example.com/\x00a.svg",
        "https://example.com/\x7fa.svg",
        "data:image/svg+xml;utf8,\t%3Csvg/%3E",
        "http://www.gstatic.com/icon.svg",
        "http://127.0.0.1:8080/icon.svg",
        "https:example.com/icon.svg",
        "https://",
        "https://?q=1",
        "https://#frag",
        "https:\\\\example.com/icon.svg",
        "https://example.com\\icon.svg",
        "https://user:pass@example.com/a.svg",
        "https://user@example.com/a.svg",
        "javascript:alert(1)",
        "data:text/html,<svg/>",
        "data:image/,abc",
        "data:image/-bad,abc",
        "data:image/svg+xml;utf8,",
        "data:image/svg+xml",
        "data:image/svg+xml; utf8,%3Csvg/%3E",
        "data:image/svg+xml;\u{00A0}utf8,%3Csvg/%3E",
        "data:image/svg+xml;base64,PHN2 Zy8+",
        "data:image/svg+xml;BASE64,PHN2\u{00A0}Zy8+",
    ];
    for bad in invalid_uris {
        assert!(
            !is_valid_antigravity_icon_uri(bad),
            "expected invalid icon URI to be rejected: {bad:?}"
        );
    }

    // Valid upstream iconDetails normalization (trimming, camelCase/snake_case darkUri, stripping unknown fields).
    assert_eq!(
        sanitize_upstream_icon_details(Some(&json!({
            "uri": "  https://www.gstatic.com/a.svg  ",
            "unknownField": true
        }))),
        Some(json!({ "uri": "https://www.gstatic.com/a.svg" }))
    );
    assert_eq!(
        sanitize_upstream_icon_details(Some(&json!({
            "uri": "https://www.gstatic.com/light.svg",
            "darkUri": " \u{00A0}https://www.gstatic.com/dark.svg ",
            "extra": 42
        }))),
        Some(json!({
            "uri": "https://www.gstatic.com/light.svg",
            "darkUri": "https://www.gstatic.com/dark.svg"
        }))
    );
    assert_eq!(
        sanitize_upstream_icon_details(Some(&json!({
            "uri": "https://www.gstatic.com/light.svg",
            "dark_uri": "https://www.gstatic.com/dark-snake.svg"
        }))),
        Some(json!({
            "uri": "https://www.gstatic.com/light.svg",
            "darkUri": "https://www.gstatic.com/dark-snake.svg"
        }))
    );

    // Absent, null, or whitespace-only darkUri normalizes cleanly to {"uri": ...}.
    for empty_dark in [Value::Null, json!(""), json!("   "), json!("\u{00A0}")] {
        assert_eq!(
            sanitize_upstream_icon_details(Some(&json!({
                "uri": "https://www.gstatic.com/light.svg",
                "darkUri": empty_dark
            }))),
            Some(json!({ "uri": "https://www.gstatic.com/light.svg" }))
        );
    }

    // Missing/invalid uri (even with valid darkUri!) or non-string/invalid darkUri -> None.
    assert_eq!(sanitize_upstream_icon_details(None), None);
    let rejected_objects = [
        Value::Null,
        json!("https://www.gstatic.com/a.svg"),
        json!([]),
        json!({}),
        json!({ "darkUri": "https://www.gstatic.com/dark.svg" }),
        json!({ "uri": null, "darkUri": "https://www.gstatic.com/dark.svg" }),
        json!({ "uri": 123 }),
        json!({ "uri": false }),
        json!({ "uri": "" }),
        json!({ "uri": "   " }),
        json!({ "uri": "http://insecure.example/a.svg" }),
        json!({ "uri": "https://www.gstatic.com/a.svg\n" }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "darkUri": 123 }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "darkUri": false }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "darkUri": [] }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "darkUri": {} }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "darkUri": "http://insecure.example/d.svg" }),
        json!({ "uri": "https://www.gstatic.com/a.svg", "dark_uri": 456 }),
    ];
    for bad_val in &rejected_objects {
        assert_eq!(
            sanitize_upstream_icon_details(Some(bad_val)),
            None,
            "expected None for malformed upstream iconDetails: {bad_val}"
        );
    }
}

#[test]
fn ollama_icon_family_maps_all_curated_and_dynamic_slugs_deterministically() {
    use super::icons::{ModelIconFamily, ollama_icon_family};

    let curated_expected = [
        ("deepseek-v4-pro:0813", ModelIconFamily::DeepSeek),
        ("deepseek-v4.1-flash", ModelIconFamily::DeepSeek),
        ("gemma4:31b", ModelIconFamily::Gemma),
        ("glm-5.3", ModelIconFamily::Zai),
        ("glm-5.3-flash", ModelIconFamily::Zai),
        ("gpt-oss:120b", ModelIconFamily::OpenAi),
        ("hy4", ModelIconFamily::Hunyuan),
        ("kimi-k3.1-pro", ModelIconFamily::Kimi),
        ("mimo-v2.6-pro", ModelIconFamily::Xiaomi),
        ("minimax-m3.1-flash", ModelIconFamily::MiniMax),
        ("mistral-large-4", ModelIconFamily::Mistral),
        ("muse-spark-open", ModelIconFamily::Meta),
    ];
    assert_eq!(
        curated_expected.len(),
        companion_core::CURATED_OLLAMA_MODELS.len()
    );
    for (curated, &(expected_id, expected_family)) in companion_core::CURATED_OLLAMA_MODELS
        .iter()
        .zip(curated_expected.iter())
    {
        assert_eq!(curated.id, expected_id);
        assert_eq!(
            ollama_icon_family(curated.id),
            expected_family,
            "curated Ollama model {} mapped to wrong icon family",
            curated.id
        );
    }

    let dynamic_and_prefixed = [
        ("gpt-oss", ModelIconFamily::OpenAi),
        ("gpt-oss-20b", ModelIconFamily::OpenAi),
        ("deepseek:v4", ModelIconFamily::DeepSeek),
        ("deepseek-v4.1-flash:1214", ModelIconFamily::DeepSeek),
        ("DeepSeek-R1:70B", ModelIconFamily::DeepSeek),
        ("gemma5:27b", ModelIconFamily::Gemma),
        ("glm:5", ModelIconFamily::Zai),
        ("glm-6", ModelIconFamily::Zai),
        ("hy4-turbo", ModelIconFamily::Hunyuan),
        ("hunyuan:7b", ModelIconFamily::Hunyuan),
        ("hunyuan-large", ModelIconFamily::Hunyuan),
        ("kimi-k4", ModelIconFamily::Kimi),
        ("Kimi:latest", ModelIconFamily::Kimi),
        ("mimo:7b", ModelIconFamily::Xiaomi),
        ("mimo-v3", ModelIconFamily::Xiaomi),
        ("minimax:01", ModelIconFamily::MiniMax),
        ("minimax-m4", ModelIconFamily::MiniMax),
        ("mistral:7b", ModelIconFamily::Mistral),
        ("mistral-small-4", ModelIconFamily::Mistral),
        ("muse-spark-pro", ModelIconFamily::Meta),
        ("llama4:70b", ModelIconFamily::Meta),
        ("models/Qwen3.5:32B", ModelIconFamily::Qwen),
        ("  COMPANION/MODELS/qwen-max  ", ModelIconFamily::Qwen),
        ("companion/nemotron:70b", ModelIconFamily::Nvidia),
        ("nemotron-ultra:253b", ModelIconFamily::Nvidia),
        ("beam", ModelIconFamily::Reflection),
        ("beam-2", ModelIconFamily::Reflection),
        ("grok-4", ModelIconFamily::Xai),
        ("step-5", ModelIconFamily::StepFun),
        ("longcat-2.5", ModelIconFamily::LongCat),
        ("reflection-1", ModelIconFamily::Reflection),
        ("inkling-1", ModelIconFamily::Ollama),
        ("unknown-future-model", ModelIconFamily::Ollama),
        // Bare-or-hyphen boundary guards must not false-match unrelated prefixes.
        ("gpt-ossified", ModelIconFamily::Ollama),
        ("deepseekv2", ModelIconFamily::Ollama),
        ("glmx", ModelIconFamily::Ollama),
        ("hy42", ModelIconFamily::Ollama),
        ("hunyuanx", ModelIconFamily::Ollama),
        ("mimosa", ModelIconFamily::Ollama),
        ("minimaxx", ModelIconFamily::Ollama),
        ("mistralite", ModelIconFamily::Ollama),
        ("nemotronx", ModelIconFamily::Ollama),
        ("grokked", ModelIconFamily::Ollama),
        ("stepped", ModelIconFamily::Ollama),
        ("longcatx", ModelIconFamily::Ollama),
        ("beaming", ModelIconFamily::Ollama),
    ];
    for (input, expected) in dynamic_and_prefixed {
        assert_eq!(
            ollama_icon_family(input),
            expected,
            "unexpected icon family for {input:?}"
        );
    }
}

#[test]
fn merge_available_models_all_providers_injects_icons_preserves_builtins_and_bounds_70_slot_size() {
    use super::icons::{ModelIconFamily, model_icon_details_json};

    // 1. Upstream preservation vs fallback on Gemini (AI Studio), untouched built-ins & groupedModels,
    //    Codex (curated + custom gpt-*/codex-*), and multi-kind Ollama variants.
    let upstream = json!({
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "iconDetails": {
                    "uri": "  https://www.gstatic.com/images/branding/productlogos/gemini_2026/v1/192px.svg  ",
                    "dark_uri": " https://www.gstatic.com/images/branding/productlogos/gemini_2026/v1/dark.svg ",
                    "extraNoise": 1
                }
            },
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M428",
                "displayName": "Gemini 4 Neon (High)"
            },
            "gemini-helium-high": {
                "model": "MODEL_PLACEHOLDER_M429",
                "displayName": "Gemini Helium (High)",
                "iconDetails": null
            },
            "gemini-4-argon-high": {
                "model": "MODEL_PLACEHOLDER_M430",
                "displayName": "Gemini 4 Argon (High)",
                "iconDetails": { "darkUri": "https://www.gstatic.com/dark-only.svg" }
            },
            "gemini-3.8-flash-high": {
                "model": "MODEL_PLACEHOLDER_M431",
                "displayName": "Gemini 3.8 Flash (High)",
                "iconDetails": { "uri": "https://www.gstatic.com/ok.svg", "darkUri": 123 }
            },
            "gemini-3.1-pro-low": {
                "model": "MODEL_PLACEHOLDER_M410",
                "displayName": "Gemini 3.1 Pro (Low)"
            },
            "claude-opus-5-5-high": {
                "model": "MODEL_PLACEHOLDER_M450",
                "displayName": "Claude Opus 5.5 (High)",
                "iconDetails": { "uri": "https://www.gstatic.com/vertexaisearch/icons/svg/claude.svg" }
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Models",
                "modelIds": ["gemini-4-carbon-high", "gemini-3.1-pro-low", "claude-opus-5-5-high"]
            }]
        }],
        "groupedModels": {
            "gemini-4-carbon": {
                "displayName": "Gemini 4 Carbon",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" }
                ]
            }
        }
    });

    let gemini_models = vec![
        "gemini-4-carbon".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-helium".to_string(),
        "gemini-4-argon".to_string(),
        "gemini-3.8-flash".to_string(),
    ];
    let codex_models = vec![
        "gpt-6.2-astra".to_string(),
        "gpt-6.3-preview".to_string(),
        "codex-mini".to_string(),
    ];
    let ollama_models = vec![
        "kimi-k3.1-pro".to_string(),
        "deepseek-v4.1-flash:1017".to_string(),
        "deepseek-v4.1-flash:1214".to_string(),
        "gpt-oss:120b".to_string(),
        "gemma4:31b".to_string(),
        "mimo-v2.6-pro".to_string(),
        "minimax-m3.1-flash".to_string(),
        "mistral-large-4".to_string(),
        "qwen3.5:32b".to_string(),
        "nemotron-ultra:253b".to_string(),
        "beam-2".to_string(),
    ];

    let merged_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&upstream).unwrap(),
        &gemini_models,
        "gemini-helium",
        &codex_models,
        "gpt-6.2-astra",
        &ollama_models,
        "kimi-k3.1-pro",
    )
    .expect("merge succeeds");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().unwrap();

    // Valid upstream iconDetails on Gemini (AI Studio) is sanitized and preserved.
    assert_eq!(
        models["companion/gemini-4-carbon-high"]["iconDetails"],
        json!({
            "uri": "https://www.gstatic.com/images/branding/productlogos/gemini_2026/v1/192px.svg",
            "darkUri": "https://www.gstatic.com/images/branding/productlogos/gemini_2026/v1/dark.svg"
        })
    );
    // Omitted or malformed upstream iconDetails falls back to ModelIconFamily::Gemini.
    let expected_gemini_fallback = model_icon_details_json(ModelIconFamily::Gemini);
    for fallback_key in [
        "companion/gemini-4-neon-high",
        "companion/gemini-helium-low",
        "companion/gemini-helium-xhigh",
        "companion/gemini-4-argon-high",
        "companion/gemini-3.8-flash-high",
    ] {
        assert_eq!(
            models[fallback_key]["iconDetails"], expected_gemini_fallback,
            "expected Gemini fallback icon on {fallback_key}"
        );
    }

    // Built-in upstream models remain untouched (additive-only invariant).
    assert!(models["gemini-3.1-pro-low"].get("iconDetails").is_none());
    assert_eq!(
        models["claude-opus-5-5-high"]["iconDetails"],
        json!({ "uri": "https://www.gstatic.com/vertexaisearch/icons/svg/claude.svg" })
    );

    // groupedModels never receive iconDetails.
    for (group_key, group_val) in merged["groupedModels"].as_object().unwrap() {
        assert!(
            group_val.get("iconDetails").is_none(),
            "groupedModels[{group_key}] must not contain iconDetails"
        );
    }

    // Curated and custom Codex variants emit OpenAi {uri, darkUri} with uri != darkUri.
    let expected_openai = model_icon_details_json(ModelIconFamily::OpenAi);
    assert_ne!(expected_openai["uri"], expected_openai["darkUri"]);
    for codex_key in [
        "companion/gpt-6.2-astra-low",
        "companion/gpt-6.2-astra-xhigh",
        "companion/gpt-6.3-preview-high",
        "companion/codex-mini-medium",
    ] {
        assert_eq!(models[codex_key]["iconDetails"], expected_openai);
    }

    // Multi-level, Bool Off/On, None single-slot, and dynamic Ollama variants emit exact family icons.
    let expected_ollama_cases = [
        ("companion/kimi-k3.1-pro-max", ModelIconFamily::Kimi),
        ("companion/kimi-k3.1-pro-low", ModelIconFamily::Kimi),
        (
            "companion/deepseek-v4.1-flash-high",
            ModelIconFamily::DeepSeek,
        ),
        ("companion/gpt-oss:120b-medium", ModelIconFamily::OpenAi),
        ("companion/gemma4:31b-on", ModelIconFamily::Gemma),
        ("companion/gemma4:31b-off", ModelIconFamily::Gemma),
        ("companion/mimo-v2.6-pro-on", ModelIconFamily::Xiaomi),
        ("companion/mimo-v2.6-pro-off", ModelIconFamily::Xiaomi),
        ("companion/minimax-m3.1-flash", ModelIconFamily::MiniMax),
        ("companion/mistral-large-4", ModelIconFamily::Mistral),
        ("companion/qwen3.5:32b", ModelIconFamily::Qwen),
        ("companion/nemotron-ultra:253b", ModelIconFamily::Nvidia),
        ("companion/beam-2", ModelIconFamily::Reflection),
    ];
    for (key, family) in expected_ollama_cases {
        assert_eq!(
            models[key]["iconDetails"],
            model_icon_details_json(family),
            "wrong iconDetails on {key}"
        );
    }

    // Also verify `{}` / `http://...` malformed upstream iconDetails & empty `{"models":{}}` fallback.
    for bad_icon in [
        json!({}),
        json!({ "uri": "http://insecure.example/icon.svg" }),
    ] {
        let bad_upstream = json!({
            "models": {
                "gemini-4-neon-high": {
                    "model": "MODEL_PLACEHOLDER_M428",
                    "iconDetails": bad_icon
                }
            }
        });
        let out: Value = serde_json::from_slice(
            &merge_available_models(
                &serde_json::to_vec(&bad_upstream).unwrap(),
                &["gemini-4-neon".to_string()],
                "gemini-4-neon",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            out["models"]["companion/gemini-4-neon-high"]["iconDetails"],
            expected_gemini_fallback
        );
    }

    // 2. Full 70-slot multi-provider catalog size bounds (all 6 curated Gemini +
    //    all 4 curated Codex M351..=M364 + all 12 curated Ollama M365..=M395 + 4 dynamic dual-URI
    //    Ollama M396..=M399 + 4 Helium M1000..=M1003, with empty upstream so Gemini also embeds
    //    full SVG data URIs).
    let all_gemini: Vec<String> = companion_core::CURATED_GEMINI_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_codex: Vec<String> = companion_core::CURATED_CODEX_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let mut all_ollama: Vec<String> = companion_core::CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    for dyn_id in ["qwen3.5:32b", "nemotron-ultra:253b", "beam-1", "beam-2"] {
        all_ollama.push(dyn_id.to_string());
    }

    let empty_upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let full_bytes = merge_available_models_all_providers(
        &serde_json::to_vec(&empty_upstream).unwrap(),
        &all_gemini,
        "gemini-helium",
        &all_codex,
        "gpt-6.2-sol",
        &all_ollama,
        "kimi-k3.1-pro",
    )
    .expect("full 70-slot merge");
    let mut full_val: Value = serde_json::from_slice(&full_bytes).unwrap();
    let full_models = full_val["models"].as_object_mut().unwrap();
    assert_eq!(
        full_models.len(),
        74,
        "expected all 74 slots incl Helium M1000..=M1003 and Ollama Levels Off M1100..=M1103"
    );
    assert_eq!(
        full_models["companion/gemini-4-hydrogen-low"]["model"],
        "MODEL_PLACEHOLDER_M334"
    );
    assert_eq!(
        full_models["companion/gemini-helium-low"]["model"],
        "MODEL_PLACEHOLDER_M1000"
    );
    assert_eq!(
        full_models["companion/gemini-helium-xhigh"]["model"],
        "MODEL_PLACEHOLDER_M1003"
    );

    // Verify all 14 curated Codex variants M351..=M364 carry OpenAi {uri, darkUri} before stripping.
    for (key, entry) in full_models.iter() {
        assert!(
            entry.get("iconDetails").is_some(),
            "missing iconDetails on {key}"
        );
        if key.starts_with("companion/gpt-6") {
            assert_eq!(entry["iconDetails"], expected_openai);
        }
    }

    for entry in full_models.values_mut() {
        entry.as_object_mut().unwrap().remove("iconDetails");
    }
    let stripped_bytes = serde_json::to_vec(&full_val).unwrap();
    let icon_delta_bytes = full_bytes.len().saturating_sub(stripped_bytes.len());

    assert!(
        icon_delta_bytes < 260 * 1024,
        "66-slot iconDetails delta {icon_delta_bytes} bytes >= 260 KiB"
    );
    assert!(
        full_bytes.len() < 384 * 1024,
        "66-slot merged catalog {} bytes >= 384 KiB",
        full_bytes.len()
    );
}

#[tokio::test]
async fn wake_rotation_advances_epoch_while_preserving_routing_cache() {
    use companion_core::{Clock, FakeClock, WakeDetector};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let daily_hits = Arc::new(AtomicUsize::new(0));
    let prod_hits = Arc::new(AtomicUsize::new(0));
    let daily_hits_srv = Arc::clone(&daily_hits);
    let prod_hits_srv = Arc::clone(&prod_hits);

    let daily_router = axum::Router::new().fallback(move || {
        let hits = Arc::clone(&daily_hits_srv);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (StatusCode::FORBIDDEN, "forbidden on daily")
        }
    });
    let prod_router = axum::Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            axum::routing::post({
                let hits = Arc::clone(&prod_hits_srv);
                move || {
                    let hits = Arc::clone(&hits);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"models":{"gemini-helium":{"model":"MODEL_PLACEHOLDER_M334"}}}"#,
                        )
                    }
                }
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            axum::routing::post({
                let hits = Arc::clone(&prod_hits_srv);
                move || {
                    let hits = Arc::clone(&hits);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"candidates":[]}"#,
                        )
                    }
                }
            }),
        );

    let daily_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daily_url = format!("http://{}", daily_listener.local_addr().unwrap());
    let daily_task = tokio::spawn(async move {
        let _ = axum::serve(daily_listener, daily_router).await;
    });

    let prod_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prod_url = format!("http://{}", prod_listener.local_addr().unwrap());
    let prod_task = tokio::spawn(async move {
        let _ = axum::serve(prod_listener, prod_router).await;
    });

    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let wake_detector = Arc::new(WakeDetector::with_clock(
        Arc::clone(&clock) as Arc<dyn Clock>
    ));
    let client = CloudCodeClient::new_auto_with_urls_and_wake_detector(
        &daily_url,
        &prod_url,
        10,
        Arc::clone(&wake_detector),
    )
    .expect("build auto CloudCodeClient with wake detector");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fake-cloudcode-account-token"),
    );

    // 1. Cold request probes daily (403), falls back to prod (200), and caches prod route.
    let meta = client
        .forward_fetch_available_models(
            "/v1internal:fetchAvailableModels",
            &headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("fetchAvailableModels succeeds via prod fallback");
    assert_eq!(meta.status, StatusCode::OK);
    assert_eq!(wake_detector.epoch(), 0);
    assert_eq!(daily_hits.load(Ordering::SeqCst), 1);
    assert_eq!(prod_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(prod_url.as_str())
    );

    // 2. Simulate system sleep (> 3s wall-clock drift over paused monotonic clock).
    clock.sleep_unix(std::time::Duration::from_secs(10));

    // 3. Subsequent streaming request rotates the HTTP client pool (epoch 0 -> 1)
    //    while preserving CloudCodeRoutingCache (goes straight to prod, 0 extra daily hits).
    let raw = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent",
            &headers,
            Bytes::from_static(b"{}"),
        )
        .await
        .expect("post-wake forward_raw succeeds on cached prod route");
    assert_eq!(raw.status, StatusCode::OK);
    assert_eq!(wake_detector.epoch(), 1);
    assert_eq!(
        daily_hits.load(Ordering::SeqCst),
        1,
        "routing cache must survive wake rotation without re-probing daily"
    );
    assert_eq!(prod_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        client.resolved_upstream_url().as_deref(),
        Some(prod_url.as_str())
    );

    daily_task.abort();
    prod_task.abort();
}

#[tokio::test]
async fn forward_raw_remains_strictly_single_attempt_on_connect_refusal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncWriteExt;

    // Bind a real loopback listener and point `CloudCodeClient` at `https://` so TCP connects
    // immediately (< 1ms on macOS, Linux, AND Windows — avoiding Windows's ~2s loopback SYN
    // retransmit delay on unbound ports) while the TLS handshake aborts immediately with a
    // pre-header connect error (`err.is_connect() && !err.is_timeout()`).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_srv = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            accepted_srv.fetch_add(1, Ordering::SeqCst);
            let _ = socket.write_all(b"NOT_TLS\r\n").await;
            drop(socket);
        }
    });

    let client = CloudCodeClient::new(&format!("https://{addr}"), 10)
        .expect("build fixed HTTPS loopback CloudCodeClient");
    let started = std::time::Instant::now();
    let err = client
        .forward_raw(
            Method::POST,
            "/v1internal:streamGenerateContent",
            &HeaderMap::new(),
            Bytes::from_static(b"{}"),
        )
        .await
        .err()
        .expect("invalid TLS handshake must return Err");

    server.abort();

    assert!(
        matches!(err, CloudCodeError::Upstream(_)),
        "expected CloudCodeError::Upstream, got {err:?}"
    );
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "CloudCodeClient::forward_raw must stay strictly single-attempt (zero retries)"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "forward_raw took {:?}; expected immediate single-attempt failure without retry backoff",
        started.elapsed()
    );
}

#[test]
fn openrouter_icon_family_maps_provider_prefixes_and_fallback_deterministically() {
    use super::icons::{ModelIconFamily, openrouter_icon_family};

    let cases = [
        ("anthropic/claude-opus-5.5", ModelIconFamily::Claude),
        ("anthropic/claude-sonnet-5.5", ModelIconFamily::Claude),
        ("ANTHROPIC/claude-haiku-4.5", ModelIconFamily::Claude),
        ("openai/gpt-6.2-astra", ModelIconFamily::OpenAi),
        ("openai/o3-mini-high", ModelIconFamily::OpenAi),
        ("google/gemini-4-neon", ModelIconFamily::Gemini),
        ("google/gemma-3-27b-it", ModelIconFamily::Gemma),
        ("Google/Gemma-3n-e4b-it:free", ModelIconFamily::Gemma),
        ("moonshotai/kimi-k3.1-pro", ModelIconFamily::Kimi),
        ("deepseek-v4.1-flash", ModelIconFamily::DeepSeek),
        ("deepseek/deepseek-v4.1-flash", ModelIconFamily::DeepSeek),
        (
            "deepseek/deepseek-v4.1-flash-1214",
            ModelIconFamily::DeepSeek,
        ),
        ("qwen/qwen4-max", ModelIconFamily::Qwen),
        ("meta-llama/llama-4-maverick", ModelIconFamily::Meta),
        ("meta/llama-4-scout", ModelIconFamily::Meta),
        ("mistralai/mistral-large:free", ModelIconFamily::Mistral),
        ("nvidia/nemotron-ultra", ModelIconFamily::Nvidia),
        ("z-ai/glm-5.4", ModelIconFamily::Zai),
        ("minimax/minimax-m2", ModelIconFamily::MiniMax),
        ("tencent/hunyuan-large", ModelIconFamily::Hunyuan),
        ("xiaomi/mimo-v2.6-pro", ModelIconFamily::Xiaomi),
        ("x-ai/grok-4", ModelIconFamily::Xai),
        ("stepfun/step-5", ModelIconFamily::StepFun),
        ("reflection/beam-1", ModelIconFamily::Reflection),
        ("meituan/longcat-flash", ModelIconFamily::LongCat),
        ("openrouter/auto", ModelIconFamily::OpenRouter),
    ];
    for (id, expected) in cases {
        assert_eq!(
            openrouter_icon_family(id),
            expected,
            "wrong icon family for OpenRouter model {id:?}"
        );
    }
}

#[test]
fn merge_available_models_with_openrouter_uses_disjoint_m700_band_decoupled_keys_and_zero_shift() {
    use super::icons::{ModelIconFamily, model_icon_details_json};

    let upstream = json!({
        "models": {
            "gemini-3.1-pro-low": {
                "model": "MODEL_PLACEHOLDER_M410",
                "displayName": "Gemini 3.1 Pro (Low)"
            },
            "future-builtin-collision": {
                "model": "MODEL_PLACEHOLDER_M700",
                "displayName": "Future Builtin"
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{
                "displayName": "Models",
                "modelIds": ["gemini-3.1-pro-low", "future-builtin-collision"]
            }]
        }],
        "groupedModels": {}
    });

    // 1. Empty openrouter_models with empty other providers leaves upstream untouched.
    let empty_bytes = merge_available_models_with_openrouter(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
    )
    .unwrap();
    let empty_val: Value = serde_json::from_slice(&empty_bytes).unwrap();
    assert_eq!(empty_val["models"].as_object().unwrap().len(), 2);

    // 2. Full Gemini/Codex/Ollama (M334..=M395) + all 8 curated OpenRouter + 2 dynamic OpenRouter.
    let all_gemini: Vec<String> = companion_core::CURATED_GEMINI_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_codex: Vec<String> = companion_core::CURATED_CODEX_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let all_ollama: Vec<String> = companion_core::CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    let mut openrouter_models: Vec<String> = companion_core::CURATED_OPENROUTER_MODELS
        .iter()
        .map(|m| m.id.to_string())
        .collect();
    openrouter_models.push("mistralai/mistral-large:free".to_string());
    openrouter_models.push("openai/o3-mini-high".to_string());

    let merged_bytes = merge_available_models_with_openrouter(
        &serde_json::to_vec(&upstream).unwrap(),
        &all_gemini,
        "gemini-helium",
        &all_codex,
        "gpt-6.3-astra",
        &all_ollama,
        "kimi-k3.1-pro",
        &openrouter_models,
    )
    .expect("merge with openrouter");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().unwrap();
    let grouped = merged["groupedModels"].as_object().unwrap();
    let sort_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();

    // Existing Gemini/Codex/Ollama curated bindings in M334..=M395 remain 100% unshifted!
    assert_eq!(
        models["companion/gemini-4-hydrogen-low"]["model"],
        "MODEL_PLACEHOLDER_M334"
    );
    assert_eq!(
        models["companion/gemini-helium-low"]["model"],
        "MODEL_PLACEHOLDER_M1000"
    );
    assert_eq!(
        models["companion/gpt-6.3-astra-low"]["model"],
        "MODEL_PLACEHOLDER_M351"
    );
    assert_eq!(
        models["companion/kimi-k3.1-pro-max"]["model"],
        "MODEL_PLACEHOLDER_M365"
    );
    assert_eq!(
        models["companion/gemma4:31b-off"]["model"],
        "MODEL_PLACEHOLDER_M395"
    );

    // Upstream M700 collision is preserved untouched; revised curated OpenRouter models are
    // pinned at M719..=M740 leaving legacy M700..=M718 reserved untouched.
    assert_eq!(
        models["future-builtin-collision"]["model"],
        "MODEL_PLACEHOLDER_M700"
    );
    assert_eq!(
        models["companion/or--anthropic~sclaude-opus-5.5-low"]["model"],
        "MODEL_PLACEHOLDER_M719"
    );
    assert_eq!(
        models["companion/or--anthropic~sclaude-opus-5.5-xhigh"]["model"],
        "MODEL_PLACEHOLDER_M722"
    );
    assert_eq!(
        models["companion/or--anthropic~sclaude-sonnet-5.5-low"]["model"],
        "MODEL_PLACEHOLDER_M723"
    );
    assert_eq!(
        models["companion/or--openai~sgpt-6.3-astra-low"]["model"],
        "MODEL_PLACEHOLDER_M741"
    );
    assert_eq!(
        models["companion/or--google~sgemini-4-neon-low"]["model"],
        "MODEL_PLACEHOLDER_M730"
    );
    assert_eq!(
        models["companion/or--moonshotai~skimi-k3.1-pro-medium"]["model"],
        "MODEL_PLACEHOLDER_M733"
    );
    assert_eq!(
        models["companion/or--deepseek-v4.1-flash-medium"]["model"],
        "MODEL_PLACEHOLDER_M747"
    );
    assert_eq!(
        models["companion/or--deepseek-v4.1-flash-high"]["model"],
        "MODEL_PLACEHOLDER_M748"
    );
    assert_eq!(
        grouped["companion/or--deepseek-v4.1-flash"]["displayName"],
        "DeepSeek V4.1 Flash (OpenRouter)"
    );
    assert_eq!(
        models["companion/or--deepseek-v4.1-flash-high"]["modelUrl"],
        "gemini-api://or--deepseek-v4.1-flash~ehigh"
    );
    assert_eq!(
        models["companion/or--deepseek-v4.1-flash-high"]["maxTokens"],
        1_048_576
    );
    assert_eq!(
        models["companion/or--z-ai~sglm-5.4-medium"]["model"],
        "MODEL_PLACEHOLDER_M737"
    );
    assert_eq!(
        models["companion/or--qwen~sqwen4-max-medium"]["model"],
        "MODEL_PLACEHOLDER_M739"
    );
    assert_eq!(
        models["companion/or--qwen~sqwen4-max-high"]["model"],
        "MODEL_PLACEHOLDER_M740"
    );

    // Critical B3 key decoupling for effort variants:
    // - groupedModels key = companion/<base_slug>
    // - models{} & agentModelSorts key = companion/<base_slug>-<effort>
    // - modelUrl = gemini-api://<base_slug>~e<effort>
    let sonnet_base = "companion/or--anthropic~sclaude-sonnet-5.5";
    let sonnet_high = "companion/or--anthropic~sclaude-sonnet-5.5-high";
    assert!(grouped.contains_key(sonnet_base));
    assert_eq!(
        grouped[sonnet_base]["displayName"],
        "Claude Sonnet 5.5 (OpenRouter)"
    );
    assert_eq!(grouped[sonnet_base]["defaultThinkingSuffix"], "medium");
    assert_eq!(
        models[sonnet_high]["modelUrl"],
        "gemini-api://or--anthropic~sclaude-sonnet-5.5~ehigh"
    );
    assert_eq!(
        models[sonnet_high]["displayName"],
        "Claude Sonnet 5.5 (OpenRouter) (High)"
    );
    assert_eq!(
        models[sonnet_high]["iconDetails"],
        model_icon_details_json(ModelIconFamily::Claude)
    );
    assert!(sort_ids.contains(&sonnet_high));

    // Curated Kimi icon mapping:
    let kimi_high = "companion/or--moonshotai~skimi-k3.1-pro-high";
    assert_eq!(
        models[kimi_high]["iconDetails"],
        model_icon_details_json(ModelIconFamily::Kimi)
    );

    // Dynamic models (including :free and -high):

    let mistral_free = "companion/or--mistralai~smistral-large~cfree";
    assert_eq!(
        models[mistral_free]["modelUrl"],
        "gemini-api://or--mistralai~smistral-large~cfree"
    );
    assert_eq!(
        models[mistral_free]["iconDetails"],
        model_icon_details_json(ModelIconFamily::Mistral)
    );
    let mistral_enum = models[mistral_free]["model"].as_str().unwrap();
    let mistral_num: u32 = mistral_enum
        .strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (760..=799).contains(&mistral_num),
        "dynamic OpenRouter model must land in M760..=M799, got {mistral_enum}"
    );

    let o3_high = "companion/or--openai~so3-mini-high";
    assert_eq!(
        models[o3_high]["modelUrl"],
        "gemini-api://or--openai~so3-mini-high"
    );
    assert_eq!(
        models[o3_high]["iconDetails"],
        model_icon_details_json(ModelIconFamily::OpenAi)
    );

    // Every enum across the entire merged catalog must be globally unique.
    let mut all_enums = HashSet::new();
    for (k, v) in models {
        let e = v["model"].as_str().unwrap().to_string();
        assert!(all_enums.insert(e.clone()), "duplicate enum {e} on {k}");
    }
}

#[test]
fn openrouter_slot_band_spills_dynamic_into_curated_and_skips_safely_when_all_100_occupied() {
    use super::slots::{
        OPENROUTER_ENUM_END, OPENROUTER_ENUM_START, assign_openrouter_placeholder_enums,
    };

    // 1. Occupy all 40 dynamic slots (M760..=M799) via upstream -> dynamic model spills to M700..=M759.
    let mut used_dynamic: HashSet<String> = (760..=799)
        .map(|n| format!("MODEL_PLACEHOLDER_M{n}"))
        .collect();
    let dynamic_only = vec!["x-ai/grok-4".to_string()];
    let spilled = assign_openrouter_placeholder_enums(&dynamic_only, &used_dynamic);
    let spilled_enum = spilled
        .get("x-ai/grok-4")
        .expect("must spill into M700..=M759");
    let num: u32 = spilled_enum
        .strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap();
    assert!((700..=759).contains(&num), "got {spilled_enum}");

    // 2. Occupy ALL 100 slots (M700..=M799) -> fails safely without panicking or overwriting.
    for n in OPENROUTER_ENUM_START..=OPENROUTER_ENUM_END {
        used_dynamic.insert(format!("MODEL_PLACEHOLDER_M{n}"));
    }
    let full_models = vec![
        "anthropic/claude-opus-4.6".to_string(),
        "x-ai/grok-4".to_string(),
    ];
    let assigned_when_full = assign_openrouter_placeholder_enums(&full_models, &used_dynamic);
    assert!(
        assigned_when_full.is_empty(),
        "must skip all OpenRouter slots when M700..=M799 are already occupied"
    );
}

#[test]
fn openrouter_multi_variant_model_skips_atomically_under_slot_pressure_without_dangling_default_suffix()
 {
    // Occupy M700..=M797 (leaving only 2 free slots: M798 and M799).
    // `anthropic/claude-opus-4.6` requires 4 slots (low, medium, high, xhigh) with default "high",
    // so it must be skipped atomically rather than partially emitting low/medium with a dangling
    // `defaultThinkingSuffix: "high"`. Meanwhile, a 2-slot model (`deepseek/deepseek-r1`) or
    // 1-slot model (`deepseek/deepseek-v3.2`) must still fit cleanly.
    let mut upstream_models = serde_json::Map::new();
    for n in 700..=797 {
        upstream_models.insert(
            format!("builtin-m{n}"),
            json!({
                "model": format!("MODEL_PLACEHOLDER_M{n}"),
                "displayName": format!("Builtin M{n}")
            }),
        );
    }
    let upstream = json!({
        "models": upstream_models,
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin-m700"] }]
        }],
        "groupedModels": {}
    });

    // 1. Only claude-opus-5.5 enabled with 2 slots free -> skipped atomically, zero dangling entries.
    let opus_only_bytes = merge_available_models_with_openrouter(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &["anthropic/claude-opus-5.5".to_string()],
    )
    .unwrap();
    let opus_only: Value = serde_json::from_slice(&opus_only_bytes).unwrap();
    let opus_models = opus_only["models"].as_object().unwrap();
    assert!(
        !opus_models
            .keys()
            .any(|k| k.starts_with("companion/or--anthropic~sclaude-opus-5.5")),
        "claude-opus-5.5 must be skipped atomically when fewer than 4 slots remain"
    );
    assert!(
        !opus_only["groupedModels"]
            .as_object()
            .unwrap()
            .contains_key("companion/or--anthropic~sclaude-opus-5.5"),
        "skipped multi-variant model must not emit a groupedModels entry"
    );

    // 2. claude-opus-5.5 (needs 4) + deepseek-v4.1-flash (needs 2) with 2 slots free -> opus skipped,
    //    deepseek-v4.1-flash admitted cleanly into M798..=M799 with non-dangling defaultThinkingSuffix.
    let mixed_bytes = merge_available_models_with_openrouter(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[
            "anthropic/claude-opus-5.5".to_string(),
            "deepseek-v4.1-flash".to_string(),
        ],
    )
    .unwrap();
    let mixed: Value = serde_json::from_slice(&mixed_bytes).unwrap();
    let mixed_models = mixed["models"].as_object().unwrap();
    let mixed_groups = mixed["groupedModels"].as_object().unwrap();
    assert!(
        !mixed_models
            .keys()
            .any(|k| k.starts_with("companion/or--anthropic~sclaude-opus-5.5"))
    );
    let ds_base = "companion/or--deepseek-v4.1-flash";
    let ds_group = mixed_groups
        .get(ds_base)
        .expect("deepseek-v4.1-flash must fit cleanly in remaining 2 slots");
    let default_suffix = ds_group["defaultThinkingSuffix"]
        .as_str()
        .expect("deepseek-v4.1-flash defaultThinkingSuffix");
    let suffixes: Vec<&str> = ds_group["supportedThinkingLevels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e.get("thinkingSuffix").and_then(Value::as_str))
        .collect();
    assert!(
        suffixes.contains(&default_suffix),
        "defaultThinkingSuffix {default_suffix:?} missing from supportedThinkingLevels {suffixes:?}"
    );
    assert!(
        mixed_models.contains_key(&format!("{ds_base}-{default_suffix}")),
        "defaultThinkingSuffix variant missing from models{{}}"
    );
}

#[test]
fn merge_available_models_with_openrouter_hydrates_dynamic_metadata_and_caps_output_tokens() {
    use companion_core::{
        FALLBACK_OPENROUTER_CONTEXT_WINDOW, FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS,
        MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS, OpenRouterModelPriceRecord,
        compute_compaction_window,
    };

    let upstream = json!({
        "models": {
            "builtin-model": {
                "model": "MODEL_PLACEHOLDER_M410",
                "displayName": "Builtin"
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin-model"] }]
        }],
        "groupedModels": {}
    });

    let mut metadata = HashMap::new();
    // 1. Dynamic vision + reasoning model advertising a huge 944k max_output_tokens -> capped at 128k.
    metadata.insert(
        "x-ai/grok-4-vision".to_string(),
        OpenRouterModelPriceRecord {
            model_id: "x-ai/grok-4-vision".to_string(),
            display_name: "xAI: Grok 4 Vision".to_string(),
            context_length: Some(1_000_000),
            max_output_tokens: Some(944_000),
            prompt_usd_per_token: Some(0.000003),
            completion_usd_per_token: Some(0.000015),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            updated_at_ms: 1_747_300_000_000,
        },
    );
    // 2. 131,072-context dynamic model advertising 128,000 raw max_output_tokens -> unconditionally
    //    clamped to max_tokens / 2 (65,536) so compaction window does not collapse to ~2,611.
    metadata.insert(
        "qwen/qwen4-coder:free".to_string(),
        OpenRouterModelPriceRecord {
            model_id: "qwen/qwen4-coder:free".to_string(),
            display_name: "Qwen4 Coder Free".to_string(),
            context_length: Some(131_072),
            max_output_tokens: Some(128_000),
            prompt_usd_per_token: Some(0.0),
            completion_usd_per_token: Some(0.0),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: false,
            supports_vision: false,
            supports_tools: true,
            updated_at_ms: 1_747_300_000_000,
        },
    );
    // 3. Metadata entry for a curated model must NOT override curated constants.
    metadata.insert(
        "anthropic/claude-sonnet-5.5".to_string(),
        OpenRouterModelPriceRecord {
            model_id: "anthropic/claude-sonnet-5.5".to_string(),
            display_name: "Stale Override".to_string(),
            context_length: Some(64_000),
            max_output_tokens: Some(4_096),
            prompt_usd_per_token: None,
            completion_usd_per_token: None,
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: false,
            supports_vision: false,
            supports_tools: false,
            updated_at_ms: 1_747_300_000_000,
        },
    );

    let merged_bytes = merge_available_models_with_openrouter_and_metadata(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[
            "anthropic/claude-sonnet-5.5".to_string(),
            "x-ai/grok-4-vision".to_string(),
            "qwen/qwen4-coder:free".to_string(),
            "mistralai/uncached-dynamic".to_string(),
        ],
        &metadata,
    )
    .expect("merge with metadata");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().unwrap();

    // Dynamic vision + huge max_output_tokens model:
    let grok = &models["companion/or--x-ai~sgrok-4-vision"];
    assert_eq!(grok["maxTokens"], 1_000_000);
    assert_eq!(
        grok["maxOutputTokens"],
        MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS
    );
    assert_eq!(grok["supportsImages"], true);
    assert_eq!(grok["supportsVideo"], false);
    assert_eq!(grok["supportsPdf"], false);
    assert_eq!(grok["supportedMimeTypes"]["image/png"], true);
    assert_eq!(grok["supportedMimeTypes"]["image/gif"], true);
    assert_eq!(grok["supportsThinking"], true);
    assert_eq!(grok["supportsThoughtCirculation"], true);

    // 131,072-context model with 128,000 raw max_out -> clamped to 65,536 (half of context):
    let qwen_free = &models["companion/or--qwen~sqwen4-coder~cfree"];
    assert_eq!(qwen_free["maxTokens"], 131_072);
    assert_eq!(qwen_free["maxOutputTokens"], 65_536);
    assert_eq!(qwen_free["supportsImages"], false);
    assert_eq!(
        qwen_free["supportedMimeTypes"],
        json!({ "text/plain": true })
    );
    assert_eq!(qwen_free["supportsThinking"], false);
    assert!(qwen_free.get("supportsThoughtCirculation").is_none());
    let ckpt_raw = qwen_free["modelExperiments"]["experiments"]
        ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
        .as_str()
        .expect("checkpointer stringValue");
    let ckpt: Value = serde_json::from_str(ckpt_raw).unwrap();
    assert_eq!(
        ckpt["maxTokenLimit"],
        compute_compaction_window(131_072, 65_536)
    );

    // Uncached dynamic slug uses safe fallback constants:
    let uncached = &models["companion/or--mistralai~suncached-dynamic"];
    assert_eq!(uncached["maxTokens"], FALLBACK_OPENROUTER_CONTEXT_WINDOW);
    assert_eq!(
        uncached["maxOutputTokens"],
        FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS
    );
    assert_eq!(uncached["supportsImages"], false);
    assert_eq!(uncached["supportsThinking"], false);

    // Curated model wins over metadata map:
    let sonnet = &models["companion/or--anthropic~sclaude-sonnet-5.5-high"];
    assert_eq!(sonnet["maxTokens"], 1_000_000);
    assert_eq!(sonnet["maxOutputTokens"], 128_000);
    assert_eq!(sonnet["supportsImages"], true);
    assert_eq!(sonnet["supportsThinking"], true);
}

fn placeholder_number(slot: &str) -> u32 {
    slot.strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap()
}

fn merge_opencode_go_only(upstream: &Value, opencode_go: &[&str]) -> Value {
    let models: Vec<String> = opencode_go.iter().map(|s| s.to_string()).collect();
    let bytes = merge_available_models_with_opencode_go(
        &serde_json::to_vec(upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &models,
    )
    .expect("merge");
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn opencode_go_models_use_their_own_band_and_never_touch_shared_slots() {
    // Every shared M334..=M399 slot is taken; OpenCode Go must still fit, in M800..=M899,
    // and avoid an upstream built-in that already sits inside its band.
    let mut busy_models = Map::new();
    for m in (334..=399).chain([800]) {
        busy_models.insert(
            format!("occupied-{m}"),
            json!({ "model": format!("MODEL_PLACEHOLDER_M{m}") }),
        );
    }
    let upstream = json!({
        "models": busy_models,
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let merged = merge_opencode_go_only(
        &upstream,
        &[
            "ocgo-kimi-k3",
            "ocgo-longcat-2.5",
            "ocgo-kimi-k3",
            "not-namespaced",
            "ocgo-deepseek-v4.1-flash",
        ],
    );
    let models = merged["models"].as_object().unwrap();
    let kimi = &models["companion/ocgo-kimi-k3"];
    assert_eq!(kimi["modelUrl"], "gemini-api://ocgo--kimi-k3");
    assert_eq!(kimi["displayName"], "Kimi K3 (OpenCode Go)");
    assert_eq!(kimi["maxTokens"], 1_048_576);
    assert!(models.get("companion/not-namespaced").is_none());

    let ours: Vec<u32> = models
        .iter()
        .filter(|(id, _)| id.starts_with("companion/ocgo-"))
        .map(|(_, m)| placeholder_number(m["model"].as_str().unwrap()))
        .collect();
    // kimi + longcat + three DeepSeek effort variants.
    assert_eq!(ours.len(), 5);
    let unique: HashSet<u32> = ours.iter().copied().collect();
    assert_eq!(unique.len(), 5, "{ours:?}");
    for n in ours {
        assert!(
            (801..=899).contains(&n),
            "slot M{n} outside the OpenCode Go band"
        );
    }
    let sort_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(sort_ids.contains(&"companion/ocgo-kimi-k3"));
}

#[test]
fn opencode_go_band_admits_whole_models_only_and_is_stable() {
    // Only two band slots are free: DeepSeek (three effort variants) cannot fit and is
    // skipped whole; the two single-slot models after it still get in.
    let mut busy_models = Map::new();
    for m in 800..=897 {
        busy_models.insert(
            format!("occupied-{m}"),
            json!({ "model": format!("MODEL_PLACEHOLDER_M{m}") }),
        );
    }
    let upstream = json!({ "models": busy_models });
    let merged = merge_opencode_go_only(
        &upstream,
        &[
            "ocgo-deepseek-v4.1-flash",
            "ocgo-kimi-k3",
            "ocgo-longcat-2.5",
        ],
    );
    let models = &merged["models"];
    for suffix in ["low", "high", "max"] {
        assert!(
            models
                .get(format!("companion/ocgo-deepseek-v4.1-flash-{suffix}"))
                .is_none()
        );
    }
    let mut got: Vec<u32> = ["companion/ocgo-kimi-k3", "companion/ocgo-longcat-2.5"]
        .iter()
        .map(|id| placeholder_number(models[*id]["model"].as_str().unwrap()))
        .collect();
    got.sort_unstable();
    assert_eq!(got, [898, 899]);

    // Same inputs, same slots: a model keeps its enum across catalog refreshes.
    let empty = json!({ "models": {} });
    let a = merge_opencode_go_only(&empty, &["ocgo-kimi-k3", "ocgo-longcat-2.5"]);
    let b = merge_opencode_go_only(&empty, &["ocgo-longcat-2.5", "ocgo-kimi-k3"]);
    for id in ["companion/ocgo-kimi-k3", "companion/ocgo-longcat-2.5"] {
        assert_eq!(a["models"][id]["model"], b["models"][id]["model"]);
    }
}

#[test]
fn opencode_go_effort_variants_form_one_thinking_group() {
    let upstream = json!({
        "models": { "builtin": { "model": "MODEL_PLACEHOLDER_M10", "displayName": "Builtin" } },
        "groupedModels": { "builtin": { "displayName": "Builtin" } },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin"] }]
        }]
    });
    let merged = merge_opencode_go_only(&upstream, &["ocgo-deepseek-v4.1-flash", "ocgo-grok-4.7"]);
    let models = &merged["models"];
    let max = &models["companion/ocgo-deepseek-v4.1-flash-max"];
    assert_eq!(
        max["displayName"],
        "DeepSeek V4.1 Flash (OpenCode Go) (Max)"
    );
    assert_eq!(
        max["modelUrl"],
        "gemini-api://ocgo--deepseek-v4.1-flash~emax"
    );
    assert_eq!(max["thinkingLevel"], 6);
    assert_eq!(
        models["companion/ocgo-deepseek-v4.1-flash-low"]["thinkingLevel"],
        1
    );
    assert!(
        models
            .get("companion/ocgo-deepseek-v4.1-flash-medium")
            .is_none()
    );
    assert!(models.get("companion/ocgo-deepseek-v4.1-flash").is_none());

    let group = &merged["groupedModels"]["companion/ocgo-deepseek-v4.1-flash"];
    assert_eq!(group["displayName"], "DeepSeek V4.1 Flash (OpenCode Go)");
    assert_eq!(group["defaultThinkingSuffix"], "high");
    let suffixes: Vec<&str> = group["supportedThinkingLevels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["thinkingSuffix"].as_str().unwrap())
        .collect();
    assert_eq!(suffixes, ["low", "high", "max"]);
    let grok = &merged["groupedModels"]["companion/ocgo-grok-4.7"];
    assert_eq!(grok["defaultThinkingSuffix"], "medium");
    assert_eq!(models["companion/ocgo-grok-4.7-xhigh"]["thinkingLevel"], 7);
    assert!(merged["groupedModels"].get("builtin").is_some());
}

#[test]
fn opencode_go_none_and_high_models_emit_off_and_high_thinking_variants() {
    let upstream = json!({
        "models": { "builtin": { "model": "MODEL_PLACEHOLDER_M10", "displayName": "Builtin" } },
        "groupedModels": { "builtin": { "displayName": "Builtin" } },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin"] }]
        }]
    });
    let merged = merge_opencode_go_only(&upstream, &["ocgo-hy4", "ocgo-hy4-flash"]);
    let models = merged["models"].as_object().unwrap();
    let grouped = merged["groupedModels"].as_object().unwrap();

    for (slug, label) in [("hy4", "Hy4"), ("hy4-flash", "Hy4 Flash")] {
        let base_key = format!("companion/ocgo-{slug}");
        assert!(
            !models.contains_key(&base_key),
            "grouped model {base_key} should not emit a flat entry"
        );
        assert_eq!(
            grouped[&base_key],
            json!({
                "displayName": format!("{label} (OpenCode Go)"),
                "defaultThinkingSuffix": "high",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "off", "thinkingDisplayName": "Off" },
                    { "thinkingSuffix": "high", "thinkingDisplayName": "High" }
                ]
            })
        );

        let off_entry = &models[&format!("{base_key}-off")];
        assert_eq!(
            off_entry["displayName"],
            format!("{label} (OpenCode Go) (Off)")
        );
        assert_eq!(
            off_entry["modelUrl"],
            format!("gemini-api://ocgo--{slug}~eoff")
        );
        assert_eq!(off_entry["supportsThinking"], false);
        assert!(off_entry.get("thinkingLevel").is_none());
        assert!(off_entry.get("supportsThoughtCirculation").is_none());

        let high_entry = &models[&format!("{base_key}-high")];
        assert_eq!(
            high_entry["displayName"],
            format!("{label} (OpenCode Go) (High)")
        );
        assert_eq!(
            high_entry["modelUrl"],
            format!("gemini-api://ocgo--{slug}~ehigh")
        );
        assert_eq!(high_entry["supportsThinking"], true);
        assert_eq!(high_entry["thinkingLevel"], 3);
        assert_eq!(high_entry["supportsThoughtCirculation"], true);
    }
}

#[test]
fn opencode_go_messages_toggle_models_emit_off_and_on_or_prepend_off() {
    let upstream = json!({
        "models": { "builtin": { "model": "MODEL_PLACEHOLDER_M10", "displayName": "Builtin" } },
        "groupedModels": { "builtin": { "displayName": "Builtin" } },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin"] }]
        }]
    });
    let merged = merge_opencode_go_only(
        &upstream,
        &[
            "ocgo-minimax-m3",
            "ocgo-qwen3.7-plus",
            "ocgo-claude-haiku-5-5",
            "ocgo-qwen4-max",
        ],
    );
    let models = merged["models"].as_object().unwrap();
    let grouped = merged["groupedModels"].as_object().unwrap();

    for (slug, label) in [
        ("minimax-m3", "MiniMax-M3"),
        ("qwen3.7-plus", "Qwen3.7 Plus"),
    ] {
        let base_key = format!("companion/ocgo-{slug}");
        assert!(
            !models.contains_key(&base_key),
            "grouped toggle model {base_key} should not emit a flat entry"
        );
        assert_eq!(
            grouped[&base_key],
            json!({
                "displayName": format!("{label} (OpenCode Go)"),
                "defaultThinkingSuffix": "on",
                "supportedThinkingLevels": [
                    { "thinkingSuffix": "off", "thinkingDisplayName": "Off" },
                    { "thinkingSuffix": "on", "thinkingDisplayName": "On" }
                ]
            })
        );

        let off_entry = &models[&format!("{base_key}-off")];
        assert_eq!(
            off_entry["modelUrl"],
            format!("gemini-api://ocgo--{slug}~eoff")
        );
        assert_eq!(off_entry["supportsThinking"], false);
        assert!(off_entry.get("thinkingLevel").is_none());

        let on_entry = &models[&format!("{base_key}-on")];
        assert_eq!(
            on_entry["modelUrl"],
            format!("gemini-api://ocgo--{slug}~eon")
        );
        assert_eq!(on_entry["supportsThinking"], true);
        assert!(on_entry.get("thinkingLevel").is_none());
        assert_eq!(on_entry["supportsThoughtCirculation"], true);
    }

    for (slug, expected_default, expected_suffixes) in [
        (
            "claude-haiku-5-5",
            "medium",
            vec!["off", "low", "medium", "high", "xhigh", "max"],
        ),
        ("qwen4-max", "high", vec!["off", "low", "high", "xhigh"]),
    ] {
        let base_key = format!("companion/ocgo-{slug}");
        let group = &grouped[&base_key];
        assert_eq!(group["defaultThinkingSuffix"], expected_default);
        let suffixes: Vec<&str> = group["supportedThinkingLevels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["thinkingSuffix"].as_str().unwrap())
            .collect();
        assert_eq!(suffixes, expected_suffixes);
        let off_entry = &models[&format!("{base_key}-off")];
        assert_eq!(
            off_entry["modelUrl"],
            format!("gemini-api://ocgo--{slug}~eoff")
        );
        assert_eq!(off_entry["supportsThinking"], false);
    }
}

#[derive(Clone, Default)]
struct CapturingWarnSubscriber {
    events: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
struct WarnFieldCollector(Vec<String>);

impl tracing::field::Visit for WarnFieldCollector {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for CapturingWarnSubscriber {
    fn register_callsite(
        &self,
        _metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut collector = WarnFieldCollector::default();
            event.record(&mut collector);
            self.events.lock().unwrap().push(collector.0.join(" "));
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn cloudcode_transport_errors_log_sanitized_source_chain_without_secrets() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured_warns = Arc::clone(&sub.events);

    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let (addr, fetch_err, raw_err) = tracing::subscriber::with_default(sub, || {
        tracing::callsite::rebuild_interest_cache();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);

            let client = CloudCodeClient::new(&format!("http://{addr}"), 5).unwrap();
            let headers = HeaderMap::new();

            let fetch_err = client
                .forward_fetch_available_models(
                    "/v1internal:fetchAvailableModels?secret_token=topsecret123",
                    &headers,
                    Bytes::from_static(br#"{}"#),
                )
                .await
                .err()
                .expect("expected closed upstream to fail");
            let raw_err = client
                .forward_raw(
                    Method::POST,
                    "/v1internal:streamGenerateContent?secret_token=topsecret123",
                    &headers,
                    Bytes::from_static(br#"{}"#),
                )
                .await
                .err()
                .expect("expected closed upstream to fail");
            (addr, fetch_err, raw_err)
        })
    });

    let logged = captured_warns.lock().unwrap();
    assert_eq!(logged.len(), 2, "expected 2 WARN events, got: {logged:?}");

    let addr_str = addr.to_string();
    let forbidden_tokens = [
        addr_str.as_str(),
        "127.0.0.1",
        "http://",
        "secret_token",
        "topsecret123",
        "fetchAvailableModels",
        "streamGenerateContent",
    ];

    for (label, line) in [("fetch_warn", &logged[0]), ("raw_warn", &logged[1])] {
        assert!(
            line.contains("client error (Connect)") && line.contains("tcp connect error"),
            "{label} missing sanitized err.source() chain: {line:?}"
        );
        for forbidden in forbidden_tokens {
            assert!(
                !line.contains(forbidden),
                "{label} leaked {forbidden:?} in {line:?}"
            );
        }
    }

    for (label, err) in [("fetch_err", fetch_err), ("raw_err", raw_err)] {
        let CloudCodeError::Upstream(msg) = err else {
            panic!("expected CloudCodeError::Upstream for {label}, got {err:?}");
        };
        assert!(
            msg.contains("client error (Connect)") && msg.contains("tcp connect error"),
            "{label} missing sanitized err.source() chain: {msg:?}"
        );
        for forbidden in forbidden_tokens {
            assert!(
                !msg.contains(forbidden),
                "{label} leaked {forbidden:?} in {msg:?}"
            );
        }
    }
}

#[test]
fn opencode_go_seed_catalog_fits_within_100_band_slots_without_drops() {
    let seed = companion_core::OpenCodeGoCatalog::seed();
    assert_eq!(seed.models.len(), 28);
    let enabled: Vec<String> = seed
        .models
        .iter()
        .map(|m| companion_core::opencode_go_picker_model_id(&m.id))
        .collect();
    let enabled_refs: Vec<&str> = enabled.iter().map(String::as_str).collect();
    let merged = merge_opencode_go_only(&json!({ "models": {} }), &enabled_refs);

    let models = merged["models"].as_object().unwrap();
    let grouped = merged["groupedModels"].as_object().unwrap();
    let ocgo_slots: Vec<u32> = models
        .iter()
        .filter(|(id, _)| id.starts_with("companion/ocgo-"))
        .map(|(_, m)| placeholder_number(m["model"].as_str().unwrap()))
        .collect();
    assert!(
        ocgo_slots.len() <= 100,
        "seed catalog used {} slots (> 100)",
        ocgo_slots.len()
    );
    for slot in &ocgo_slots {
        assert!(
            (800..=899).contains(slot),
            "slot M{slot} outside OpenCode Go band"
        );
    }
    for m in &seed.models {
        let base_key = format!("companion/ocgo-{}", m.id);
        let efforts = companion_core::opencode_go_picker_efforts(&m.id);
        if efforts.is_empty() {
            assert!(
                models.contains_key(&base_key),
                "single-slot seed model {} dropped",
                m.id
            );
        } else {
            assert!(
                grouped.contains_key(&base_key),
                "grouped seed model {} dropped",
                m.id
            );
            for effort in efforts {
                let variant_key = format!("{base_key}-{effort}");
                assert!(
                    models.contains_key(&variant_key),
                    "variant {variant_key} dropped"
                );
            }
        }
    }
}

#[test]
fn opencode_go_supports_thinking_and_thought_circulation_reflect_catalog() {
    let empty = json!({ "models": {} });
    let merged = merge_opencode_go_only(
        &empty,
        &["ocgo-mimo-v2.6-pro", "ocgo-grok-4.7", "ocgo-unknown-model"],
    );
    let models = merged["models"].as_object().unwrap();

    // No-effort reasoning model keeps supportsThinking + supportsThoughtCirculation.
    let mimo = &models["companion/ocgo-mimo-v2.6-pro"];
    assert_eq!(mimo["supportsThinking"], true);
    assert_eq!(mimo["supportsThoughtCirculation"], true);

    // Effort variant keeps supportsThinking + supportsThoughtCirculation + full display/limit metadata.
    let grok_high = &models["companion/ocgo-grok-4.7-high"];
    assert_eq!(grok_high["supportsThinking"], true);
    assert_eq!(grok_high["supportsThoughtCirculation"], true);
    assert_eq!(grok_high["displayName"], "Grok 4.7 (OpenCode Go) (High)");
    assert_eq!(grok_high["maxTokens"], 500_000);
    assert_eq!(grok_high["maxOutputTokens"], 131_072);
    assert_eq!(grok_high["supportsImages"], true);

    // Explicit `-<effort>` suffix without variant strips suffix before catalog lookup (capability, display name, limits).
    let explicit_suffix = merge_opencode_go_only(&empty, &["ocgo-grok-4.7-high"]);
    let explicit_entry = &explicit_suffix["models"]["companion/ocgo-grok-4.7-high"];
    assert_eq!(
        explicit_entry["modelUrl"],
        "gemini-api://ocgo--grok-4.7~ehigh"
    );
    assert_eq!(explicit_entry["supportsThinking"], true);
    assert_eq!(explicit_entry["supportsThoughtCirculation"], true);
    assert_eq!(explicit_entry["displayName"], "Grok 4.7 (OpenCode Go)");
    assert_eq!(explicit_entry["maxTokens"], 500_000);
    assert_eq!(explicit_entry["maxOutputTokens"], 131_072);
    assert_eq!(explicit_entry["supportsImages"], true);

    // Unknown model: supportsThinking = false, supportsThoughtCirculation omitted, OpenCode fallback icon.
    let unknown = &models["companion/ocgo-unknown-model"];
    assert_eq!(unknown["supportsThinking"], false);
    assert!(unknown.get("supportsThoughtCirculation").is_none());
    assert_eq!(
        mimo["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::Xiaomi)
    );
    assert_eq!(
        grok_high["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::Xai)
    );
    assert_eq!(
        unknown["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::OpenCode)
    );
    assert_ne!(
        unknown["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::Ollama)
    );
}

#[test]
fn opencode_go_icon_family_maps_all_curated_live_and_fallback_slugs_deterministically() {
    use super::icons::{ModelIconFamily, model_icon_details_json, opencode_go_icon_family};

    let curated_expected = [
        ("glm-5.4", ModelIconFamily::Zai),
        ("kimi-k3.1-pro", ModelIconFamily::Kimi),
        ("deepseek-v4-pro", ModelIconFamily::DeepSeek),
        ("minimax-m4", ModelIconFamily::MiniMax),
        ("deepseek-v4.1-flash", ModelIconFamily::DeepSeek),
        ("gpt-6-luna", ModelIconFamily::OpenAi),
        ("grok-4.7", ModelIconFamily::Xai),
        ("gpt-5.6-luna", ModelIconFamily::OpenAi),
        ("kimi-k3", ModelIconFamily::Kimi),
        ("glm-5.3", ModelIconFamily::Zai),
        ("glm-5.3-flash", ModelIconFamily::Zai),
        ("minimax-m3.1-flash", ModelIconFamily::MiniMax),
        ("mimo-v2.6-pro", ModelIconFamily::Xiaomi),
        ("mimo-v2.6-flash", ModelIconFamily::Xiaomi),
        ("hy4", ModelIconFamily::Hunyuan),
        ("hy4-flash", ModelIconFamily::Hunyuan),
        ("longcat-2.5", ModelIconFamily::LongCat),
        ("step-5", ModelIconFamily::StepFun),
        ("beam-contributor", ModelIconFamily::Reflection),
        ("subq-savant-1.5", ModelIconFamily::OpenCode),
        ("subq-savant-1.4", ModelIconFamily::OpenCode),
        ("iceman-contributor-free", ModelIconFamily::OpenCode),
        ("claude-haiku-5-5", ModelIconFamily::Claude),
        ("qwen4-max", ModelIconFamily::Qwen),
        ("qwen3.8-max", ModelIconFamily::Qwen),
        ("qwen3.8-flash", ModelIconFamily::Qwen),
        ("qwen3.7-plus", ModelIconFamily::Qwen),
        ("minimax-m3", ModelIconFamily::MiniMax),
    ];
    assert_eq!(
        curated_expected.len(),
        companion_core::CURATED_OPENCODE_GO_MODELS.len()
    );
    for (curated, &(expected_id, expected_family)) in companion_core::CURATED_OPENCODE_GO_MODELS
        .iter()
        .zip(curated_expected.iter())
    {
        assert_eq!(curated.id, expected_id);
        let actual = opencode_go_icon_family(curated.id);
        assert_ne!(
            actual,
            ModelIconFamily::Ollama,
            "OpenCode Go model {} must never fall back to Ollama icon",
            curated.id
        );
        assert_eq!(
            actual, expected_family,
            "curated OpenCode Go model {} mapped to wrong icon family",
            curated.id
        );
    }

    let dynamic_and_prefixed = [
        ("muse-ember-1.1-free", ModelIconFamily::Meta),
        ("muse-spark-1.3-contributor", ModelIconFamily::Meta),
        ("muse-wonder-1", ModelIconFamily::Meta),
        ("llama-4-maverick", ModelIconFamily::Meta),
        ("companion/ocgo-gpt-6-luna", ModelIconFamily::OpenAi),
        ("ocgo--gpt-6-luna~exhigh", ModelIconFamily::OpenAi),
        ("  COMPANION/MODELS/OCGO-o3-mini  ", ModelIconFamily::OpenAi),
        (
            "  COMPANION/MODELS/OCGO--o3-mini  ",
            ModelIconFamily::OpenAi,
        ),
        ("ocgo--claude-haiku-5-5~ehigh", ModelIconFamily::Claude),
        ("ocgo--qwen4-max", ModelIconFamily::Qwen),
        ("ocgo--qwen3.8-max~exhigh", ModelIconFamily::Qwen),
        ("ocgo--qwen3.8-flash", ModelIconFamily::Qwen),
        ("ocgo--qwen3.7-plus", ModelIconFamily::Qwen),
        ("ocgo--minimax-m3", ModelIconFamily::MiniMax),
        ("o4-mini", ModelIconFamily::OpenAi),
        ("codex-mini", ModelIconFamily::OpenAi),
        ("claude-sonnet-5.5", ModelIconFamily::Claude),
        ("gemini-4-neon", ModelIconFamily::Gemini),
        ("gemma4", ModelIconFamily::Gemma),
        ("mistral-large-4", ModelIconFamily::Mistral),
        ("qwen4-max", ModelIconFamily::Qwen),
        ("nemotron-ultra", ModelIconFamily::Nvidia),
        ("hy3", ModelIconFamily::Hunyuan),
        ("unknown-future-model", ModelIconFamily::OpenCode),
        // Boundary guards: unrelated prefixes fall back to OpenCode (not Ollama or wrong vendor).
        ("museum-1", ModelIconFamily::OpenCode),
        ("gptx", ModelIconFamily::OpenCode),
        ("o3x", ModelIconFamily::OpenCode),
        ("claudette", ModelIconFamily::OpenCode),
        ("grokked", ModelIconFamily::OpenCode),
        ("stepped", ModelIconFamily::OpenCode),
        ("longcatx", ModelIconFamily::OpenCode),
        ("beaming", ModelIconFamily::OpenCode),
    ];
    for (input, expected) in dynamic_and_prefixed {
        assert_eq!(
            opencode_go_icon_family(input),
            expected,
            "unexpected OpenCode Go icon family for {input:?}"
        );
    }

    // End-to-end catalog merge: live Muse Ember gets Meta, GPT-6 Luna gets OpenAI, Iceman gets OpenCode.
    let merged = merge_opencode_go_only(
        &json!({ "models": {} }),
        &[
            "ocgo-muse-ember-1.1-free",
            "ocgo-gpt-6-luna",
            "ocgo-iceman-contributor-free",
        ],
    );
    let models = merged["models"].as_object().unwrap();
    assert_eq!(
        models["companion/ocgo-muse-ember-1.1-free"]["iconDetails"],
        model_icon_details_json(ModelIconFamily::Meta)
    );
    assert_eq!(
        models["companion/ocgo-gpt-6-luna-high"]["iconDetails"],
        model_icon_details_json(ModelIconFamily::OpenAi)
    );
    assert_eq!(
        models["companion/ocgo-iceman-contributor-free"]["iconDetails"],
        model_icon_details_json(ModelIconFamily::OpenCode)
    );
}

#[test]
fn opencode_go_icon_family_falls_back_to_publisher_for_unprefixed_id() {
    use super::icons::{ModelIconFamily, opencode_go_icon_family_with_lookup};

    let cases = [
        ("cannon-1", "openai/cannon-1", ModelIconFamily::OpenAi),
        ("zephyr-1", "mistral/zephyr-1", ModelIconFamily::Mistral),
        ("zephyr-2", "mistralai/zephyr-2", ModelIconFamily::Mistral),
        ("aurora-1", "xai/aurora-1", ModelIconFamily::Xai),
        ("aurora-2", "x-ai/aurora-2", ModelIconFamily::Xai),
        ("stride-1", "stepfun/stride-1", ModelIconFamily::StepFun),
        ("whisker-1", "meituan/whisker-1", ModelIconFamily::LongCat),
        ("prism-1", "reflection/prism-1", ModelIconFamily::Reflection),
    ];
    let data: Vec<Value> = cases
        .iter()
        .map(|(id, canonical_id, _)| {
            json!({
                "id": id,
                "name": id,
                "type": "chat",
                "canonical_id": canonical_id,
                "recommended_api": "chat-completions",
                "api": {
                    "chat-completions": {
                        "capabilities": { "reasoning": { "supported": true } }
                    }
                },
                "limit": { "context": 128_000, "output": 32_768 }
            })
        })
        .collect();
    let body = json!({ "data": data });
    let catalog = companion_core::OpenCodeGoCatalog::from_models_json(
        &serde_json::to_vec(&body).expect("json"),
    )
    .expect("catalog");

    for (id, canonical_id, expected) in cases {
        for slug in [
            format!("ocgo-{id}"),
            format!("ocgo--{id}"),
            format!("ocgo--{id}~ehigh"),
        ] {
            assert_eq!(
                opencode_go_icon_family_with_lookup(&slug, |base| {
                    catalog.find(base).and_then(|m| m.publisher.clone())
                }),
                expected,
                "unexpected publisher icon fallback for {slug} ({canonical_id})"
            );
        }
    }
}

#[test]
fn opencode_go_pdf_support_sets_supports_pdf_and_mime_type_only_when_supported() {
    let merged = merge_opencode_go_only(
        &json!({ "models": {} }),
        &["ocgo-claude-haiku-5-5", "ocgo-qwen4-max"],
    );
    let models = merged["models"].as_object().unwrap();

    let haiku = &models["companion/ocgo-claude-haiku-5-5-high"];
    assert_eq!(
        haiku["modelUrl"],
        "gemini-api://ocgo--claude-haiku-5-5~ehigh"
    );
    assert_eq!(haiku["supportsPdf"], true);
    assert_eq!(haiku["supportedMimeTypes"]["application/pdf"], true);
    assert_eq!(haiku["supportedMimeTypes"]["image/png"], true);

    let qwen = &models["companion/ocgo-qwen4-max-high"];
    assert_eq!(qwen["modelUrl"], "gemini-api://ocgo--qwen4-max~ehigh");
    assert_eq!(qwen["supportsPdf"], false);
    assert!(qwen["supportedMimeTypes"].get("application/pdf").is_none());
    assert_eq!(qwen["supportedMimeTypes"]["image/png"], true);
}

#[tokio::test]
async fn load_code_assist_forwards_aicode_account_track_header() {
    use axum::Router;
    use tokio::net::TcpListener;

    let seen = Arc::new(Mutex::new((None::<String>, false)));
    let seen_c = Arc::clone(&seen);
    let mock = Router::new().route(
        "/v1internal:loadCodeAssist",
        axum::routing::post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_c);
            async move {
                let track = headers
                    .get("x-aicode-account-track")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let saw_unknown = headers.contains_key("x-unrecognized-header");
                *seen.lock().unwrap() = (track, saw_unknown);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"paidTier":{"id":"g1-pro-tier","usesGcpTos":false}}"#,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let client = CloudCodeClient::new(&format!("http://{addr}"), 30).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-token"),
    );
    headers.insert(
        HeaderName::from_static("x-aicode-account-track"),
        HeaderValue::from_static("consumer"),
    );
    headers.insert(
        HeaderName::from_static("x-unrecognized-header"),
        HeaderValue::from_static("drop-me"),
    );

    let resp = client
        .forward_raw(
            Method::POST,
            "/v1internal:loadCodeAssist",
            &headers,
            Bytes::from_static(br#"{"metadata":{"ideType":"ANTIGRAVITY"}}"#),
        )
        .await
        .expect("loadCodeAssist forwarding succeeds");
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(
        *seen.lock().unwrap(),
        (Some("consumer".to_string()), false),
        "x-aicode-account-track must be forwarded while unallowlisted headers stay dropped"
    );

    srv.abort();
}

#[test]
fn merge_available_models_accepts_hydrogen_on_explicit_enabled_list() {
    let upstream = serde_json::to_vec(&json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    }))
    .unwrap();

    let merged = merge_available_models(
        &upstream,
        &["gemini-4-hydrogen".to_string()],
        "gemini-4-hydrogen",
    )
    .expect("hydrogen merge succeeds");
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().expect("models object");

    let mut slots = HashSet::new();
    for (suffix, effort) in [
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("xhigh", "XHigh"),
    ] {
        let key = format!("companion/gemini-4-hydrogen-{suffix}");
        let entry = models
            .get(&key)
            .unwrap_or_else(|| panic!("hydrogen variant {key} must be injected"));
        assert_eq!(
            entry["modelUrl"],
            format!("gemini-api://gemini--gemini-4-hydrogen~e{suffix}")
        );
        assert_eq!(
            entry["displayName"],
            format!("Gemini 4 Hydrogen (AI Studio) ({effort})")
        );
        let slot = entry["model"].as_str().expect("slot string").to_string();
        assert!(
            (334..=399).any(|n| slot == format!("MODEL_PLACEHOLDER_M{n}")),
            "hydrogen slot {slot} must stay inside M334..=M399"
        );
        assert!(slots.insert(slot), "duplicate hydrogen slot");
    }
    assert_eq!(slots.len(), 4);
}

fn catalog_with_occupied_slots(slots: impl IntoIterator<Item = u32>) -> Vec<u8> {
    let mut models = Map::new();
    for slot in slots {
        models.insert(
            format!("occupied-{slot}"),
            json!({
                "model": format!("MODEL_PLACEHOLDER_M{slot}"),
                "displayName": format!("Occupied {slot}")
            }),
        );
    }
    serde_json::to_vec(&json!({
        "models": Value::Object(models),
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    }))
    .unwrap()
}

#[test]
fn merge_available_models_helium_band_probes_past_occupied_m1000() {
    let upstream = catalog_with_occupied_slots([1000]);
    let merged = merge_available_models(&upstream, &["gemini-helium".to_string()], "gemini-helium")
        .expect("helium merge succeeds");
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().expect("models object");

    assert_eq!(models["occupied-1000"]["model"], "MODEL_PLACEHOLDER_M1000");
    for (suffix, slot) in [
        ("low", "MODEL_PLACEHOLDER_M1001"),
        ("medium", "MODEL_PLACEHOLDER_M1002"),
        ("high", "MODEL_PLACEHOLDER_M1003"),
        ("xhigh", "MODEL_PLACEHOLDER_M1004"),
    ] {
        let key = format!("companion/gemini-helium-{suffix}");
        assert_eq!(
            models.get(&key).and_then(|v| v["model"].as_str()),
            Some(slot),
            "expected {key} to probe within Helium band"
        );
    }
}

#[test]
fn merge_available_models_helium_band_omits_atomically_when_fewer_than_four_slots_free() {
    // 97 occupied slots in M1000..=M1099 leaves only 3 free -> Helium must be omitted atomically.
    let upstream = catalog_with_occupied_slots(1000..=1096);
    let merged = merge_available_models(&upstream, &["gemini-helium".to_string()], "gemini-helium")
        .expect("helium merge succeeds");
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().expect("models object");
    assert!(
        !models.keys().any(|k| k.starts_with("companion/")),
        "Helium must not be partially injected when the band lacks 4 slots: {models:?}"
    );
    assert!(
        parsed
            .get("groupedModels")
            .and_then(Value::as_object)
            .is_none_or(|g| !g.contains_key("companion/gemini-helium")),
        "partial Helium group must not be emitted"
    );
}

#[test]
fn merge_available_models_admits_helium_when_m334_to_m399_are_full() {
    let upstream = catalog_with_occupied_slots(334..=399);
    let merged = merge_available_models(&upstream, &["gemini-helium".to_string()], "gemini-helium")
        .expect("helium merge succeeds");
    let parsed: Value = serde_json::from_slice(&merged).unwrap();
    let models = parsed["models"].as_object().expect("models object");
    for (suffix, slot) in [
        ("low", "MODEL_PLACEHOLDER_M1000"),
        ("medium", "MODEL_PLACEHOLDER_M1001"),
        ("high", "MODEL_PLACEHOLDER_M1002"),
        ("xhigh", "MODEL_PLACEHOLDER_M1003"),
    ] {
        let key = format!("companion/gemini-helium-{suffix}");
        assert_eq!(
            models.get(&key).and_then(|v| v["model"].as_str()),
            Some(slot),
            "Helium must stay admitted in its own band when M334..=M399 is full"
        );
    }
    assert_eq!(
        parsed["groupedModels"]["companion/gemini-helium"]["displayName"],
        "Gemini Helium (AI Studio)"
    );
}

#[test]
fn merge_available_models_sets_supports_thought_circulation_when_upstream_models_empty_or_omitted()
{
    let empty_upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let merged_empty = merge_available_models(
        &serde_json::to_vec(&empty_upstream).unwrap(),
        &[
            "gemini-helium".to_string(),
            "gemini-4-neon".to_string(),
            "gemini-4-carbon".to_string(),
        ],
        "gemini-helium",
    )
    .expect("merge with empty upstream models");
    let parsed_empty: Value = serde_json::from_slice(&merged_empty).unwrap();
    for (id, entry) in parsed_empty["models"].as_object().unwrap() {
        assert_eq!(
            entry["supportsThoughtCirculation"], true,
            "expected supportsThoughtCirculation: true for {id} with empty upstream models"
        );
    }

    let template_without_circulation = json!({
        "models": {
            "gemini-4-neon-high": {
                "model": "MODEL_PLACEHOLDER_M467",
                "displayName": "Gemini 4 Neon (High)",
                "maxTokens": 1_048_576,
                "maxOutputTokens": 65_536
            }
        },
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["gemini-4-neon-high"] }]
        }]
    });
    let merged_omitted = merge_available_models(
        &serde_json::to_vec(&template_without_circulation).unwrap(),
        &["gemini-4-neon".to_string()],
        "gemini-4-neon",
    )
    .expect("merge when upstream template omits supportsThoughtCirculation");
    let parsed_omitted: Value = serde_json::from_slice(&merged_omitted).unwrap();
    assert_eq!(
        parsed_omitted["models"]["companion/gemini-4-neon-high"]["supportsThoughtCirculation"],
        true
    );
}

#[test]
fn custom_openai_catalog_uses_m1200_band_with_zero_drift_to_existing_providers() {
    use companion_core::{CustomEndpointConfig, LocalOllamaModelInfo};

    let mut busy_models = Map::new();
    for m in [334, 700, 800, 900, 1000, 1100, 1200] {
        busy_models.insert(
            format!("occupied-{m}"),
            json!({
                "model": format!("MODEL_PLACEHOLDER_M{m}"),
                "displayName": format!("Occupied {m}")
            }),
        );
    }
    let upstream = json!({
        "models": Value::Object(busy_models),
        "groupedModels": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["occupied-334"] }]
        }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();

    let gemini = vec!["gemini-4-carbon".to_string()];
    let ollama = vec!["gemma4:31b".to_string()];
    let openrouter = vec!["anthropic/claude-sonnet-5.5".to_string()];
    let opencode_go = vec!["ocgo-deepseek-v4.1-flash".to_string()];
    let local_models = vec!["qwen3:32b".to_string()];
    let mut local_meta = HashMap::new();
    local_meta.insert(
        "qwen3:32b".to_string(),
        LocalOllamaModelInfo {
            id: "qwen3:32b".to_string(),
            display_name: "qwen3:32b".to_string(),
            context_window: Some(40_960),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: Some("qwen3".to_string()),
            supports_tools: true,
            supports_vision: false,
            supports_thinking: true,
            thinking_levels: Vec::new(),
            thinking_default: Some("on".to_string()),
            thinking_allow_disable: true,
        },
    );

    let baseline_bytes = merge_available_models_with_ollama_local(
        &upstream_bytes,
        &gemini,
        "gemini-4-carbon",
        &[],
        "gpt-6.2-sol",
        &ollama,
        "gemma4:31b",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        None,
    )
    .expect("baseline merge");
    let baseline: Value = serde_json::from_slice(&baseline_bytes).unwrap();

    let custom_endpoints = vec![
        CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            enabled: true,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-reasoner".to_string(), "deepseek-chat".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
        CustomEndpointConfig {
            id: "vllm".to_string(),
            name: "Local vLLM".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            enabled: true,
            preset: None,
            enabled_models: vec!["meta-llama/Llama-3.3:70b".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
    ];

    let merged_bytes = merge_available_models_with_custom_endpoints(
        &upstream_bytes,
        &gemini,
        "gemini-4-carbon",
        &[],
        "gpt-6.2-sol",
        &ollama,
        "gemma4:31b",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        None,
        None,
        &custom_endpoints,
    )
    .expect("custom merge");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

    // Every existing provider's model entry and slot assignment must be 100% immutable.
    let baseline_models = baseline["models"].as_object().unwrap();
    let merged_models = merged["models"].as_object().unwrap();
    for (key, val) in baseline_models {
        assert_eq!(
            merged_models.get(key),
            Some(val),
            "existing model {key} shifted when custom endpoints were injected"
        );
    }

    // Custom models must land strictly in M1201..=M1299 (avoiding occupied M1200) with unique slots.
    let custom_keys = [
        "companion/custom--deepseek--deepseek-reasoner",
        "companion/custom--deepseek--deepseek-chat",
        "companion/custom--vllm--meta-llama~sLlama-3.3~c70b",
    ];
    let mut custom_slots = HashSet::new();
    for key in custom_keys {
        let slot = merged_models[key]["model"].as_str().expect("custom slot");
        let n = placeholder_number(slot);
        assert!(
            (1201..=1299).contains(&n),
            "custom model {key} got slot M{n} outside M1201..=M1299"
        );
        assert!(custom_slots.insert(n), "duplicate custom slot M{n}");
    }

    // Reordering endpoints keeps identical deterministic slot assignments.
    let reversed = vec![custom_endpoints[1].clone(), custom_endpoints[0].clone()];
    let reversed_bytes = merge_available_models_with_custom_endpoints(
        &upstream_bytes,
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &[],
        &HashMap::new(),
        None,
        None,
        &reversed,
    )
    .expect("reversed merge");
    let reversed_val: Value = serde_json::from_slice(&reversed_bytes).unwrap();
    for key in custom_keys {
        assert_eq!(
            reversed_val["models"][key]["model"], merged_models[key]["model"],
            "slot assignment for {key} must be independent of endpoint order"
        );
    }

    // Band exhaustion: fill 99 slots in M1200..=M1299 (leaving only M1299), admit 1 model, skip excess cleanly.
    let full_upstream = catalog_with_occupied_slots(1200..=1298);
    let partial_bytes = merge_available_models_with_custom_endpoints(
        &full_upstream,
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &[],
        &HashMap::new(),
        None,
        None,
        &custom_endpoints,
    )
    .expect("band full merge");
    let partial: Value = serde_json::from_slice(&partial_bytes).unwrap();
    let admitted: Vec<_> = partial["models"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| k.starts_with("companion/custom--"))
        .collect();
    assert_eq!(admitted.len(), 1);
    assert_eq!(
        admitted[0].0,
        "companion/custom--deepseek--deepseek-reasoner"
    );
    assert_eq!(admitted[0].1["model"], "MODEL_PLACEHOLDER_M1299");
}

#[test]
fn custom_openai_catalog_emits_full_model_details_parity_and_respects_capabilities() {
    use companion_core::{
        ChatCompletionCapabilities, CustomEndpointConfig, CustomManualModelConfig,
        CustomMaxTokensField, CustomReasoningEchoField, CustomReasoningRequestFormat,
    };

    let upstream = json!({
        "models": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": [] }]
        }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();

    let endpoints = vec![
        CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            enabled: true,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-reasoner".to_string(), "deepseek-chat".to_string()],
            manual_models: vec![CustomManualModelConfig {
                id: "deepseek-reasoner".to_string(),
                display_name: Some("DeepSeek R1".to_string()),
            }],
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
        CustomEndpointConfig {
            id: "vllm".to_string(),
            name: "vLLM Gateway".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            enabled: true,
            preset: None,
            enabled_models: vec!["org/custom--model:v1".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 300,
            capabilities: Some(ChatCompletionCapabilities {
                reasoning_text_echo_field: None,
                reasoning_request_format: CustomReasoningRequestFormat::None,
                max_tokens_field: CustomMaxTokensField::MaxTokens,
                send_stream_options_include_usage: true,
                repair_stringified_tool_args: false,
            }),
        },
        CustomEndpointConfig {
            id: "disabled-ep".to_string(),
            name: "Disabled".to_string(),
            base_url: "https://example.com/v1".to_string(),
            enabled: false,
            preset: None,
            enabled_models: vec!["hidden-model".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: Some(ChatCompletionCapabilities {
                reasoning_text_echo_field: Some(CustomReasoningEchoField::Reasoning),
                ..ChatCompletionCapabilities::default()
            }),
        },
    ];

    let merged_bytes = merge_available_models_with_custom_endpoints(
        &upstream_bytes,
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &[],
        &HashMap::new(),
        None,
        None,
        &endpoints,
    )
    .expect("merge custom endpoints");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().unwrap();

    // Disabled endpoint must be omitted completely.
    assert!(!models.contains_key("companion/custom--disabled-ep--hidden-model"));

    let reasoner = &models["companion/custom--deepseek--deepseek-reasoner"];
    assert_eq!(reasoner["displayName"], "DeepSeek R1 (DeepSeek)");
    assert_eq!(
        reasoner["modelUrl"],
        "gemini-api://custom--deepseek--deepseek-reasoner"
    );
    assert_eq!(reasoner["maxTokens"], 128_000);
    assert_eq!(reasoner["maxOutputTokens"], 32_768);
    assert_eq!(reasoner["supportsThinking"], true);
    assert_eq!(reasoner["supportsThoughtCirculation"], true);
    assert_eq!(reasoner["supportsImages"], false);
    assert_eq!(reasoner["supportsVideo"], false);
    assert_eq!(reasoner["supportsPdf"], false);
    assert_eq!(
        reasoner["supportedMimeTypes"],
        json!({ "text/plain": true })
    );
    assert_eq!(reasoner["apiProvider"], "API_PROVIDER_GOOGLE_GEMINI");
    assert_eq!(reasoner["modelProvider"], "MODEL_PROVIDER_GOOGLE");
    assert_eq!(reasoner["toolFormatterType"], "TOOL_FORMATTER_TYPE_NONE");
    assert_eq!(reasoner["quotaInfo"], json!({ "remainingFraction": 1.0 }));
    assert_eq!(
        reasoner["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::DeepSeek)
    );
    let checkpointer_raw = reasoner["modelExperiments"]["experiments"]
        ["CASCADE_USE_EXPERIMENT_CHECKPOINTER"]["stringValue"]
        .as_str()
        .expect("checkpointer stringValue");
    let checkpointer: Value = serde_json::from_str(checkpointer_raw).unwrap();
    assert_eq!(
        checkpointer["maxTokenLimit"],
        companion_core::compute_compaction_window(128_000, 32_768)
    );

    let chat = &models["companion/custom--deepseek--deepseek-chat"];
    assert_eq!(chat["displayName"], "deepseek-chat (DeepSeek)");

    let vllm = &models["companion/custom--vllm--org~scustom--model~cv1"];
    assert_eq!(vllm["displayName"], "org/custom--model:v1 (vLLM Gateway)");
    assert_eq!(
        vllm["modelUrl"],
        "gemini-api://custom--vllm--org~scustom--model~cv1"
    );
    assert_eq!(vllm["supportsThinking"], false);
    assert!(vllm.get("supportsThoughtCirculation").is_none());
    assert_eq!(
        vllm["iconDetails"],
        super::icons::model_icon_details_json(super::icons::ModelIconFamily::Custom)
    );

    let sort_ids: Vec<&str> = merged["agentModelSorts"][0]["groups"][0]["modelIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        sort_ids,
        vec![
            "companion/custom--deepseek--deepseek-reasoner",
            "companion/custom--deepseek--deepseek-chat",
            "companion/custom--vllm--org~scustom--model~cv1",
        ]
    );
}

#[test]
fn custom_openai_catalog_emits_grouped_thinking_levels_and_metadata_only_when_reported() {
    let mut model_metadata = std::collections::BTreeMap::new();
    model_metadata.insert(
        "deepseek-flash".to_string(),
        companion_core::CustomModelMetadata {
            display_name: Some("DeepSeek-V4.1-Flash".to_string()),
            context_window: Some(1_048_576),
            max_output_tokens: Some(393_216),
            supports_images: Some(true),
            effort_levels: vec![
                companion_core::RoutingEffort::Low,
                companion_core::RoutingEffort::High,
                companion_core::RoutingEffort::Max,
            ],
            default_effort: Some(companion_core::RoutingEffort::High),
        },
    );
    let custom_endpoints = vec![companion_core::CustomEndpointConfig {
        id: "deepseek".to_string(),
        name: "DeepSeek".to_string(),
        base_url: "https://api.deepseek.com/v1".to_string(),
        enabled: true,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-flash".to_string(), "deepseek-flat".to_string()],
        manual_models: Vec::new(),
        model_metadata,
        timeout_secs: 600,
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        capabilities: None,
    }];

    let upstream = json!({
        "models": {},
        "groupedModels": {},
        "agentModelSorts": [{
            "groups": [{ "modelIds": [] }]
        }]
    });
    let merged_bytes = merge_available_models_with_custom_endpoints(
        &serde_json::to_vec(&upstream).unwrap(),
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &[],
        &HashMap::new(),
        None,
        None,
        &custom_endpoints,
    )
    .unwrap();
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let models = merged["models"].as_object().unwrap();
    let grouped = merged["groupedModels"].as_object().unwrap();

    // Effort-bearing model expands into 3 variants inside M1200..=M1299 and groupedModels.
    let base_id = "companion/custom--deepseek--deepseek-flash";
    assert!(!models.contains_key(base_id));
    let group = grouped.get(base_id).expect("groupedModels entry");
    assert_eq!(group["displayName"], "DeepSeek-V4.1-Flash (DeepSeek)");
    assert_eq!(group["defaultThinkingSuffix"], "high");
    assert_eq!(
        group["supportedThinkingLevels"],
        json!([
            { "thinkingSuffix": "low", "thinkingDisplayName": "Low" },
            { "thinkingSuffix": "high", "thinkingDisplayName": "High" },
            { "thinkingSuffix": "max", "thinkingDisplayName": "Max" }
        ])
    );

    for (suffix, slug_eff, level) in [("low", "elow", 1), ("high", "ehigh", 3), ("max", "emax", 6)]
    {
        let variant = &models[&format!("{base_id}-{suffix}")];
        assert_eq!(
            variant["modelUrl"],
            format!("gemini-api://custom--deepseek--deepseek-flash~{slug_eff}")
        );
        assert_eq!(variant["thinkingLevel"], level);
        assert_eq!(variant["maxTokens"], 1_048_576);
        assert_eq!(variant["maxOutputTokens"], 128_000);
        assert_eq!(variant["supportsImages"], true);
        assert_eq!(variant["supportedMimeTypes"]["image/png"], true);
        let enum_num: u32 = variant["model"]
            .as_str()
            .unwrap()
            .strip_prefix("MODEL_PLACEHOLDER_M")
            .unwrap()
            .parse()
            .unwrap();
        assert!((1200..=1299).contains(&enum_num));
    }

    // Flat model without reported effort_levels stays a single ungrouped entry.
    let flat_id = "companion/custom--deepseek--deepseek-flat";
    assert!(models.contains_key(flat_id));
    assert!(!grouped.contains_key(flat_id));
    assert_eq!(models[flat_id]["supportsImages"], false);
    assert_eq!(models[flat_id]["maxTokens"], 128_000);
    assert_eq!(models[flat_id]["maxOutputTokens"], 32_768);
}

#[test]
fn custom_openai_icon_family_maps_vendors_and_falls_back_to_custom() {
    use super::icons::{ModelIconFamily, custom_openai_icon_family};

    let cases = [
        ("deepseek-reasoner", ModelIconFamily::DeepSeek),
        ("deepseek-ai/DeepSeek-V3", ModelIconFamily::DeepSeek),
        ("gpt-4o", ModelIconFamily::OpenAi),
        ("openai/gpt-4.1-mini", ModelIconFamily::OpenAi),
        ("o1", ModelIconFamily::OpenAi),
        ("o3-mini", ModelIconFamily::OpenAi),
        ("o4-mini", ModelIconFamily::OpenAi),
        ("claude-sonnet-4-5", ModelIconFamily::Claude),
        ("anthropic/claude-3.7-sonnet", ModelIconFamily::Claude),
        ("qwen-max", ModelIconFamily::Qwen),
        ("Qwen/Qwen2.5-72B-Instruct", ModelIconFamily::Qwen),
        ("llama-3.3-70b-instruct", ModelIconFamily::Meta),
        ("meta-llama/Llama-3.3-70B", ModelIconFamily::Meta),
        ("meta-llama-3-8b", ModelIconFamily::Meta),
        ("mistral-large-latest", ModelIconFamily::Mistral),
        ("mistralai/Mistral-Small", ModelIconFamily::Mistral),
        ("kimi-k2", ModelIconFamily::Kimi),
        ("moonshot-v1-8k", ModelIconFamily::Kimi),
        ("moonshotai/kimi-k2-0905", ModelIconFamily::Kimi),
        ("glm-4.5", ModelIconFamily::Zai),
        ("z-ai/glm-5", ModelIconFamily::Zai),
        ("zai-org/chat-4", ModelIconFamily::Zai),
        ("MiniMax-M2.5", ModelIconFamily::MiniMax),
        ("grok-3", ModelIconFamily::Xai),
        ("x-ai/grok-4", ModelIconFamily::Xai),
        ("gemma-3-27b", ModelIconFamily::Gemma),
        ("gemini-2.5-pro", ModelIconFamily::Gemini),
        (
            "companion/custom--deepseek--deepseek-reasoner",
            ModelIconFamily::DeepSeek,
        ),
        (
            "models/custom--vllm--meta-llama~sLlama-3.3~c70b",
            ModelIconFamily::Meta,
        ),
        ("my-private-model", ModelIconFamily::Custom),
        ("acme/internal-70b", ModelIconFamily::Custom),
        ("gptx", ModelIconFamily::Custom),
        ("o3x", ModelIconFamily::Custom),
        ("claudette", ModelIconFamily::Custom),
        ("grokked", ModelIconFamily::Custom),
        ("glmx", ModelIconFamily::Custom),
    ];

    for (input, expected) in cases {
        let actual = custom_openai_icon_family(input);
        assert_ne!(
            actual,
            ModelIconFamily::OpenCode,
            "custom icon family must never fall back to OpenCode for {input:?}"
        );
        assert_eq!(actual, expected, "unexpected icon family for {input:?}");
    }
}
