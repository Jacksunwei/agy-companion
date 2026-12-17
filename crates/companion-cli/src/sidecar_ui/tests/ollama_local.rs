use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ollama_local_models_endpoint_enforces_token_ct_and_discovers_models() {
    let fake_ollama = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"models":[{"name":"qwen3:32b","size":19000000000}]}"#,
                )
            }),
        )
        .route(
            "/api/show",
            post(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"capabilities":["completion","tools","thinking"],"thinking":true,"model_info":{"qwen3.context_length":40960}}"#,
                )
            }),
        );
    let ollama_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ollama");
    let ollama_addr = ollama_listener.local_addr().expect("ollama addr");
    let ollama_server = tokio::spawn(async move {
        let _ = axum::serve(ollama_listener, fake_ollama).await;
    });

    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let token = "local-ollama-tok";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let addr = listener.local_addr().expect("ui addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let url = format!("http://{addr}/_api/get_ollama_local_models");

    // 401 without token
    let unauth = client
        .post(&url)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 415 without JSON content type
    let bad_ct = client
        .post(&url)
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "text/plain")
        .body("{}")
        .send()
        .await
        .expect("bad ct");
    assert_eq!(bad_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 200 with token + base_url override
    let ok = client
        .post(&url)
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "base_url": format!("http://{ollama_addr}"), "force_refresh": true }).to_string())
        .send()
        .await
        .expect("ok");
    assert_eq!(ok.status(), StatusCode::OK);
    let payload: serde_json::Value = ok.json().await.expect("json");
    assert_eq!(payload["reachable"], true);
    assert_eq!(payload["models"][0]["id"], "qwen3:32b");
    assert_eq!(payload["models"][0]["context_window"], 40960);

    server.abort();
    ollama_server.abort();
}
