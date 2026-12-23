use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::routing::post;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use super::*;

const TEST_CSRF_SECRET: &str = "csrf-secret-test-01234567-89ab-cdef";

fn encode_connect_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(flags);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

async fn spawn_ipv4_router(router: Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind 127.0.0.1");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    (port, handle)
}

#[test]
fn from_env_values_returns_none_when_absent_and_validates_when_present() {
    assert!(LsClient::from_env_values(None, None).unwrap().is_none());
    assert!(
        LsClient::from_env_values(Some("localhost:64482"), None)
            .unwrap()
            .is_none()
    );
    assert!(
        LsClient::from_env_values(None, Some(TEST_CSRF_SECRET))
            .unwrap()
            .is_none()
    );
    assert!(
        LsClient::from_env_values(Some(""), Some(TEST_CSRF_SECRET))
            .unwrap()
            .is_none()
    );
    assert!(
        LsClient::from_env_values(Some("localhost:64482"), Some(""))
            .unwrap()
            .is_none()
    );

    let err_ep =
        LsClient::from_env_values(Some("https://evil.example:443"), Some(TEST_CSRF_SECRET))
            .expect_err("https endpoint must fail");
    assert!(matches!(err_ep, LsError::InvalidEndpoint(_)));
    assert!(!err_ep.to_string().contains(TEST_CSRF_SECRET));

    let err_tok = LsClient::from_env_values(Some("localhost:64482"), Some("bad\ntoken"))
        .expect_err("control char token must fail");
    assert_eq!(err_tok, LsError::InvalidToken);
    assert!(!err_tok.to_string().contains("bad"));

    let client = LsClient::from_env_values(Some("localhost:64482"), Some(TEST_CSRF_SECRET))
        .expect("valid env")
        .expect("some client");
    assert_eq!(client.endpoint().host(), LsHost::Localhost);
    assert_eq!(client.endpoint().port(), 64482);
    assert_eq!(client.resolved_family_host(), None);

    let debug = format!("{client:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains(TEST_CSRF_SECRET));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dual_csrf_headers_identity_encoding_and_redacted_errors() {
    let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let captured_clone = Arc::clone(&captured);

    let (port, handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(move |headers: HeaderMap, body: Bytes| {
            let cap = Arc::clone(&captured_clone);
            async move {
                let mut pairs = Vec::new();
                for (k, v) in &headers {
                    if let Ok(s) = v.to_str() {
                        pairs.push((k.as_str().to_string(), s.to_string()));
                    }
                }
                *cap.lock().await = pairs;
                assert_eq!(body.as_ref(), b"{}");
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{
                        "clientModelConfigs": [
                            {
                                "label": "Gemini 4 Hydrogen (AI Studio) (Medium)",
                                "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M335" },
                                "provider": "MODEL_PROVIDER_GOOGLE",
                                "modelUrl": "gemini-api://gemini-4-hydrogen",
                                "modelId": "companion/gemini-4-hydrogen-medium",
                                "contextWindowOptions": [{"name": "1M", "expensive": false}],
                                "unknownFutureField": { "nested": [1, 2, 3] }
                            }
                        ]
                    }"#,
                )
            }
        }),
    ))
    .await;

    let endpoint = LsEndpoint::parse(&format!("localhost:{port}")).unwrap();
    let token = CsrfToken::parse(TEST_CSRF_SECRET).unwrap();
    let client = LsClient::new(endpoint, token).unwrap();

    let configs = client
        .get_cascade_model_config_data()
        .await
        .expect("model config RPC");
    assert_eq!(configs.len(), 1);
    assert_eq!(
        configs[0].model_id.as_deref(),
        Some("companion/gemini-4-hydrogen-medium")
    );
    assert_eq!(
        configs[0].model_url.as_deref(),
        Some("gemini-api://gemini-4-hydrogen")
    );
    assert_eq!(
        configs[0]
            .model_or_alias
            .as_ref()
            .and_then(|m| m.model.as_deref()),
        Some("MODEL_PLACEHOLDER_M335")
    );
    assert_eq!(client.resolved_family_host(), Some(LsHost::Ipv4));

    let seen = captured.lock().await;
    let find_hdr = |name: &str| {
        seen.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(
        find_hdr(HEADER_ANTIGRAVITY_CSRF_TOKEN),
        Some(TEST_CSRF_SECRET)
    );
    assert_eq!(find_hdr(HEADER_CODEIUM_CSRF_TOKEN), Some(TEST_CSRF_SECRET));
    assert_eq!(find_hdr("accept-encoding"), Some("identity"));
    assert_eq!(find_hdr(HEADER_CONNECT_PROTOCOL_VERSION), Some("1"));
    assert_eq!(find_hdr("content-type"), Some("application/json"));
    handle.abort();

    // Error status mapping (401, 403, 404, 501, 500) never echoes body or CSRF secret
    for (status, expected) in [
        (
            StatusCode::UNAUTHORIZED,
            LsError::Unauthenticated {
                rpc: "GetCascadeModelConfigData",
            },
        ),
        (
            StatusCode::FORBIDDEN,
            LsError::PermissionDenied {
                rpc: "GetCascadeModelConfigData",
            },
        ),
        (
            StatusCode::NOT_FOUND,
            LsError::Unimplemented {
                rpc: "GetCascadeModelConfigData",
            },
        ),
        (
            StatusCode::NOT_IMPLEMENTED,
            LsError::Unimplemented {
                rpc: "GetCascadeModelConfigData",
            },
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            LsError::HttpStatus {
                rpc: "GetCascadeModelConfigData",
                status: 500,
            },
        ),
    ] {
        let (err_port, err_handle) = spawn_ipv4_router(Router::new().route(
            RPC_GET_CASCADE_MODEL_CONFIG_DATA,
            post(move || async move { (status, "SENSITIVE_PROMPT_OR_TOKEN_BODY") }),
        ))
        .await;
        let ep = LsEndpoint::parse(&format!("127.0.0.1:{err_port}")).unwrap();
        let tok = CsrfToken::parse(TEST_CSRF_SECRET).unwrap();
        let err_client = LsClient::new(ep, tok).unwrap();
        let err = err_client
            .get_cascade_model_config_data()
            .await
            .expect_err("non-200 must error");
        assert_eq!(err, expected);
        assert!(!err.to_string().contains("SENSITIVE_PROMPT_OR_TOKEN_BODY"));
        assert!(!err.to_string().contains(TEST_CSRF_SECRET));
        assert!(!format!("{err:?}").contains(TEST_CSRF_SECRET));
        err_handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ipv4_to_ipv6_loopback_latch_retries_once_and_latches_ipv6() {
    let mut bound = None;
    for _ in 0..16 {
        let candidate = crate::alloc_test_loopback_port();
        match TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, candidate)).await {
            Ok(listener) => {
                bound = Some((candidate, listener));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(_) => {
                // Host environment lacks IPv6 loopback; skip cleanly without failing.
                return;
            }
        }
    }
    let (port, v6_listener) = bound.expect("allocate free [::1] loopback port within 16 tries");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(move || {
            let h = Arc::clone(&hits_clone);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"clientModelConfigs":[]}"#,
                )
            }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(v6_listener, router).await;
    });
    tokio::task::yield_now().await;

    let endpoint = LsEndpoint::parse(&format!("localhost:{port}")).unwrap();
    let token = CsrfToken::parse(TEST_CSRF_SECRET).unwrap();
    // Use 5s connect/unary budget so Windows loopback IPv4 SYN refusal (~2s) never flakes.
    let client = LsClient::with_timeouts(
        endpoint,
        token,
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
    .unwrap();

    // First call tries 127.0.0.1 -> connect refused -> retries [::1] and latches IPv6.
    let first = client
        .get_cascade_model_config_data()
        .await
        .expect("IPv6 fallback must succeed");
    assert!(first.is_empty());
    assert_eq!(client.resolved_family_host(), Some(LsHost::Ipv6));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Second call goes directly to latched [::1].
    let second = client
        .get_cascade_model_config_data()
        .await
        .expect("latched IPv6 second call");
    assert!(second.is_empty());
    assert_eq!(client.resolved_family_host(), Some(LsHost::Ipv6));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_302_redirects_and_compressed_content_encoding_fail_closed() {
    // 302 redirect MUST NOT be followed
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_clone = Arc::clone(&target_hits);
    let (redir_port, redir_handle) = spawn_ipv4_router(
        Router::new()
            .route(
                RPC_GET_CASCADE_MODEL_CONFIG_DATA,
                post(|| async {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, HeaderValue::from_static("/exfil"))],
                        "",
                    )
                }),
            )
            .route(
                "/exfil",
                post(move || {
                    let hits = Arc::clone(&target_hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::OK, r#"{"clientModelConfigs":[]}"#)
                    }
                }),
            ),
    )
    .await;

    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{redir_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    let err = client
        .get_cascade_model_config_data()
        .await
        .expect_err("302 redirect must be rejected");
    assert_eq!(
        err,
        LsError::Redirect {
            rpc: "GetCascadeModelConfigData"
        }
    );
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    redir_handle.abort();

    // Content-Encoding: gzip -> fail closed UnsupportedCompression
    let (gzip_port, gzip_handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(|| async {
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CONTENT_ENCODING, "gzip"),
                ],
                r#"{"clientModelConfigs":[]}"#,
            )
        }),
    ))
    .await;
    let gzip_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{gzip_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        gzip_client
            .get_cascade_model_config_data()
            .await
            .expect_err("gzip content-encoding must fail closed"),
        LsError::UnsupportedCompression {
            rpc: "GetCascadeModelConfigData"
        }
    );
    gzip_handle.abort();

    // Connect-Content-Encoding: gzip -> fail closed UnsupportedCompression
    let (connect_gzip_port, connect_gzip_handle) = spawn_ipv4_router(Router::new().route(
        RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES,
        post(|| async {
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    ),
                    (
                        HeaderName::from_static(HEADER_CONNECT_CONTENT_ENCODING),
                        HeaderValue::from_static("gzip"),
                    ),
                ],
                "",
            )
        }),
    ))
    .await;
    let connect_gzip_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{connect_gzip_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        connect_gzip_client
            .subscribe_to_summaries()
            .await
            .expect_err("gzip connect-content-encoding must fail closed"),
        LsError::UnsupportedCompression {
            rpc: "JetboxSubscribeToSummaries"
        }
    );
    connect_gzip_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enforces_unary_2_mib_and_4_mib_response_size_caps() {
    // (a) GetCascadeModelConfigData > 2 MiB rejected via streaming chunked body
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await;
            let chunk = vec![b'a'; 64 * 1024];
            let hdr = format!("{:x}\r\n", chunk.len());
            for _ in 0..((MAX_LS_MODEL_CONFIG_BYTES / chunk.len()) + 1) {
                if sock.write_all(hdr.as_bytes()).await.is_err()
                    || sock.write_all(&chunk).await.is_err()
                    || sock.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
            }
            let _ = sock.write_all(b"0\r\n\r\n").await;
        }
    });
    tokio::task::yield_now().await;

    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        client
            .get_cascade_model_config_data()
            .await
            .expect_err("2 MiB cap must trigger"),
        LsError::ResponseTooLarge {
            rpc: "GetCascadeModelConfigData",
            max_bytes: MAX_LS_MODEL_CONFIG_BYTES,
        }
    );
    handle.abort();

    // (b) GetCascadeTrajectorySteps > 4 MiB rejected upfront via Content-Length
    let cl_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let cl_port = cl_listener.local_addr().unwrap().port();
    let cl_handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = cl_listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let oversized = MAX_LS_RESPONSE_BYTES + 1;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {oversized}\r\n\r\n"
            );
            let _ = sock.write_all(headers.as_bytes()).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    tokio::task::yield_now().await;
    let cl_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{cl_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cl_client
            .get_cascade_trajectory_steps("conv-123456", 0)
            .await
            .expect_err("4 MiB cap must trigger"),
        LsError::ResponseTooLarge {
            rpc: "GetCascadeTrajectorySteps",
            max_bytes: MAX_LS_RESPONSE_BYTES,
        }
    );
    cl_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allowlist_dtos_parse_string_and_numeric_int64_ignore_prompts_and_parse_3way_fingerprints()
{
    let captured_steps_req = Arc::new(Mutex::new(String::new()));
    let captured_steps_req_clone = Arc::clone(&captured_steps_req);

    let (port, handle) = spawn_ipv4_router(
        Router::new()
            .route(
                RPC_GET_CASCADE_TRAJECTORY_STEPS,
                post(move |body: Bytes| {
                    let cap = Arc::clone(&captured_steps_req_clone);
                    async move {
                        *cap.lock().await = String::from_utf8_lossy(&body).to_string();
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{
                                "steps": [
                                    {
                                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                        "status": "CORTEX_STEP_STATUS_DONE",
                                        "plannerResponse": {
                                            "response": "SECRET_ASSISTANT_TEXT_MUST_BE_IGNORED",
                                            "thinking": "SECRET_THINKING_TEXT"
                                        },
                                        "userInput": {
                                            "items": [{"text": "SECRET_USER_PROMPT"}]
                                        },
                                        "metadata": {
                                            "createdAt": "2026-11-26T18:57:30.100Z",
                                            "viewableAt": "2026-11-26T18:57:30.510Z",
                                            "finishedGeneratingAt": "2026-11-26T18:57:33.098Z",
                                            "completedAt": "2026-11-26T18:57:33.098Z",
                                            "startedAt": "2026-11-26T18:57:33.098Z",
                                            "generatorModel": "MODEL_PLACEHOLDER_M335",
                                            "modelUsage": {
                                                "model": "MODEL_PLACEHOLDER_M335",
                                                "inputTokens": "2177",
                                                "outputTokens": "335",
                                                "cacheReadTokens": "32952",
                                                "cacheWriteTokens": 0,
                                                "responseOutputTokens": "283",
                                                "thinkingOutputTokens": 52,
                                                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                                "responseId": "G4EIa9nlDOGfur8P9r-ngQo",
                                                "responseHeader": {
                                                    "responseId": "G4EIa9nlDOGfur8P9r-ngQo",
                                                    "x-secret-cookie": "must-not-be-captured"
                                                }
                                            },
                                            "retryInfos": [
                                                {
                                                    "sherlogLink": "https://internal/secret",
                                                    "error": "transient error text ignored",
                                                    "retryReason": "RETRY_REASON_API_RETRYABLE",
                                                    "usage": { "model": "MODEL_PLACEHOLDER_M335" }
                                                },
                                                {
                                                    "usage": {
                                                        "model": "MODEL_PLACEHOLDER_M335",
                                                        "inputTokens": 2177,
                                                        "outputTokens": 335,
                                                        "cacheReadTokens": 32952,
                                                        "responseOutputTokens": 283,
                                                        "thinkingOutputTokens": 52,
                                                        "responseId": "G4EIa9nlDOGfur8P9r-ngQo"
                                                    }
                                                }
                                            ]
                                        }
                                    },
                                    {
                                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                        "status": "CORTEX_STEP_STATUS_DONE",
                                        "metadata": {
                                            "generatorModel": "MODEL_PLACEHOLDER_M467",
                                            "modelUsage": {
                                                "model": "MODEL_PLACEHOLDER_M467",
                                                "inputTokens": 1000,
                                                "outputTokens": 200,
                                                "apiProvider": "API_PROVIDER_GOOGLE_VERTEX",
                                                "responseId": "AJ8Ia5zbOOCR9LsPw_yNoQs",
                                                "responseHeader": { "sessionID": "builtin-session-1" }
                                            }
                                        }
                                    },
                                    {
                                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                                        "status": "CORTEX_STEP_STATUS_DONE",
                                        "metadata": {
                                            "generatorModel": "MODEL_GOOGLE_GEMINI_INTERNAL_BYOM",
                                            "modelInfo": {
                                                "modelId": "MODEL_GOOGLE_GEMINI_INTERNAL_BYOM",
                                                "modelName": "gemini-4-hydrogen",
                                                "modelUrl": "gemini-api://gemini-4-hydrogen",
                                                "displayName": "Custom Direct"
                                            },
                                            "modelUsage": {
                                                "inputTokens": "500",
                                                "outputTokens": "100",
                                                "responseHeader": {
                                                    "responseId": "direct-resp-1",
                                                    "sessionId": "direct-session-lower"
                                                }
                                            }
                                        }
                                    }
                                ]
                            }"#,
                        )
                    }
                }),
            )
            .route(
                RPC_GET_ALL_CASCADE_TRAJECTORIES,
                post(|| async {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{
                            "trajectorySummaries": {
                                "sub-123456": {
                                    "summary": "SECRET_USER_PROMPT_SUMMARY_MUST_BE_IGNORED",
                                    "workspaces": [
                                        {
                                            "workspaceFolderAbsoluteUri": "file:///workspace/acme-web",
                                            "gitRootAbsoluteUri": "file:///workspace/acme-root",
                                            "secretExtra": "MUST_NOT_BE_CAPTURED"
                                        }
                                    ],
                                    "trajectoryId": "traj-abc",
                                    "trajectoryType": "CORTEX_TRAJECTORY_TYPE_CASCADE",
                                    "stepCount": 42,
                                    "status": "CASCADE_RUN_STATUS_IDLE",
                                    "source": "CORTEX_TRAJECTORY_SOURCE_CASCADE_CLIENT",
                                    "createdTime": "2026-11-26T18:00:00Z",
                                    "lastModifiedTime": "2026-11-26T18:59:00Z",
                                    "trajectoryMetadata": {
                                        "parentConversationId": "root-123456",
                                        "rootConversationId": "root-123456",
                                        "nestingDepth": 1
                                    }
                                }
                            }
                        }"#,
                    )
                }),
            ),
    )
    .await;

    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let steps = client
        .get_cascade_trajectory_steps("conv-a1262862", 10)
        .await
        .expect("steps RPC");
    assert_eq!(steps.len(), 3);

    // Verify request payload enforces PROD_UI (2) and disableRehydration: true
    let sent_req = captured_steps_req.lock().await.clone();
    assert!(sent_req.contains(r#""cascadeId":"conv-a1262862""#));
    assert!(sent_req.contains(r#""stepOffset":10"#));
    assert!(sent_req.contains(r#""trajectoryVerbosity":2"#));
    assert!(sent_req.contains(r#""disableRehydration":true"#));

    // Verify step 0: string + numeric int64 parsing, proxy fingerprint, retryInfos
    let s0_meta = steps[0].metadata.as_ref().unwrap();
    let s0_usage = s0_meta.model_usage.as_ref().unwrap();
    assert_eq!(
        steps[0].step_type.as_deref(),
        Some("CORTEX_STEP_TYPE_PLANNER_RESPONSE")
    );
    assert_eq!(s0_usage.input_tokens, 2177);
    assert_eq!(s0_usage.output_tokens, 335);
    assert_eq!(s0_usage.cache_read_tokens, 32952);
    assert_eq!(s0_usage.cache_write_tokens, 0);
    assert_eq!(s0_usage.response_output_tokens, 283);
    assert_eq!(s0_usage.thinking_output_tokens, 52);
    assert_eq!(
        s0_usage.response_id.as_deref(),
        Some("G4EIa9nlDOGfur8P9r-ngQo")
    );
    let fp0 = s0_usage.response_header.as_ref().unwrap();
    assert!(fp0.has_response_id());
    assert!(!fp0.has_builtin_session_id());
    assert!(!fp0.has_direct_session_id());
    assert_eq!(s0_meta.retry_infos.len(), 2);
    assert_eq!(
        s0_meta.retry_infos[0].usage.as_ref().unwrap().input_tokens,
        0
    );
    assert_eq!(
        s0_meta.retry_infos[1].usage.as_ref().unwrap().input_tokens,
        2177
    );

    // Verify step 1: built-in CodeAssistClient fingerprint (`sessionID` upper)
    let fp1 = steps[1]
        .metadata
        .as_ref()
        .unwrap()
        .model_usage
        .as_ref()
        .unwrap()
        .response_header
        .as_ref()
        .unwrap();
    assert!(fp1.has_builtin_session_id());
    assert!(!fp1.has_direct_session_id());

    // Verify step 2: direct AI Studio fingerprint (`responseId` + `sessionId` lower) + modelInfo
    let s2_meta = steps[2].metadata.as_ref().unwrap();
    let fp2 = s2_meta
        .model_usage
        .as_ref()
        .unwrap()
        .response_header
        .as_ref()
        .unwrap();
    assert!(fp2.has_response_id());
    assert!(fp2.has_direct_session_id());
    assert!(!fp2.has_builtin_session_id());
    assert_eq!(
        s2_meta.model_info.as_ref().unwrap().model_url.as_deref(),
        Some("gemini-api://gemini-4-hydrogen")
    );

    // Ensure prompt/secret strings were never retained anywhere in Debug output
    let steps_debug = format!("{steps:?}");
    assert!(!steps_debug.contains("SECRET_ASSISTANT_TEXT"));
    assert!(!steps_debug.contains("SECRET_USER_PROMPT"));
    assert!(!steps_debug.contains("must-not-be-captured"));
    assert!(!steps_debug.contains("https://internal/secret"));

    // Verify GetAllCascadeTrajectories allowlist DTO
    let summaries = client
        .get_all_cascade_trajectories(false)
        .await
        .expect("get_all_cascade_trajectories");
    assert_eq!(summaries.len(), 1);
    let sub = summaries.get("sub-123456").expect("subagent summary");
    assert_eq!(sub.trajectory_id.as_deref(), Some("traj-abc"));
    assert_eq!(sub.step_count, 42);
    let meta = sub.trajectory_metadata.as_ref().unwrap();
    assert_eq!(meta.parent_conversation_id.as_deref(), Some("root-123456"));
    assert_eq!(meta.root_conversation_id.as_deref(), Some("root-123456"));
    assert_eq!(meta.nesting_depth, 1);
    assert_eq!(sub.workspaces.len(), 1);
    assert_eq!(
        sub.workspaces[0].workspace_folder_absolute_uri.as_deref(),
        Some("file:///workspace/acme-web")
    );
    assert_eq!(
        sub.workspaces[0].git_root_absolute_uri.as_deref(),
        Some("file:///workspace/acme-root")
    );
    let summaries_debug = format!("{summaries:?}");
    assert!(!summaries_debug.contains("SECRET_USER_PROMPT_SUMMARY"));
    assert!(!summaries_debug.contains("MUST_NOT_BE_CAPTURED"));
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_stream_parses_split_chunks_clean_endstream_and_error_codes_fail_closed() {
    // (a) Multi-frame response split across odd/1-byte TCP chunks + clean 0x02 EndStream
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received_req_bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let received_req_bytes_clone = Arc::clone(&received_req_bytes);

    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = vec![0u8; 4096];
            let mut total = 0usize;
            loop {
                let n = sock.read(&mut req_buf[total..]).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                total += n;
                if let Some(pos) = req_buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                    let body_start = pos + 4;
                    if total >= body_start + CONNECT_STREAM_EMPTY_JSON_ENVELOPE.len() {
                        break;
                    }
                }
            }
            *received_req_bytes_clone.lock().await = req_buf[..total].to_vec();

            let mut stream_bytes = Vec::new();
            stream_bytes.extend_from_slice(&encode_connect_frame(
                0x00,
                br#"{"updates":{"conv-1":{"trajectoryId":"t1","stepCount":5,"summary":"IGNORED"}}}"#,
            ));
            stream_bytes.extend_from_slice(&encode_connect_frame(
                0x00,
                br#"{"updates":{"conv-2":{"trajectoryId":"t2","stepCount":12}},"deletes":["conv-old"]}"#,
            ));
            stream_bytes.extend_from_slice(&encode_connect_frame(CONNECT_FLAG_END_STREAM, b"{}"));

            let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: application/connect+json\r\nTransfer-Encoding: chunked\r\n\r\n";
            let _ = sock.write_all(resp_head.as_bytes()).await;

            // Drip in awkward 1-byte and 3-byte chunks across envelope boundaries!
            let mut idx = 0;
            let mut step = 1;
            while idx < stream_bytes.len() {
                let end = (idx + step).min(stream_bytes.len());
                let slice = &stream_bytes[idx..end];
                let chunk = format!("{:x}\r\n", slice.len());
                let _ = sock.write_all(chunk.as_bytes()).await;
                let _ = sock.write_all(slice).await;
                let _ = sock.write_all(b"\r\n").await;
                let _ = sock.flush().await;
                idx = end;
                step = if step == 1 {
                    3
                } else if step == 3 {
                    7
                } else {
                    1
                };
            }
            let _ = sock.write_all(b"0\r\n\r\n").await;
        }
    });
    tokio::task::yield_now().await;

    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    let mut stream = client
        .subscribe_to_summaries()
        .await
        .expect("open Connect summary stream");

    let d1 = stream
        .next_delta()
        .await
        .expect("frame 1 ok")
        .expect("frame 1 some");
    assert_eq!(d1.updates.len(), 1);
    assert_eq!(d1.updates["conv-1"].step_count, 5);
    assert_eq!(d1.updates["conv-1"].trajectory_id.as_deref(), Some("t1"));

    let d2 = stream
        .next_delta()
        .await
        .expect("frame 2 ok")
        .expect("frame 2 some");
    assert_eq!(d2.updates["conv-2"].step_count, 12);
    assert_eq!(d2.deletes, vec!["conv-old".to_string()]);

    // Clean EndStream 0x02 {} returns Ok(None)
    assert_eq!(stream.next_delta().await.expect("clean endstream"), None);
    assert_eq!(stream.next_delta().await.expect("subsequent eof"), None);

    // Verify exact Connect streaming request headers + 7-byte envelope body
    let raw_req = received_req_bytes.lock().await;
    let head_end = raw_req
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let head_str = String::from_utf8_lossy(&raw_req[..head_end]).to_ascii_lowercase();
    assert!(head_str.contains("content-type: application/connect+json"));
    assert!(head_str.contains("connect-protocol-version: 1"));
    assert!(head_str.contains("connect-accept-encoding: identity"));
    assert!(head_str.contains("accept-encoding: identity"));
    assert!(head_str.contains(&format!(
        "{HEADER_ANTIGRAVITY_CSRF_TOKEN}: {}",
        TEST_CSRF_SECRET.to_ascii_lowercase()
    )));
    assert!(head_str.contains(&format!(
        "{HEADER_CODEIUM_CSRF_TOKEN}: {}",
        TEST_CSRF_SECRET.to_ascii_lowercase()
    )));
    assert_eq!(
        &raw_req[head_end + 4..head_end + 4 + 7],
        &CONNECT_STREAM_EMPTY_JSON_ENVELOPE
    );
    handle.abort();

    // (b) Compressed Connect frame (flags & 0x01 != 0) fails closed immediately
    let (comp_port, comp_handle) = spawn_ipv4_router(Router::new().route(
        RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES,
        post(|| async {
            let frame = encode_connect_frame(CONNECT_FLAG_COMPRESSED, b"compressed-bytes");
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/connect+json")],
                frame,
            )
        }),
    ))
    .await;
    let comp_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{comp_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    let mut comp_stream = comp_client.subscribe_to_summaries().await.unwrap();
    assert_eq!(
        comp_stream
            .next_delta()
            .await
            .expect_err("compressed frame must fail closed"),
        LsError::UnsupportedCompression {
            rpc: "JetboxSubscribeToSummaries"
        }
    );
    comp_handle.abort();

    // (c) Oversized Connect frame (> 4 MiB header length) fails closed BEFORE waiting for body
    let (big_port, big_handle) = spawn_ipv4_router(Router::new().route(
        RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES,
        post(|| async {
            let mut bad_hdr = Vec::with_capacity(5);
            bad_hdr.push(0x00);
            bad_hdr.extend_from_slice(&((MAX_LS_RESPONSE_BYTES as u32) + 1).to_be_bytes());
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/connect+json")],
                bad_hdr,
            )
        }),
    ))
    .await;
    let big_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{big_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    let mut big_stream = big_client.subscribe_to_summaries().await.unwrap();
    assert_eq!(
        big_stream
            .next_delta()
            .await
            .expect_err("oversized frame header must fail closed"),
        LsError::ResponseTooLarge {
            rpc: "JetboxSubscribeToSummaries",
            max_bytes: MAX_LS_RESPONSE_BYTES,
        }
    );
    big_handle.abort();

    // (d) EndStream 0x02 error mapping (`unimplemented`, `permission_denied`, `unauthenticated`, other)
    for (code_str, expected_err) in [
        (
            "unimplemented",
            LsError::Unimplemented {
                rpc: "JetboxSubscribeToSummaries",
            },
        ),
        (
            "permission_denied",
            LsError::PermissionDenied {
                rpc: "JetboxSubscribeToSummaries",
            },
        ),
        (
            "unauthenticated",
            LsError::Unauthenticated {
                rpc: "JetboxSubscribeToSummaries",
            },
        ),
        (
            "failed_precondition",
            LsError::ConnectError {
                rpc: "JetboxSubscribeToSummaries",
                code: "failed_precondition".to_string(),
            },
        ),
    ] {
        let payload = format!(
            r#"{{"error":{{"code":"{code_str}","message":"jetbox summaries store not initialized"}}}}"#
        );
        let frame = encode_connect_frame(CONNECT_FLAG_END_STREAM, payload.as_bytes());
        let (e_port, e_handle) = spawn_ipv4_router(Router::new().route(
            RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES,
            post(move || {
                let f = frame.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/connect+json")],
                        f,
                    )
                }
            }),
        ))
        .await;
        let e_client = LsClient::new(
            LsEndpoint::parse(&format!("127.0.0.1:{e_port}")).unwrap(),
            CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
        )
        .unwrap();
        let mut e_stream = e_client.subscribe_to_summaries().await.unwrap();
        let err = e_stream
            .next_delta()
            .await
            .expect_err("endstream error must fail");
        assert_eq!(err, expected_err);
        assert!(!err.to_string().contains("store not initialized"));
        e_handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_cascade_trajectory_generator_metadata_parses_str_and_num_ignores_unknown_and_sends_include_messages_false()
 {
    let captured = Arc::new(tokio::sync::Mutex::new(
        Option::<(HeaderMap, Vec<u8>)>::None,
    ));
    let captured_clone = Arc::clone(&captured);

    let app = Router::new().route(
        RPC_GET_CASCADE_TRAJECTORY_GENERATOR_METADATA,
        post(move |headers: HeaderMap, body: Bytes| {
            let captured = Arc::clone(&captured_clone);
            async move {
                *captured.lock().await = Some((headers, body.to_vec()));
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{
                        "generatorMetadata": [
                            {
                                "unknownTopField": {"nested": [1, 2, 3]},
                                "chatModel": {
                                    "extraChatModelField": "ignored",
                                    "systemPrompt": "ignored large prompt",
                                    "tools": [{"name": "ignored"}],
                                    "model": "MODEL_PLACEHOLDER_M467",
                                    "responseModel": "gemini-4-neon",
                                    "modelDisplayName": "Gemini 4 Neon",
                                    "usage": {
                                        "model": "MODEL_PLACEHOLDER_M467",
                                        "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                        "inputTokens": "1024",
                                        "outputTokens": "256",
                                        "responseHeader": {
                                            "sessionID": "agyc_proxy_sess"
                                        }
                                    },
                                    "chatStartMetadata": {
                                        "contextWindowMetadata": {
                                            "maxContextTokens": "512000",
                                            "estimatedTokensUsed": "77000"
                                        }
                                    }
                                }
                            },
                            {
                                "chatModel": {
                                    "model": 467,
                                    "chatStartMetadata": {
                                        "contextWindowMetadata": {
                                            "maxContextTokens": 200000
                                        }
                                    }
                                }
                            },
                            {
                                "chatModel": {
                                    "chatStartMetadata": {
                                        "contextWindowMetadata": {
                                            "maxContextTokens": 0
                                        }
                                    }
                                }
                            },
                            {
                                "chatModel": {}
                            }
                        ]
                    }"#,
                )
            }
        }),
    );

    let (port, handle) = spawn_ipv4_router(app).await;
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let entries = client
        .get_cascade_trajectory_generator_metadata("cascade-abc", 3)
        .await
        .expect("generator metadata should parse");
    handle.abort();

    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].max_context_tokens(), Some(512_000));
    let chat0 = entries[0].chat_model.as_ref().expect("chat_model 0");
    assert_eq!(chat0.model.as_deref(), Some("MODEL_PLACEHOLDER_M467"));
    assert_eq!(chat0.response_model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(chat0.model_display_name.as_deref(), Some("Gemini 4 Neon"));
    let usage0 = chat0.usage.as_ref().expect("usage 0");
    assert_eq!(usage0.model.as_deref(), Some("MODEL_PLACEHOLDER_M467"));
    assert_eq!(
        usage0.api_provider.as_deref(),
        Some("API_PROVIDER_GOOGLE_GEMINI")
    );
    assert_eq!(usage0.input_tokens, 1024);
    assert_eq!(usage0.output_tokens, 256);
    assert_eq!(
        usage0
            .response_header
            .as_ref()
            .and_then(|h| h.session_id_upper.as_deref()),
        Some("agyc_proxy_sess")
    );
    assert_eq!(entries[1].max_context_tokens(), Some(200_000));
    assert_eq!(
        entries[1]
            .chat_model
            .as_ref()
            .and_then(|c| c.model.as_deref()),
        Some("467")
    );
    assert_eq!(entries[2].max_context_tokens(), None);
    assert_eq!(entries[3].max_context_tokens(), None);

    let (req_headers, req_body) = captured
        .lock()
        .await
        .clone()
        .expect("request should have been captured");
    assert_eq!(
        req_headers
            .get(HEADER_ANTIGRAVITY_CSRF_TOKEN)
            .and_then(|v| v.to_str().ok()),
        Some(TEST_CSRF_SECRET)
    );
    assert_eq!(
        req_headers
            .get(HEADER_CODEIUM_CSRF_TOKEN)
            .and_then(|v| v.to_str().ok()),
        Some(TEST_CSRF_SECRET)
    );
    let req_json: serde_json::Value =
        serde_json::from_slice(&req_body).expect("request body must be valid JSON");
    assert_eq!(
        req_json,
        serde_json::json!({
            "cascadeId": "cascade-abc",
            "generatorMetadataOffset": 3,
            "includeMessages": false,
        })
    );

    // 404 maps to LsError::Unimplemented
    let (unimpl_port, unimpl_handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_CASCADE_TRAJECTORY_GENERATOR_METADATA,
        post(|| async { (StatusCode::NOT_FOUND, r#"{"code":"unimplemented"}"#) }),
    ))
    .await;
    let unimpl_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{unimpl_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        unimpl_client
            .get_cascade_trajectory_generator_metadata("cascade-abc", 0)
            .await
            .expect_err("404 must map to Unimplemented"),
        LsError::Unimplemented {
            rpc: "GetCascadeTrajectoryGeneratorMetadata"
        }
    );
    unimpl_handle.abort();

    // Oversized response (> MAX_LS_RESPONSE_BYTES) maps to ResponseTooLarge
    let (big_port, big_handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_CASCADE_TRAJECTORY_GENERATOR_METADATA,
        post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                vec![b' '; MAX_LS_RESPONSE_BYTES + 1],
            )
        }),
    ))
    .await;
    let big_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{big_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();
    assert_eq!(
        big_client
            .get_cascade_trajectory_generator_metadata("cascade-abc", 0)
            .await
            .expect_err("oversized response must fail closed"),
        LsError::ResponseTooLarge {
            rpc: "GetCascadeTrajectoryGeneratorMetadata",
            max_bytes: MAX_LS_RESPONSE_BYTES,
        }
    );
    big_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_cascade_model_config_data_merges_cached_and_battle_mode_with_client_precedence() {
    let app = Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{
                    "clientModelConfigs": [
                        {
                            "label": "Client Hydrogen (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M525" },
                            "modelId": "gemini-4-hydrogen-high"
                        }
                    ],
                    "cachedCascadeModelConfigs": [
                        {
                            "label": "Stale Cached Hydrogen (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M525" },
                            "modelId": "stale-cached-id"
                        },
                        {
                            "label": "Cached Hydrogen Tiered (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M530" },
                            "modelId": "gemini-4-hydrogen-tiered-high"
                        }
                    ],
                    "battleModeModelConfigs": [
                        {
                            "label": "Battle Mode Neon",
                            "modelOrAlias": { "model": 532 },
                            "modelId": "gemini-4-neon-high"
                        }
                    ]
                }"#,
            )
        }),
    );

    let (port, handle) = spawn_ipv4_router(app).await;
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let configs = client
        .get_cascade_model_config_data()
        .await
        .expect("merged configs");
    handle.abort();

    let by_model: HashMap<String, LsModelConfig> = configs
        .into_iter()
        .filter_map(|cfg| {
            let m = cfg.model_or_alias.as_ref()?.model.clone()?;
            Some((m, cfg))
        })
        .collect();
    assert_eq!(
        by_model
            .get("MODEL_PLACEHOLDER_M525")
            .and_then(|c| c.model_id.as_deref()),
        Some("gemini-4-hydrogen-high"),
        "clientModelConfigs must take precedence over cachedCascadeModelConfigs"
    );
    assert_eq!(
        by_model
            .get("MODEL_PLACEHOLDER_M530")
            .and_then(|c| c.model_id.as_deref()),
        Some("gemini-4-hydrogen-tiered-high")
    );
    assert_eq!(
        by_model.get("532").and_then(|c| c.model_id.as_deref()),
        Some("gemini-4-neon-high")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_cascade_model_config_data_merges_missing_fields_under_partial_client_entry() {
    let app = Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{
                    "clientModelConfigs": [
                        {
                            "label": "",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M991" },
                            "provider": null,
                            "modelUrl": "",
                            "modelId": null
                        },
                        {
                            "label": "Client Override Label",
                            "modelOrAlias": { "model": 992 },
                            "provider": "MODEL_PROVIDER_UNSPECIFIED",
                            "modelId": "MODEL_PLACEHOLDER_M992"
                        },
                        {
                            "label": "Client M993",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M993" },
                            "provider": "MODEL_PROVIDER_GOOGLE",
                            "modelId": "gemini-5-epsilon-high"
                        }
                    ],
                    "cachedCascadeModelConfigs": [
                        {
                            "label": "Gemini 5 Gamma (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M991" },
                            "provider": "API_PROVIDER_GOOGLE_GEMINI",
                            "modelUrl": "gemini-api://gemini-5-gamma",
                            "modelId": "gemini-5-gamma-high",
                            "contextWindowOptions": [{"name": "1M", "expensive": false}]
                        },
                        {
                            "label": "Stale Cached Label",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M992" },
                            "provider": "MODEL_PROVIDER_GOOGLE",
                            "modelId": "gemini-5-delta-high"
                        },
                        {
                            "label": "Cached M993",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M993" },
                            "provider": "MODEL_PROVIDER_OPENAI",
                            "modelId": "stale-epsilon-id"
                        }
                    ],
                    "battleModeModelConfigs": [
                        {
                            "label": "Battle Label",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M992", "alias": "ALIAS_M992" },
                            "modelUrl": "gemini-api://gemini-5-delta",
                            "modelId": "battle-delta-id",
                            "contextWindowOptions": [{"name": "2M", "expensive": true}]
                        },
                        {
                            "label": "Alias Fallback Should Not Override",
                            "modelOrAlias": { "alias": "ALIAS_M992" },
                            "modelId": "alias-should-not-override"
                        }
                    ]
                }"#,
            )
        }),
    );

    let (port, handle) = spawn_ipv4_router(app).await;
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let configs = client
        .get_cascade_model_config_data()
        .await
        .expect("merged configs");
    handle.abort();

    assert_eq!(
        configs.len(),
        3,
        "duplicate/partial keys across sections must merge into 3 entries"
    );

    let by_key: HashMap<String, LsModelConfig> = configs
        .into_iter()
        .filter_map(|cfg| {
            let raw = cfg.model_or_alias.as_ref()?.model.as_deref()?;
            let norm = companion_core::normalize_placeholder_enum_key(raw)
                .unwrap_or_else(|| raw.to_string());
            Some((norm, cfg))
        })
        .collect();

    let m991 = by_key.get("MODEL_PLACEHOLDER_M991").expect("M991 present");
    assert_eq!(m991.model_id.as_deref(), Some("gemini-5-gamma-high"));
    assert_eq!(m991.label.as_deref(), Some("Gemini 5 Gamma (High)"));
    assert_eq!(m991.provider.as_deref(), Some("API_PROVIDER_GOOGLE_GEMINI"));
    assert_eq!(
        m991.model_url.as_deref(),
        Some("gemini-api://gemini-5-gamma")
    );
    assert_eq!(m991.context_window_options.len(), 1);
    assert_eq!(m991.context_window_options[0].name.as_deref(), Some("1M"));

    let m992 = by_key.get("MODEL_PLACEHOLDER_M992").expect("M992 present");
    assert_eq!(
        m992.label.as_deref(),
        Some("Client Override Label"),
        "populated client label must take precedence"
    );
    assert_eq!(
        m992.model_id.as_deref(),
        Some("gemini-5-delta-high"),
        "placeholder modelId in client entry must yield to resolved cached modelId"
    );
    assert_eq!(m992.provider.as_deref(), Some("MODEL_PROVIDER_GOOGLE"));
    assert_eq!(
        m992.model_url.as_deref(),
        Some("gemini-api://gemini-5-delta"),
        "missing modelUrl must backfill from battleModeModelConfigs"
    );
    assert_eq!(m992.context_window_options.len(), 1);
    assert_eq!(m992.context_window_options[0].name.as_deref(), Some("2M"));
    assert_eq!(
        m992.model_or_alias
            .as_ref()
            .and_then(|m| m.alias.as_deref()),
        Some("ALIAS_M992")
    );

    let m993 = by_key.get("MODEL_PLACEHOLDER_M993").expect("M993 present");
    assert_eq!(m993.label.as_deref(), Some("Client M993"));
    assert_eq!(m993.model_id.as_deref(), Some("gemini-5-epsilon-high"));
    assert_eq!(m993.provider.as_deref(), Some("MODEL_PROVIDER_GOOGLE"));
}

#[test]
fn generator_metadata_deserializes_chat_model_fields_and_step_indices() {
    let json_str = r#"{
        "generatorMetadata": [
            {
                "stepIndices": [26, "27"],
                "chatModel": {
                    "model": "MODEL_PLACEHOLDER_M530",
                    "responseModel": "gemini-4-hydrogen-tiered-high",
                    "modelDisplayName": "Gemini 4 Hydrogen (High)",
                    "chatStartMetadata": {
                        "contextWindowMetadata": { "maxContextTokens": 512000 }
                    }
                }
            },
            {
                "stepIndices": [30],
                "chatModel": {
                    "model": 531,
                    "responseModel": "gemini-4-hydrogen-tiered-medium",
                    "modelDisplayName": "Gemini 4 Hydrogen (Medium)"
                }
            }
        ]
    }"#;
    let parsed: GetCascadeTrajectoryGeneratorMetadataResponse =
        serde_json::from_str(json_str).expect("parse generator metadata");
    assert_eq!(parsed.generator_metadata.len(), 2);
    let g0 = &parsed.generator_metadata[0];
    assert_eq!(g0.step_indices, vec![26, 27]);
    let cm0 = g0.chat_model.as_ref().expect("chat_model 0");
    assert_eq!(cm0.model.as_deref(), Some("MODEL_PLACEHOLDER_M530"));
    assert_eq!(
        cm0.response_model.as_deref(),
        Some("gemini-4-hydrogen-tiered-high")
    );
    assert_eq!(
        cm0.model_display_name.as_deref(),
        Some("Gemini 4 Hydrogen (High)")
    );
    assert_eq!(g0.max_context_tokens(), Some(512_000));

    let g1 = &parsed.generator_metadata[1];
    assert_eq!(g1.step_indices, vec![30]);
    let cm1 = g1.chat_model.as_ref().expect("chat_model 1");
    assert_eq!(cm1.model.as_deref(), Some("531"));
    assert_eq!(
        cm1.response_model.as_deref(),
        Some("gemini-4-hydrogen-tiered-medium")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscription_rpcs_allowlist_parse_proto3_defaults_and_redact_email_in_debug() {
    let hits = Arc::new(AtomicUsize::new(0));
    let status_hits = Arc::clone(&hits);
    let quota_hits = Arc::clone(&hits);
    let app = Router::new()
        .route(
            RPC_GET_USER_STATUS,
            post(move |headers: HeaderMap, body: Bytes| {
                let hits = Arc::clone(&status_hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(&body[..], b"{}");
                    assert_eq!(
                        headers.get(HEADER_ANTIGRAVITY_CSRF_TOKEN),
                        Some(&HeaderValue::from_static(TEST_CSRF_SECRET))
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"userStatus":{
                            "email":"user@example.com","name":"Synthetic User",
                            "userTier":{"id":"g1-pro-tier","name":"Google AI Pro",
                                "description":"Google AI Pro","upgradeSubscriptionUri":"https://example.com/u"},
                            "planStatus":{"planInfo":{"teamsTier":"TEAMS_TIER_PRO","planName":"Pro"},
                                "availablePromptCredits":500},
                            "cascadeModelConfigData":{"clientModelConfigs":[{"label":"x","modelOrAlias":{"model":1}}]}
                        }}"#,
                    )
                }
            }),
        )
        .route(
            RPC_RETRIEVE_USER_QUOTA_SUMMARY,
            post(move |body: Bytes| {
                let hits = Arc::clone(&quota_hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(&body[..], b"{}");
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"response":{"groups":[
                            {"displayName":"Gemini Models","description":"d","buckets":[
                                {"bucketId":"gemini-weekly","displayName":"Weekly","window":"weekly",
                                 "resetTime":"2025-12-03T07:02:57Z"},
                                {"bucketId":"gemini-5h","window":"5h","remainingFraction":0.99998665,
                                 "disabled":true,"resetTime":"2025-11-30T11:16:52Z"}]},
                            {"displayName":"Empty"}
                        ],"description":"top"}}"#,
                    )
                }
            }),
        );
    let (port, handle) = spawn_ipv4_router(app).await;
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let (status, quota) = tokio::join!(
        client.get_user_status(),
        client.retrieve_user_quota_summary()
    );
    handle.abort();
    let status = status.expect("user status");
    let quota = quota.expect("quota summary");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    assert_eq!(status.email.as_deref(), Some("user@example.com"));
    let tier = status.user_tier.as_ref().expect("tier");
    assert_eq!(tier.id.as_deref(), Some("g1-pro-tier"));
    assert_eq!(tier.name.as_deref(), Some("Google AI Pro"));
    assert_eq!(
        status
            .plan_status
            .as_ref()
            .and_then(|p| p.plan_info.as_ref())
            .and_then(|p| p.teams_tier.as_deref()),
        Some("TEAMS_TIER_PRO")
    );
    let debug = format!("{status:?}");
    assert!(!debug.contains("user@example.com"), "{debug}");

    assert_eq!(quota.groups.len(), 2);
    let gemini = &quota.groups[0];
    assert_eq!(gemini.display_name.as_deref(), Some("Gemini Models"));
    let weekly = &gemini.buckets[0];
    assert_eq!(weekly.window.as_deref(), Some("weekly"));
    assert_eq!(weekly.remaining_fraction, 0.0, "omitted proto3 float is 0");
    assert!(!weekly.disabled, "omitted proto3 bool is false");
    assert_eq!(weekly.reset_time_ms(), Some(1_764_745_377_000));
    let five_h = &gemini.buckets[1];
    assert_eq!(five_h.remaining_fraction, 0.99998665);
    assert!(five_h.disabled);
    assert_eq!(five_h.reset_time_ms(), Some(1_764_501_412_000));
    assert!(quota.groups[1].buckets.is_empty());

    let bad = LsQuotaBucket {
        reset_time: Some("not-a-time".to_string()),
        ..LsQuotaBucket::default()
    };
    assert_eq!(bad.reset_time_ms(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_available_models_sends_force_refresh_headers_and_handles_responses_and_errors() {
    let captured_headers = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let captured_body = Arc::new(Mutex::new(String::new()));
    let call_count = Arc::new(AtomicUsize::new(0));

    let hdrs_clone = Arc::clone(&captured_headers);
    let body_clone = Arc::clone(&captured_body);
    let count_clone = Arc::clone(&call_count);

    let (port, handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_AVAILABLE_MODELS,
        post(move |headers: HeaderMap, body: Bytes| {
            let hdrs = Arc::clone(&hdrs_clone);
            let cap_body = Arc::clone(&body_clone);
            let cnt = Arc::clone(&count_clone);
            async move {
                let mut pairs = Vec::new();
                for (k, v) in &headers {
                    if let Ok(s) = v.to_str() {
                        pairs.push((k.as_str().to_string(), s.to_string()));
                    }
                }
                *hdrs.lock().await = pairs;
                *cap_body.lock().await = String::from_utf8_lossy(&body).to_string();
                let n = cnt.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        "{}",
                    )
                } else {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"response":{"clientModelConfigs":[{"label":"Model A"}],"extraSecret":"ignored"}}"#,
                    )
                }
            }
        }),
    ))
    .await;

    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    // 1. Succeeds on 200 {} and verifies exact request body + headers.
    client
        .refresh_available_models()
        .await
        .expect("refresh_available_models 200 {}");
    assert_eq!(
        captured_body.lock().await.as_str(),
        r#"{"forceRefresh":true}"#
    );
    {
        let seen = captured_headers.lock().await;
        let find_hdr = |name: &str| {
            seen.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(
            find_hdr(HEADER_ANTIGRAVITY_CSRF_TOKEN),
            Some(TEST_CSRF_SECRET)
        );
        assert_eq!(find_hdr(HEADER_CODEIUM_CSRF_TOKEN), Some(TEST_CSRF_SECRET));
        assert_eq!(find_hdr(HEADER_CONNECT_PROTOCOL_VERSION), Some("1"));
        assert_eq!(find_hdr("accept-encoding"), Some("identity"));
        assert_eq!(find_hdr("content-type"), Some("application/json"));
    }

    // 2. Succeeds on 200 {"response":{...}} discarding all fields per C1/S9.
    client
        .refresh_available_models()
        .await
        .expect("refresh_available_models 200 with response payload");
    assert_eq!(call_count.load(Ordering::SeqCst), 2);
    handle.abort();

    // 3. Error cases: 401, 500, invalid JSON, compressed response — never leak CSRF token or body.
    for (status, extra_hdr, body, expected) in [
        (
            StatusCode::UNAUTHORIZED,
            None,
            "SENSITIVE_401_BODY",
            LsError::Unauthenticated {
                rpc: "GetAvailableModels",
            },
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "SENSITIVE_500_BODY",
            LsError::HttpStatus {
                rpc: "GetAvailableModels",
                status: 500,
            },
        ),
        (
            StatusCode::OK,
            None,
            "not-valid-json-SENSITIVE",
            LsError::InvalidJson {
                rpc: "GetAvailableModels",
            },
        ),
        (
            StatusCode::OK,
            Some((header::CONTENT_ENCODING, "gzip")),
            "{}",
            LsError::UnsupportedCompression {
                rpc: "GetAvailableModels",
            },
        ),
    ] {
        let (err_port, err_handle) = spawn_ipv4_router(Router::new().route(
            RPC_GET_AVAILABLE_MODELS,
            post(move || async move {
                let mut hdrs = HeaderMap::new();
                hdrs.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                if let Some((k, v)) = extra_hdr {
                    hdrs.insert(k, HeaderValue::from_static(v));
                }
                (status, hdrs, body)
            }),
        ))
        .await;
        let err_client = LsClient::new(
            LsEndpoint::parse(&format!("127.0.0.1:{err_port}")).unwrap(),
            CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
        )
        .unwrap();
        let err = err_client
            .refresh_available_models()
            .await
            .expect_err("expected failure");
        assert_eq!(err, expected);
        assert!(!err.to_string().contains(TEST_CSRF_SECRET));
        assert!(!err.to_string().contains("SENSITIVE"));
        assert!(!format!("{err:?}").contains(TEST_CSRF_SECRET));
        err_handle.abort();
    }

    // 4. Timeout maps to LsError::Timeout without leaking CSRF token.
    let (slow_port, slow_handle) = spawn_ipv4_router(Router::new().route(
        RPC_GET_AVAILABLE_MODELS,
        post(|| async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                "{}",
            )
        }),
    ))
    .await;
    let timeout_client = LsClient::with_timeouts(
        LsEndpoint::parse(&format!("127.0.0.1:{slow_port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
        Duration::from_secs(1),
        Duration::from_millis(50),
    )
    .unwrap();
    let timeout_err = timeout_client
        .refresh_available_models()
        .await
        .expect_err("expected timeout");
    assert_eq!(
        timeout_err,
        LsError::Timeout {
            rpc: "GetAvailableModels",
        }
    );
    assert!(!timeout_err.to_string().contains(TEST_CSRF_SECRET));
    slow_handle.abort();
}

/// Read-only probe against the real local LS:
/// `cargo test -p companion-providers live_ls_subscription_probe -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a live Antigravity LS via ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN"]
async fn live_ls_subscription_probe() {
    let client = LsClient::from_env()
        .expect("valid LS env")
        .expect("ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN set");
    let (status, quota) = tokio::join!(
        client.get_user_status(),
        client.retrieve_user_quota_summary()
    );
    let status = status.expect("GetUserStatus parses");
    let quota = quota.expect("RetrieveUserQuotaSummary parses");
    println!(
        "has_email={} tier={:?} teams_tier={:?}",
        status.email.as_deref().is_some_and(|e| !e.is_empty()),
        status.user_tier.as_ref().and_then(|t| t.name.as_deref()),
        status
            .plan_status
            .as_ref()
            .and_then(|p| p.plan_info.as_ref())
            .and_then(|p| p.teams_tier.as_deref()),
    );
    for group in &quota.groups {
        for b in &group.buckets {
            println!(
                "group={:?} window={:?} remaining={} disabled={} reset_ms={:?}",
                group.display_name,
                b.window,
                b.remaining_fraction,
                b.disabled,
                b.reset_time_ms()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_model_config_parses_quota_info_and_disabled_merges_and_strips_synthetic_proxy_quota() {
    let app = Router::new().route(
        RPC_GET_CASCADE_MODEL_CONFIG_DATA,
        post(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{
                    "clientModelConfigs": [
                        {
                            "label": "Gemini 4 Neon (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M467" },
                            "modelId": "gemini-4-neon-high"
                        },
                        {
                            "label": "Companion Proxy Model",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M335" },
                            "modelUrl": "gemini-api://or--anthropic~sclaude-sonnet-4.6",
                            "modelId": "companion/or--anthropic~sclaude-sonnet-4.6",
                            "quotaInfo": { "remainingFraction": 1.0, "resetTime": "2026-12-22T12:00:00Z" }
                        },
                        {
                            "label": "Exhausted Builtin",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "modelId": "claude-opus-5-5-high",
                            "quotaInfo": { "resetTime": "2026-12-22T15:00:00Z" }
                        }
                    ],
                    "cachedCascadeModelConfigs": [
                        {
                            "label": "Gemini 4 Neon (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M467" },
                            "disabled": true,
                            "quotaInfo": { "remainingFraction": 0.75, "resetTime": "2026-12-22T18:00:00Z" }
                        },
                        {
                            "label": "Exhausted Builtin",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "quotaInfo": { "remainingFraction": 0.75, "resetTime": "2026-12-22T15:00:00Z" }
                        },
                        {
                            "label": "Cached Only Model",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M990" },
                            "modelId": "cached-only-model"
                        }
                    ],
                    "battleModeModelConfigs": [
                        {
                            "label": "Battle Only Model",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M991" },
                            "modelId": "battle-only-model"
                        }
                    ]
                }"#,
            )
        }),
    );

    let (port, handle) = spawn_ipv4_router(app).await;
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).unwrap(),
        CsrfToken::parse(TEST_CSRF_SECRET).unwrap(),
    )
    .unwrap();

    let configs = client.get_cascade_model_config_data().await.unwrap();
    handle.abort();
    assert_eq!(configs.len(), 5);

    // Merged client + cached entry gets backfilled quotaInfo, propagated disabled=true, and in_client_configs=true.
    let neon = &configs[0];
    assert!(neon.in_client_configs);
    assert!(neon.disabled);
    assert_eq!(neon.effective_quota_fraction(), Some(0.75));
    assert_eq!(
        neon.quota_info.as_ref().and_then(|q| q.reset_time_ms()),
        Some(1_797_962_400_000)
    );

    // Synthetic quotaInfo on gemini-api:// / companion/* is strictly ignored.
    let proxy_model = &configs[1];
    assert!(proxy_model.in_client_configs);
    assert_eq!(proxy_model.effective_quota_fraction(), None);

    // Proto3 omitted remainingFraction with resetTime present -> Some(0.0).
    let exhausted = &configs[2];
    assert!(exhausted.in_client_configs);
    assert_eq!(exhausted.effective_quota_fraction(), Some(0.0));

    // Cached-only and battle-mode-only entries must have in_client_configs == false.
    let cached_only = &configs[3];
    assert_eq!(cached_only.model_id.as_deref(), Some("cached-only-model"));
    assert!(!cached_only.in_client_configs);

    let battle_only = &configs[4];
    assert_eq!(battle_only.model_id.as_deref(), Some("battle-only-model"));
    assert!(!battle_only.in_client_configs);

    // Direct unit checks for companion/* via model_id or model_or_alias.model, and clamping.
    let companion_id_only = LsModelConfig {
        model_id: Some("companion/custom-slug".to_string()),
        quota_info: Some(LsModelQuotaInfo {
            remaining_fraction: Some(1.0),
            reset_time: None,
        }),
        ..LsModelConfig::default()
    };
    assert_eq!(companion_id_only.effective_quota_fraction(), None);

    let companion_alias_only = LsModelConfig {
        model_or_alias: Some(LsModelOrAlias {
            model: Some("companion/alias-slug".to_string()),
            alias: None,
        }),
        quota_info: Some(LsModelQuotaInfo {
            remaining_fraction: Some(1.0),
            reset_time: None,
        }),
        ..LsModelConfig::default()
    };
    assert_eq!(companion_alias_only.effective_quota_fraction(), None);

    let clamped = LsModelConfig {
        model_id: Some("gemini-4-flash".to_string()),
        quota_info: Some(LsModelQuotaInfo {
            remaining_fraction: Some(1.5),
            reset_time: None,
        }),
        ..LsModelConfig::default()
    };
    assert_eq!(clamped.effective_quota_fraction(), Some(1.0));
}
