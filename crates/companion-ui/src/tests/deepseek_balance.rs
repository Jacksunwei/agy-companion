use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use companion_core::CustomEndpointConfig;

use super::*;
use crate::deepseek_balance::find_promoted_deepseek_endpoint;

fn make_endpoint(id: &str, base_url: &str, preset: Option<&str>) -> CustomEndpointConfig {
    CustomEndpointConfig {
        id: id.to_string(),
        name: id.to_string(),
        base_url: base_url.to_string(),
        enabled: true,
        preset: preset.map(str::to_string),
        enabled_models: vec!["deepseek-chat".to_string()],
        manual_models: vec![],
        model_metadata: Default::default(),
        timeout_secs: 600,
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        capabilities: None,
    }
}

fn save_deepseek_args(
    base_url: &str,
    enabled: bool,
    api_key: Option<ApiKeyPatch>,
) -> SaveCustomEndpointArgs {
    SaveCustomEndpointArgs {
        id: "deepseek".to_string(),
        name: "DeepSeek".to_string(),
        base_url: base_url.to_string(),
        enabled,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-chat".to_string()],
        manual_models: vec![],
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: None,
        api_key,
    }
}

async fn wait_for_deepseek_settled(server: &CompanionUiServer) -> SettingsSnapshot {
    for _ in 0..100 {
        let snap = server.get_settings_snapshot(None).await.expect("snapshot");
        if snap.deepseek_balance.as_ref().is_none_or(|b| !b.refreshing) {
            return snap;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    server.get_settings_snapshot(None).await.expect("snapshot")
}

#[test]
fn deepseek_promoted_endpoint_selection_follows_ui_tiebreak_rule() {
    // Non-official hosts are ignored even if id or preset says "deepseek".
    let only_non_official = vec![
        make_endpoint("deepseek", "https://api.openai.com/v1", Some("deepseek")),
        make_endpoint("ds-http", "http://api.deepseek.com/v1", Some("deepseek")),
        make_endpoint("ds-evil", "https://evildeepseek.com/v1", Some("deepseek")),
    ];
    assert!(find_promoted_deepseek_endpoint(&only_non_official).is_none());

    // First official endpoint wins when neither id nor preset is "deepseek".
    let first_wins = vec![
        make_endpoint("other", "https://api.openai.com/v1", None),
        make_endpoint("ds-a", "https://api.deepseek.com/v1", None),
        make_endpoint("ds-b", "https://beta.deepseek.com/v1", None),
    ];
    assert_eq!(
        find_promoted_deepseek_endpoint(&first_wins).map(|e| e.id.as_str()),
        Some("ds-a")
    );

    // preset == "deepseek" beats an earlier official endpoint without the preset.
    let preset_wins = vec![
        make_endpoint("ds-a", "https://api.deepseek.com/v1", None),
        make_endpoint("ds-b", "https://api.deepseek.com/v1", Some("deepseek")),
    ];
    assert_eq!(
        find_promoted_deepseek_endpoint(&preset_wins).map(|e| e.id.as_str()),
        Some("ds-b")
    );

    // id == "deepseek" beats preset == "deepseek" and earlier official endpoints.
    let id_wins = vec![
        make_endpoint("ds-a", "https://api.deepseek.com/v1", Some("deepseek")),
        make_endpoint("deepseek", "https://api.deepseek.com/v1", None),
    ];
    assert_eq!(
        find_promoted_deepseek_endpoint(&id_wins).map(|e| e.id.as_str()),
        Some("deepseek")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deepseek_balance_swr_lifecycle_caches_refreshes_and_clears_on_mutations() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let app = Router::new().route(
        "/user/balance",
        get(move || {
            let hits = Arc::clone(&hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    r#"{
                        "is_available": true,
                        "balance_infos": [
                            {
                                "currency": "USD",
                                "total_balance": "12.50",
                                "granted_balance": "2.50",
                                "topped_up_balance": "10.00"
                            },
                            {
                                "currency": "CNY",
                                "total_balance": "110.00",
                                "granted_balance": "10.00",
                                "topped_up_balance": "100.00"
                            }
                        ]
                    }"#,
                )
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save config");

    let server = Arc::new(isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.deepseek_balance_url_override = Some(format!("http://{addr}/user/balance"));
        opts.test_connection_timeout_override = Some(Duration::from_secs(5));
    }));

    // 1. Save enabled DeepSeek endpoint with API key.
    let mut snap = server
        .save_custom_endpoint(
            save_deepseek_args(
                "https://api.deepseek.com/v1",
                true,
                Some(ApiKeyPatch::Set("sk-ds-test-key-1234".to_string())),
            ),
            None,
        )
        .await
        .expect("save deepseek");

    // 2. Schedule refresh -> fetches once and caches in L1.
    server.schedule_deepseek_balance_refresh(&mut snap);
    assert!(snap.deepseek_balance.as_ref().is_some_and(|b| b.refreshing));
    let settled = wait_for_deepseek_settled(&server).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let bal = settled
        .deepseek_balance
        .as_ref()
        .expect("populated deepseek_balance");
    assert!(!bal.refreshing);
    assert!(bal.last_error.is_none());
    assert!(bal.fetched_at_ms.is_some());
    assert!(bal.last_attempt_at_ms.is_some());
    let inner = bal.snapshot.as_ref().expect("inner snapshot");
    assert_eq!(inner.endpoint_id, "deepseek");
    assert!(inner.is_available);
    assert_eq!(inner.balance_infos.len(), 2);
    assert_eq!(inner.balance_infos[0].currency, "USD");
    assert!((inner.balance_infos[0].total_balance - 12.50).abs() < 1e-9);
    assert_eq!(inner.balance_infos[1].currency, "CNY");
    assert!((inner.balance_infos[1].total_balance - 110.00).abs() < 1e-9);

    // Verify exact JSON field names match UI contract.
    let json_val: Value = serde_json::to_value(&settled).expect("to_value");
    let ds_json = &json_val["deepseek_balance"];
    assert_eq!(ds_json["snapshot"]["endpoint_id"], "deepseek");
    assert_eq!(ds_json["snapshot"]["is_available"], true);
    assert_eq!(ds_json["snapshot"]["balance_infos"][0]["currency"], "USD");
    assert_eq!(
        ds_json["snapshot"]["balance_infos"][0]["total_balance"],
        12.5
    );
    assert_eq!(
        ds_json["snapshot"]["balance_infos"][0]["granted_balance"],
        2.5
    );
    assert_eq!(
        ds_json["snapshot"]["balance_infos"][0]["topped_up_balance"],
        10.0
    );
    assert!(ds_json["snapshot"]["fetched_at_ms"].is_i64());
    assert!(ds_json["fetched_at_ms"].is_u64());
    assert!(ds_json["last_attempt_at_ms"].is_u64());
    assert_eq!(ds_json["refreshing"], false);
    assert!(ds_json.get("last_error").is_none());

    // 3. Re-scheduling within TTL does not hit the server again.
    let mut cached_snap = server.get_settings_snapshot(None).await.expect("cached");
    server.schedule_deepseek_balance_refresh(&mut cached_snap);
    assert!(!cached_snap.deepseek_balance.as_ref().unwrap().refreshing);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 4. Saving the promoted DeepSeek endpoint resets cooldown and refreshes on schedule.
    let mut after_resave = server
        .save_custom_endpoint(
            save_deepseek_args("https://api.deepseek.com/v1", true, None),
            None,
        )
        .await
        .expect("resave");
    server.schedule_deepseek_balance_refresh(&mut after_resave);
    let _ = wait_for_deepseek_settled(&server).await;
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 5. Disabling the endpoint immediately clears cached balance.
    let mut disabled = server
        .save_custom_endpoint(
            save_deepseek_args("https://api.deepseek.com/v1", false, None),
            None,
        )
        .await
        .expect("disable");
    assert!(disabled.deepseek_balance.is_none());
    server.schedule_deepseek_balance_refresh(&mut disabled);
    assert!(disabled.deepseek_balance.is_none());
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Re-enable and repopulate.
    let mut reenabled = server
        .save_custom_endpoint(
            save_deepseek_args("https://api.deepseek.com/v1", true, None),
            None,
        )
        .await
        .expect("reenable");
    server.schedule_deepseek_balance_refresh(&mut reenabled);
    let repop = wait_for_deepseek_settled(&server).await;
    assert!(
        repop
            .deepseek_balance
            .as_ref()
            .and_then(|b| b.snapshot.as_ref())
            .is_some()
    );

    // 6. Clearing API key immediately clears cached balance.
    let cleared = server
        .save_custom_endpoint(
            save_deepseek_args(
                "https://api.deepseek.com/v1",
                true,
                Some(ApiKeyPatch::Clear),
            ),
            None,
        )
        .await
        .expect("clear key");
    assert!(cleared.deepseek_balance.is_none());

    // Restore key and repopulate.
    let mut restored = server
        .save_custom_endpoint(
            save_deepseek_args(
                "https://api.deepseek.com/v1",
                true,
                Some(ApiKeyPatch::Set("sk-ds-test-key-5678".to_string())),
            ),
            None,
        )
        .await
        .expect("restore key");
    server.schedule_deepseek_balance_refresh(&mut restored);
    let repop2 = wait_for_deepseek_settled(&server).await;
    assert!(
        repop2
            .deepseek_balance
            .as_ref()
            .and_then(|b| b.snapshot.as_ref())
            .is_some()
    );

    // 7. Changing base_url off deepseek.com immediately clears cached balance.
    let off_host = server
        .save_custom_endpoint(
            save_deepseek_args("https://api.openai.com/v1", true, None),
            None,
        )
        .await
        .expect("off host");
    assert!(off_host.deepseek_balance.is_none());

    // Restore official base_url and repopulate.
    let mut on_host = server
        .save_custom_endpoint(
            save_deepseek_args("https://api.deepseek.com/v1", true, None),
            None,
        )
        .await
        .expect("on host");
    server.schedule_deepseek_balance_refresh(&mut on_host);
    let repop3 = wait_for_deepseek_settled(&server).await;
    assert!(
        repop3
            .deepseek_balance
            .as_ref()
            .and_then(|b| b.snapshot.as_ref())
            .is_some()
    );

    // 8. Deleting endpoint immediately clears cached balance.
    let deleted = server
        .delete_custom_endpoint("deepseek", None)
        .await
        .expect("delete");
    assert!(deleted.deepseek_balance.is_none());

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deepseek_balance_transient_error_preserves_stale_and_401_clears_snapshot() {
    let mode = Arc::new(Mutex::new("ok"));
    let mode_clone = Arc::clone(&mode);
    let secret = "sk-ds-auth-secret-4321";

    let app = Router::new().route(
        "/user/balance",
        get(move || {
            let mode = Arc::clone(&mode_clone);
            async move {
                match *mode.lock().expect("mode lock") {
                    "ok" => (
                        StatusCode::OK,
                        r#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"5.00","granted_balance":"0.00","topped_up_balance":"5.00"}]}"#,
                    ),
                    "429" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        r#"{"error":"rate limit"}"#,
                    ),
                    "500" => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        r#"{"error":"internal error"}"#,
                    ),
                    _ => (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":"bad key sk-ds-auth-secret-4321"}"#,
                    ),
                }
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save config");

    let server = isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.deepseek_balance_url_override = Some(format!("http://{addr}/user/balance"));
        opts.test_connection_timeout_override = Some(Duration::from_secs(5));
    });

    server
        .save_custom_endpoint(
            save_deepseek_args(
                "https://api.deepseek.com/v1",
                true,
                Some(ApiKeyPatch::Set(secret.to_string())),
            ),
            None,
        )
        .await
        .expect("save deepseek");

    // 1. Initial successful poll populates snapshot.
    server.poll_deepseek_balance_if_due().await;
    let snap1 = server.get_settings_snapshot(None).await.expect("snap1");
    let bal1 = snap1.deepseek_balance.as_ref().expect("bal1");
    assert!(bal1.snapshot.is_some());
    assert!(bal1.last_error.is_none());

    // 2. HTTP 429 transient error preserves stale snapshot while recording last_error.
    *mode.lock().expect("mode") = "429";
    server.poll_deepseek_balance_force().await;
    let snap2 = server.get_settings_snapshot(None).await.expect("snap2");
    let bal2 = snap2.deepseek_balance.as_ref().expect("bal2");
    assert!(
        bal2.snapshot.is_some(),
        "429 must preserve stale SWR snapshot"
    );
    assert!(
        bal2.last_error
            .as_deref()
            .is_some_and(|e| e.contains("429"))
    );

    // 3. HTTP 500 transient error also preserves stale snapshot.
    *mode.lock().expect("mode") = "500";
    server.poll_deepseek_balance_force().await;
    let snap3 = server.get_settings_snapshot(None).await.expect("snap3");
    let bal3 = snap3.deepseek_balance.as_ref().expect("bal3");
    assert!(
        bal3.snapshot.is_some(),
        "500 must preserve stale SWR snapshot"
    );
    assert!(
        bal3.last_error
            .as_deref()
            .is_some_and(|e| e.contains("500"))
    );

    // 4. HTTP 401 terminal auth error clears snapshot and records sanitized error without key leak.
    *mode.lock().expect("mode") = "401";
    server.poll_deepseek_balance_force().await;
    let snap4 = server.get_settings_snapshot(None).await.expect("snap4");
    let bal4 = snap4.deepseek_balance.as_ref().expect("bal4");
    assert!(bal4.snapshot.is_none(), "401 must clear cached snapshot");
    let err_msg = bal4.last_error.as_deref().expect("401 last_error");
    assert!(err_msg.contains("401"));
    assert!(!err_msg.contains(secret));

    handle.abort();
}
