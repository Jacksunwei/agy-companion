use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::IntoResponse;
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use companion_core::{
    AUTH_SCHEMA_VERSION, AuthStore, CodexAuthMode, CodexCredentials, CodexRefreshLock,
    FileAuthStore, MemoryAuthStore, SecretString,
};
use ring::digest;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use url::{Url, form_urlencoded};

use super::jwt::{
    OAuthTokenResponse, build_credentials_from_token_response, decode_jwt_payload_claims,
    sanitize_email_hint,
};
use super::*;
use crate::ProviderError;

fn make_test_jwt(payload: &serde_json::Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload).unwrap());
    format!("{header}.{body}.test_signature")
}

fn loopback_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("test client")
}

async fn spawn_mock_oauth_server(router: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind mock oauth");
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    (format!("http://127.0.0.1:{port}"), handle)
}

fn parse_query_map(url_str: &str) -> HashMap<String, String> {
    let parsed = Url::parse(url_str).expect("valid url");
    parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

#[test]
fn pkce_s256_authorize_url_and_s3_issuer_validation() {
    let (v1, c1) = generate_pkce_pair().expect("pkce 1");
    let (v2, c2) = generate_pkce_pair().expect("pkce 2");
    assert_eq!(v1.expose().len(), 43);
    assert_eq!(c1.len(), 43);
    assert_ne!(v1.expose(), v2.expose());
    assert_ne!(c1, c2);

    // Verify RFC 7636 Appendix B test vector and S256 math directly
    assert_eq!(
        compute_pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let expected_c1 =
        URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, v1.expose().as_bytes()).as_ref());
    assert_eq!(c1, expected_c1);

    let url = build_authorize_url(
        "https://auth.openai.com/oauth/authorize",
        "http://localhost:1455/auth/callback",
        &c1,
        "state_abc",
    );
    let q = parse_query_map(&url);
    assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(
        q.get("client_id").map(String::as_str),
        Some(CODEX_OAUTH_CLIENT_ID)
    );
    assert_eq!(
        q.get("redirect_uri").map(String::as_str),
        Some("http://localhost:1455/auth/callback")
    );
    assert_eq!(q.get("scope").map(String::as_str), Some(CODEX_OAUTH_SCOPES));
    assert_eq!(
        q.get("code_challenge").map(String::as_str),
        Some(c1.as_str())
    );
    assert_eq!(
        q.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(q.get("state").map(String::as_str), Some("state_abc"));
    assert_eq!(
        q.get("id_token_add_organizations").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        q.get("codex_cli_simplified_flow").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        q.get("originator").map(String::as_str),
        Some(CODEX_OAUTH_ORIGINATOR)
    );

    // S3 issuer validation: HTTPS remote and loopback HTTP allowed; remote HTTP/creds/traversal/query rejected
    let store: Arc<dyn AuthStore> = Arc::new(MemoryAuthStore::new());
    for ok_issuer in [
        "https://auth.openai.com",
        "https://auth.openai.com/",
        "http://127.0.0.1:18080",
        "http://localhost:18080/prefix",
    ] {
        let opts = CodexAuthOptions {
            oauth_issuer: ok_issuer.to_string(),
            ..Default::default()
        };
        assert!(
            CodexAuthManager::with_options(store.clone(), opts).is_ok(),
            "expected issuer allowed: {ok_issuer}"
        );
    }
    for bad_issuer in [
        "http://evil.example.com",
        "https://user:pass@auth.openai.com",
        "https://auth.openai.com/a/../b",
        "https://auth.openai.com?foo=bar",
        "https://auth.openai.com#frag",
        "ftp://auth.openai.com",
    ] {
        let opts = CodexAuthOptions {
            oauth_issuer: bad_issuer.to_string(),
            ..Default::default()
        };
        assert!(
            matches!(
                CodexAuthManager::with_options(store.clone(), opts),
                Err(ProviderError::InvalidConfig(_))
            ),
            "expected issuer rejected: {bad_issuer}"
        );
    }
}

#[test]
fn quota_binding_tracks_explicit_sign_in_and_survives_same_account_refresh() {
    let exchange = |account: &str, previous: Option<&CodexCredentials>| {
        build_credentials_from_token_response(
            OAuthTokenResponse {
                access_token: make_test_jwt(&json!({"chatgpt_account_id": account})),
                refresh_token: Some("synthetic-refresh-token".to_string()),
                id_token: None,
                expires_in: Some(3600),
            },
            previous,
            1_800_000_000_000,
        )
        .unwrap()
    };
    let signed_in = exchange("acct_synthetic_a", None);
    let first_binding = signed_in.quota_binding.unwrap();
    assert_eq!(
        exchange("acct_synthetic_a", Some(&signed_in)).quota_binding,
        Some(first_binding)
    );
    assert_ne!(
        exchange("acct_synthetic_a", None).quota_binding.unwrap(),
        first_binding
    );
    assert_ne!(
        exchange("acct_synthetic_b", Some(&signed_in))
            .quota_binding
            .unwrap(),
        first_binding
    );

    let mut legacy = signed_in;
    legacy.quota_binding = None;
    assert!(
        exchange("acct_synthetic_a", Some(&legacy))
            .quota_binding
            .is_some()
    );
}

#[test]
fn jwt_decoder_and_sanitize_email_hint_table() {
    // Full email validation table including UTF-8
    assert_eq!(
        sanitize_email_hint("jack@example.com").as_deref(),
        Some("jack@example.com")
    );
    assert_eq!(
        sanitize_email_hint(" a@example.com ").as_deref(),
        Some("a@example.com")
    );
    assert_eq!(
        sanitize_email_hint("élan@example.com").as_deref(),
        Some("élan@example.com")
    );
    for bad in [
        "no-at",
        "a@b@c",
        "@x.com",
        "a@",
        "a\n@x.com",
        "a b@x.com",
        "",
    ] {
        assert_eq!(
            sanitize_email_hint(bad),
            None,
            "expected None for '{bad:?}'"
        );
    }

    // Nested OpenAI auth namespace + id_token email fallback
    let access_jwt = make_test_jwt(&json!({
        "exp": 1_900_000_000u64,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_nested_9988",
            "chatgpt_plan_type": "pro"
        }
    }));
    let id_jwt = make_test_jwt(&json!({
        "email": "élan@example.com"
    }));
    let creds = build_credentials_from_token_response(
        OAuthTokenResponse {
            access_token: access_jwt,
            refresh_token: Some("rt_initial_secret".to_string()),
            id_token: Some(id_jwt),
            expires_in: Some(3600),
        },
        None,
        1_800_000_000_000,
    )
    .expect("build creds");
    assert_eq!(creds.account_id, "acct_nested_9988");
    assert_eq!(creds.plan_type.as_deref(), Some("pro"));
    assert_eq!(creds.email_hint.as_deref(), Some("élan@example.com"));
    assert_eq!(creds.expires_at_ms, 1_900_000_000_000);

    // Top-level fallback + expires_in fallback when JWT omits exp
    let top_jwt = make_test_jwt(&json!({
        "chatgpt_account_id": "acct_top_1234",
        "chatgpt_plan_type": "plus"
    }));
    let creds2 = build_credentials_from_token_response(
        OAuthTokenResponse {
            access_token: top_jwt,
            refresh_token: Some("rt_2".to_string()),
            id_token: None,
            expires_in: Some(1800),
        },
        None,
        1_800_000_000_000,
    )
    .expect("expires_in fallback");
    assert_eq!(creds2.account_id, "acct_top_1234");
    assert_eq!(creds2.plan_type.as_deref(), Some("plus"));
    assert_eq!(creds2.expires_at_ms, 1_800_001_800_000);

    // Overflowing exp, missing account_id, malformed JWTs fail closed without leaking secrets
    let overflow_jwt = make_test_jwt(&json!({
        "exp": u64::MAX,
        "chatgpt_account_id": "acct_ok"
    }));
    assert!(
        build_credentials_from_token_response(
            OAuthTokenResponse {
                access_token: overflow_jwt,
                refresh_token: Some("rt_secret_overflow".to_string()),
                id_token: None,
                expires_in: None,
            },
            None,
            1_800_000_000_000,
        )
        .is_err()
    );

    let missing_acct_jwt = make_test_jwt(&json!({
        "exp": 1_900_000_000u64,
        "email": "secret.person@example.com"
    }));
    let err = build_credentials_from_token_response(
        OAuthTokenResponse {
            access_token: missing_acct_jwt,
            refresh_token: Some("rt_secret_missing_acct".to_string()),
            id_token: None,
            expires_in: None,
        },
        None,
        1_800_000_000_000,
    )
    .expect_err("missing account_id must fail");
    assert!(!err.to_string().contains("secret.person"));
    assert!(!err.to_string().contains("rt_secret_missing_acct"));

    for bad_jwt in ["not-a-jwt", "a.b", "a..c", "a.!!!.c", "a.e30=.c.d"] {
        assert!(decode_jwt_payload_claims(bad_jwt).is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_loopback_oauth_happy_path_persists_0600_and_releases_listener() {
    let captured_form = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let captured_ct = Arc::new(Mutex::new(String::new()));
    let captured_form_clone = captured_form.clone();
    let captured_ct_clone = captured_ct.clone();

    let access_jwt = make_test_jwt(&json!({
        "exp": (current_utc_epoch_ms() / 1000) + 3600,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct_happy_1234",
            "chatgpt_plan_type": "pro"
        }
    }));
    let id_jwt = make_test_jwt(&json!({ "email": "jack@example.com" }));
    let access_jwt_clone = access_jwt.clone();
    let id_jwt_clone = id_jwt.clone();

    let router = Router::new().route(
        "/oauth/token",
        post(move |headers: axum::http::HeaderMap, body: Bytes| {
            let captured_form = captured_form_clone.clone();
            let captured_ct = captured_ct_clone.clone();
            let access_jwt = access_jwt_clone.clone();
            let id_jwt = id_jwt_clone.clone();
            async move {
                if let Some(ct) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
                    *captured_ct.lock().await = ct.to_string();
                }
                let pairs: HashMap<String, String> = form_urlencoded::parse(&body)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                *captured_form.lock().await = pairs;
                axum::Json(json!({
                    "access_token": access_jwt,
                    "refresh_token": "rt_happy_secret_1",
                    "id_token": id_jwt,
                    "expires_in": 3600
                }))
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    let tmp = TempDir::new().unwrap();
    let store =
        Arc::new(FileAuthStore::for_config_path(&tmp.path().join("config.json")).expect("store"));
    let manager = CodexAuthManager::with_options(
        store.clone(),
        CodexAuthOptions {
            oauth_issuer: issuer,
            callback_bind_port: 0,
            login_ttl: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .expect("manager");

    let start = manager.start_login().await.expect("start_login");
    assert!(start.callback_listening);
    assert!(!start.manual_fallback);
    let port = start.callback_port.expect("bound port");
    assert!(manager.is_login_pending().await);

    let auth_q = parse_query_map(&start.authorize_url);
    let state = auth_q.get("state").expect("state").clone();
    let challenge = auth_q.get("code_challenge").expect("challenge").clone();
    let redirect_uri = auth_q.get("redirect_uri").expect("redirect_uri").clone();
    assert_eq!(
        redirect_uri,
        format!("http://localhost:{port}{CODEX_CALLBACK_PATH}")
    );

    let http = loopback_http_client();
    let cb_resp = http
        .get(format!(
            "http://127.0.0.1:{port}{CODEX_CALLBACK_PATH}?code=auth_code_42&state={state}"
        ))
        .send()
        .await
        .expect("callback GET");
    assert_eq!(cb_resp.status(), StatusCode::OK);
    assert_eq!(
        cb_resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        cb_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let html = cb_resp.text().await.unwrap();
    assert!(html.contains("Signed in — return to Antigravity"));

    // Verify /oauth/token received form-urlencoded PKCE exchange matching challenge
    assert_eq!(
        *captured_ct.lock().await,
        "application/x-www-form-urlencoded"
    );
    let form = captured_form.lock().await.clone();
    assert_eq!(
        form.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    assert_eq!(
        form.get("client_id").map(String::as_str),
        Some(CODEX_OAUTH_CLIENT_ID)
    );
    assert_eq!(form.get("code").map(String::as_str), Some("auth_code_42"));
    assert_eq!(
        form.get("redirect_uri").map(String::as_str),
        Some(redirect_uri.as_str())
    );
    let verifier = form.get("code_verifier").expect("code_verifier");
    assert_eq!(compute_pkce_s256_challenge(verifier), challenge);

    // Credentials persisted cleanly (0600 on Unix) & pending cleared
    assert!(!manager.is_login_pending().await);
    let saved = store.load_codex().unwrap().expect("saved codex creds");
    assert_eq!(saved.access_token.expose(), access_jwt);
    assert_eq!(saved.refresh_token.expose(), "rt_happy_secret_1");
    assert_eq!(saved.account_id, "acct_happy_1234");
    assert_eq!(saved.plan_type.as_deref(), Some("pro"));
    assert_eq!(saved.email_hint.as_deref(), Some("jack@example.com"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(store.codex_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Listener shuts down promptly after callback completes
    let mut released = false;
    for _ in 0..100 {
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.is_ok() {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        released,
        "callback listener port should be released after completion"
    );

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csrf_state_mismatch_and_oauth_error_do_not_call_token_or_clobber_creds() {
    let token_hits = Arc::new(AtomicUsize::new(0));
    let token_hits_clone = token_hits.clone();
    let router = Router::new().route(
        "/oauth/token",
        post(move || {
            let hits = token_hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    let existing = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("existing_access"),
        refresh_token: SecretString::new("existing_refresh"),
        id_token: None,
        account_id: "acct_existing_1111".to_string(),
        expires_at_ms: current_utc_epoch_ms() + 3_600_000,
        plan_type: Some("plus".to_string()),
        email_hint: Some("e***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    };
    let store = Arc::new(MemoryAuthStore::with_codex_credentials(existing.clone()));
    let manager = CodexAuthManager::with_options(
        store.clone(),
        CodexAuthOptions {
            oauth_issuer: issuer,
            callback_bind_port: 0,
            login_ttl: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .unwrap();

    let start = manager.start_login().await.unwrap();
    let port = start.callback_port.unwrap();
    let real_state = parse_query_map(&start.authorize_url)
        .remove("state")
        .unwrap();
    let http = loopback_http_client();

    // Wrong state & missing state return 400, hit /oauth/token 0 times, keep pending & creds intact
    for bad_q in ["code=evil&state=wrong_state", "code=evil"] {
        let resp = http
            .get(format!(
                "http://127.0.0.1:{port}{CODEX_CALLBACK_PATH}?{bad_q}"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = resp.text().await.unwrap();
        assert!(!body.contains("wrong_state"));
    }
    assert_eq!(token_hits.load(Ordering::SeqCst), 0);
    assert!(manager.is_login_pending().await);
    assert_eq!(store.load_codex().unwrap(), Some(existing.clone()));

    // OAuth error with real state returns 400 static HTML without reflecting error_description
    let err_resp = http
        .get(format!(
            "http://127.0.0.1:{port}{CODEX_CALLBACK_PATH}?error=access_denied&error_description=<script>xss</script>&state={real_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(err_resp.status(), StatusCode::BAD_REQUEST);
    let err_body = err_resp.text().await.unwrap();
    assert!(err_body.contains("Sign-in was canceled or denied"));
    assert!(!err_body.contains("<script>"));
    assert_eq!(token_hits.load(Ordering::SeqCst), 0);
    assert!(!manager.is_login_pending().await);
    assert_eq!(store.load_codex().unwrap(), Some(existing));

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_replace_and_ttl_expiry_release_port_deterministically() {
    let store: Arc<dyn AuthStore> = Arc::new(MemoryAuthStore::new());
    let fixed_port = crate::alloc_test_loopback_port();

    let manager = CodexAuthManager::with_options(
        store,
        CodexAuthOptions {
            oauth_issuer: "http://127.0.0.1:9".to_string(),
            callback_bind_port: fixed_port,
            login_ttl: Duration::from_millis(120),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. start_login -> cancel_login releases port immediately
    let first = manager.start_login().await.unwrap();
    assert_eq!(first.callback_port, Some(fixed_port));
    assert!(manager.is_login_pending().await);
    manager.cancel_login().await;
    assert!(!manager.is_login_pending().await);
    let rebind = TcpListener::bind((Ipv4Addr::LOCALHOST, fixed_port))
        .await
        .expect("port must be released immediately on cancel_login");
    drop(rebind);

    // 2. Repeated start_login tears down previous listener and rebinds same port cleanly
    let second = manager.start_login().await.unwrap();
    assert_eq!(second.callback_port, Some(fixed_port));
    let third = manager.start_login().await.unwrap();
    assert_eq!(third.callback_port, Some(fixed_port));
    assert_ne!(second.authorize_url, third.authorize_url);

    // 3. TTL expiry clears pending and releases port
    let deadline = std::time::Instant::now() + Duration::from_millis(1000);
    let mut released = false;
    while std::time::Instant::now() < deadline {
        if !manager.is_login_pending().await
            && TcpListener::bind((Ipv4Addr::LOCALHOST, fixed_port))
                .await
                .is_ok()
        {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !manager.is_login_pending().await,
        "login_pending must clear after login_ttl expires"
    );
    assert!(released, "port must be released after login_ttl expires");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn addr_in_use_fallback_and_complete_login_manual_four_forms() {
    let token_hits = Arc::new(AtomicUsize::new(0));
    let token_hits_clone = token_hits.clone();
    let router = Router::new().route(
        "/oauth/token",
        post(move |body: Bytes| {
            let hits = token_hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let pairs: HashMap<String, String> = form_urlencoded::parse(&body)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let code = pairs.get("code").cloned().unwrap_or_default();
                let jwt = make_test_jwt(&json!({
                    "exp": (current_utc_epoch_ms() / 1000) + 3600,
                    "chatgpt_account_id": format!("acct_{code}"),
                    "chatgpt_plan_type": "plus"
                }));
                axum::Json(json!({
                    "access_token": jwt,
                    "refresh_token": format!("rt_{code}"),
                    "expires_in": 3600
                }))
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    // Hold an ephemeral port so start_login triggers graceful AddrInUse fallback
    let blocker = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let occupied_port = blocker.local_addr().unwrap().port();

    let store = Arc::new(MemoryAuthStore::new());
    let manager = CodexAuthManager::with_options(
        store.clone(),
        CodexAuthOptions {
            oauth_issuer: issuer,
            callback_bind_port: occupied_port,
            login_ttl: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .unwrap();

    let start = manager.start_login().await.unwrap();
    assert!(!start.callback_listening);
    assert!(start.manual_fallback);
    assert_eq!(start.callback_port, None);
    assert!(manager.is_login_pending().await);
    let state = parse_query_map(&start.authorize_url)
        .remove("state")
        .unwrap();

    // Bad / wrong-state / error / oversized inputs fail without consuming pending or hitting /oauth/token
    let oversized_input = format!(
        "http://localhost:{occupied_port}/auth/callback?code={}&state={state}",
        "a".repeat(8 * 1024 + 64)
    );
    for bad_input in [
        "",
        "   ",
        "bad\ninput",
        oversized_input.as_str(),
        &format!("http://localhost:{occupied_port}/auth/callback?code=c1&state=wrong"),
        &format!("http://localhost:{occupied_port}/auth/callback?code=c1"),
        &format!(
            "http://localhost:{occupied_port}/auth/callback?error=access_denied&state={state}"
        ),
        &format!("localhost:{occupied_port}/auth/callback?code=c1&state=wrong"),
        &format!("localhost:{occupied_port}/auth/callback?code=c1"),
        &format!("localhost:{occupied_port}/auth/callback?foo=bar"),
        "?code=c1&state=wrong",
        "code=c1",
        "c1#wrong",
    ] {
        assert!(
            manager.complete_login_manual(bad_input).await.is_err(),
            "expected rejection for '{bad_input}'"
        );
        assert!(
            manager.is_login_pending().await,
            "bad manual input must not destroy pending session: '{bad_input}'"
        );
    }
    assert_eq!(token_hits.load(Ordering::SeqCst), 0);

    // Form 1: Full redirect URL succeeds
    let creds1 = manager
        .complete_login_manual(&format!(
            "http://localhost:{occupied_port}/auth/callback?code=form1&state={state}"
        ))
        .await
        .expect("form 1");
    assert_eq!(creds1.account_id, "acct_form1");
    assert!(!manager.is_login_pending().await);

    // Form 1 (case-insensitive scheme): Uppercase HTTP:// redirect URL succeeds
    let s1_upper = manager.start_login().await.unwrap();
    let st1_upper = parse_query_map(&s1_upper.authorize_url)
        .remove("state")
        .unwrap();
    let creds1_upper = manager
        .complete_login_manual(&format!(
            "HTTP://localhost:{occupied_port}/auth/callback?code=form1upper&state={st1_upper}"
        ))
        .await
        .expect("form 1 uppercase scheme");
    assert_eq!(creds1_upper.account_id, "acct_form1upper");

    // Form 2: Query string (?code=...&state=...) succeeds
    let s2 = manager.start_login().await.unwrap();
    let st2 = parse_query_map(&s2.authorize_url).remove("state").unwrap();
    let creds2 = manager
        .complete_login_manual(&format!("?code=form2&state={st2}"))
        .await
        .expect("form 2");
    assert_eq!(creds2.account_id, "acct_form2");

    // Form 2 (schemeless address-bar URL): localhost:<port>/auth/callback?code=...&state=... succeeds
    let s2_schemeless = manager.start_login().await.unwrap();
    let st2_schemeless = parse_query_map(&s2_schemeless.authorize_url)
        .remove("state")
        .unwrap();
    let creds2_schemeless = manager
        .complete_login_manual(&format!(
            "localhost:{occupied_port}/auth/callback?code=form2schemeless&state={st2_schemeless}"
        ))
        .await
        .expect("form 2 schemeless address-bar URL");
    assert_eq!(creds2_schemeless.account_id, "acct_form2schemeless");

    // Form 3: code#state shorthand succeeds
    let s3 = manager.start_login().await.unwrap();
    let st3 = parse_query_map(&s3.authorize_url).remove("state").unwrap();
    let creds3 = manager
        .complete_login_manual(&format!("form3#{st3}"))
        .await
        .expect("form 3");
    assert_eq!(creds3.account_id, "acct_form3");

    // Form 4: Raw authorization code succeeds
    let _s4 = manager.start_login().await.unwrap();
    let creds4 = manager
        .complete_login_manual("form4raw")
        .await
        .expect("form 4");
    assert_eq!(creds4.account_id, "acct_form4raw");
    assert_eq!(token_hits.load(Ordering::SeqCst), 6);

    drop(blocker);
    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_fast_path_concurrent_serialization_401_dedup_invalid_grant_and_disconnect() {
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let refresh_hits_clone = refresh_hits.clone();
    let mode = Arc::new(Mutex::new("ok".to_string()));
    let mode_clone = mode.clone();

    let router = Router::new().route(
        "/oauth/token",
        post(move |body: Bytes| {
            let hits = refresh_hits_clone.clone();
            let mode = mode_clone.clone();
            async move {
                let hit_num = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let pairs: HashMap<String, String> = form_urlencoded::parse(&body)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                assert_eq!(
                    pairs.get("grant_type").map(String::as_str),
                    Some("refresh_token")
                );
                // Small delay to ensure concurrent waiters pile up on locks
                tokio::time::sleep(Duration::from_millis(40)).await;
                let current_mode = mode.lock().await.clone();
                match current_mode.as_str() {
                    "invalid_grant" => (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({"error": "invalid_grant"})),
                    )
                        .into_response(),
                    "reused" => (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({"error": {"code": "refresh_token_reused"}})),
                    )
                        .into_response(),
                    "unauth" => StatusCode::UNAUTHORIZED.into_response(),
                    _ => {
                        let jwt = make_test_jwt(&json!({
                            "exp": (current_utc_epoch_ms() / 1000) + 7200,
                            "https://api.openai.com/auth": {
                                "chatgpt_account_id": "acct_refreshed_1",
                                "chatgpt_plan_type": "pro"
                            },
                            "jti": format!("rot_{hit_num}")
                        }));
                        axum::Json(json!({
                            "access_token": jwt,
                            "refresh_token": format!("rt_rotated_{hit_num}"),
                            "expires_in": 7200
                        }))
                        .into_response()
                    }
                }
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let store1 = Arc::new(FileAuthStore::for_config_path(&cfg_path).unwrap());
    let store2 = Arc::new(FileAuthStore::for_config_path(&cfg_path).unwrap());

    let opts = CodexAuthOptions {
        oauth_issuer: issuer,
        callback_bind_port: 0,
        login_ttl: Duration::from_secs(30),
        refresh_margin: Duration::from_secs(300),
        request_timeout: Duration::from_secs(5),
        wake_detector: None,
    };
    let mgr1 = CodexAuthManager::with_options(store1.clone(), opts.clone()).unwrap();
    let mgr2 = CodexAuthManager::with_options(store2.clone(), opts).unwrap();

    // 0. Unauthenticated -> NotAuthenticated
    assert!(matches!(
        mgr1.valid_credentials(false).await,
        Err(ProviderError::NotAuthenticated(_))
    ));

    // 1. Two managers using fresh legacy credentials agree on a stable on-disk binding
    // without calling OAuth or changing any other part of the stored credential.
    let fresh_creds = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("fresh_tok"),
        refresh_token: SecretString::new("rt_fresh"),
        id_token: None,
        account_id: "acct_refreshed_1".to_string(),
        expires_at_ms: current_utc_epoch_ms() + 3_600_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("j***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    };
    store1.save_codex(&fresh_creds).unwrap();
    {
        let _held = CodexRefreshLock::acquire(store1.auth_dir().unwrap()).unwrap();
        let available =
            tokio::time::timeout(Duration::from_millis(500), mgr1.valid_credentials(false))
                .await
                .expect("legacy inference must not wait for a refresh lock")
                .unwrap();
        assert_eq!(available, fresh_creds);
        assert_eq!(store2.load_codex().unwrap(), Some(fresh_creds.clone()));
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 0);
    }
    let first = mgr1.valid_credentials(false).await;
    // The peer may have read legacy credentials just before the binding was committed.
    let second = mgr2
        .backfill_legacy_quota_binding(fresh_creds.clone())
        .await;
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 0);
    let first = first.unwrap();
    let binding = first
        .quota_binding
        .expect("legacy sign-in is bound on first use");
    let mut expected = fresh_creds.clone();
    expected.quota_binding = Some(binding);
    assert_eq!(first, expected);
    assert_eq!(second.unwrap(), expected);
    assert_eq!(store2.load_codex().unwrap(), Some(expected));

    // 2. Near-expiry (< 5m) with 6 concurrent tasks across 2 independent CodexAuthManager instances
    // sharing FileAuthStore -> EXACTLY 1 POST /oauth/token under .codex-refresh.lock
    let mut expiring = fresh_creds.clone();
    expiring.access_token = SecretString::new("expiring_tok");
    expiring.expires_at_ms = current_utc_epoch_ms() + 60_000;
    store1.save_codex(&expiring).unwrap();

    let mut handles = Vec::new();
    for i in 0..6 {
        let mgr = if i % 2 == 0 {
            mgr1.clone()
        } else {
            mgr2.clone()
        };
        handles.push(tokio::spawn(async move {
            mgr.valid_credentials(false).await.unwrap()
        }));
    }
    let mut rotated_tokens = Vec::new();
    for h in handles {
        rotated_tokens.push(h.await.unwrap().access_token.expose().to_string());
    }
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
    assert!(rotated_tokens.iter().all(|t| t == &rotated_tokens[0]));
    assert_ne!(rotated_tokens[0], "expiring_tok");
    // Verify email_hint preserved from previous creds when refresh response omitted id_token
    let on_disk = store1.load_codex().unwrap().unwrap();
    assert_eq!(on_disk.email_hint.as_deref(), Some("j***@example.com"));
    assert!(store1.codex_refresh_lock_path().exists());

    // 3. Concurrent force_refresh (401 stampede) across 2 tasks -> EXACTLY 1 additional hit
    let h1 = {
        let m = mgr1.clone();
        tokio::spawn(async move { m.valid_credentials(true).await.unwrap() })
    };
    let h2 = {
        let m = mgr1.clone();
        tokio::spawn(async move { m.valid_credentials(true).await.unwrap() })
    };
    let r1 = h1.await.unwrap();
    let r2 = h2.await.unwrap();
    assert_eq!(r1.access_token, r2.access_token);
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 2);

    // 4. invalid_grant, refresh_token_reused, and 401 -> AuthExpired without deleting codex.json
    for err_mode in ["invalid_grant", "reused", "unauth"] {
        *mode.lock().await = err_mode.to_string();
        let err = mgr1
            .valid_credentials(true)
            .await
            .expect_err("must fail with AuthExpired");
        match err {
            ProviderError::AuthExpired(msg) => {
                assert_eq!(msg, CODEX_SESSION_EXPIRED_MSG);
            }
            other => panic!("expected AuthExpired for mode '{err_mode}', got {other:?}"),
        }
        assert!(
            store1.codex_path().exists(),
            "auth/codex.json must not be silently deleted on refresh error"
        );
    }

    // 5. disconnect cancels pending login and clears auth/codex.json
    let pending = mgr1.start_login().await.unwrap();
    let port = pending.callback_port.unwrap();
    assert!(mgr1.is_login_pending().await);
    mgr1.disconnect().await.unwrap();
    assert!(!mgr1.is_login_pending().await);
    assert_eq!(store1.load_codex().unwrap(), None);
    assert!(!store1.codex_path().exists());
    let rebind = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .expect("disconnect must release pending callback port");
    drop(rebind);

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_oauth_exchange_preserves_pending_and_prevents_resurrection_and_clobber() {
    use tokio::sync::Notify;

    type ExchangeGate = (Arc<Notify>, Arc<Notify>);

    let gates: Arc<Mutex<HashMap<String, ExchangeGate>>> = Arc::new(Mutex::new(HashMap::new()));
    let token_hits = Arc::new(AtomicUsize::new(0));

    let register_gate = |code: &str| {
        let arrived = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        (code.to_string(), arrived, release)
    };

    let (c_happy, happy_arrived, happy_release) = register_gate("slow_happy");
    let (c_disc, disc_arrived, disc_release) = register_gate("slow_disconnect");
    let (c_s1, s1_arrived, s1_release) = register_gate("slow_session1");
    let (c_manual, manual_arrived, manual_release) = register_gate("slow_manual");
    {
        let mut g = gates.lock().await;
        g.insert(c_happy, (happy_arrived.clone(), happy_release.clone()));
        g.insert(c_disc, (disc_arrived.clone(), disc_release.clone()));
        g.insert(c_s1, (s1_arrived.clone(), s1_release.clone()));
        g.insert(c_manual, (manual_arrived.clone(), manual_release.clone()));
    }

    let gates_route = gates.clone();
    let hits_route = token_hits.clone();
    let router = Router::new().route(
        "/oauth/token",
        post(move |body: Bytes| {
            let gates = gates_route.clone();
            let hits = hits_route.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let pairs: HashMap<String, String> = form_urlencoded::parse(&body)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let code = pairs.get("code").cloned().unwrap_or_default();
                let gate = gates.lock().await.get(&code).cloned();
                if let Some((arrived, release)) = gate {
                    arrived.notify_one();
                    release.notified().await;
                }
                let jwt = make_test_jwt(&json!({
                    "exp": (current_utc_epoch_ms() / 1000) + 3600,
                    "https://api.openai.com/auth": {
                        "chatgpt_account_id": format!("acct_{code}"),
                        "chatgpt_plan_type": "pro"
                    }
                }));
                axum::Json(json!({
                    "access_token": jwt,
                    "refresh_token": format!("rt_{code}"),
                    "expires_in": 3600
                }))
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    let tmp = TempDir::new().unwrap();
    let store =
        Arc::new(FileAuthStore::for_config_path(&tmp.path().join("config.json")).expect("store"));
    let manager = CodexAuthManager::with_options(
        store.clone(),
        CodexAuthOptions {
            oauth_issuer: issuer,
            callback_bind_port: 0,
            login_ttl: Duration::from_secs(30),
            request_timeout: Duration::from_secs(10),
            ..Default::default()
        },
    )
    .expect("manager");
    let http = loopback_http_client();

    // 1. Slow /oauth/token (> CANCEL_TEARDOWN_GRACE = 50ms):
    //    is_login_pending() stays true, listener stays bound until done_rx, duplicate/manual rejected,
    //    and is_login_pending() becomes false only after auth/codex.json is persisted.
    let s_happy = manager.start_login().await.unwrap();
    let port_happy = s_happy.callback_port.unwrap();
    let state_happy = parse_query_map(&s_happy.authorize_url)
        .remove("state")
        .unwrap();

    let http_cb = http.clone();
    let state_happy_cb = state_happy.clone();
    let cb_task = tokio::spawn(async move {
        http_cb
            .get(format!(
                "http://127.0.0.1:{port_happy}{CODEX_CALLBACK_PATH}?code=slow_happy&state={state_happy_cb}"
            ))
            .send()
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), happy_arrived.notified())
        .await
        .expect("slow_happy must reach /oauth/token");
    // Sleep 200ms (> CANCEL_TEARDOWN_GRACE = 50ms) while /oauth/token is still blocked.
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(
        manager.is_login_pending().await,
        "is_login_pending() must remain true while /oauth/token is in-flight"
    );
    assert_eq!(store.load_codex().unwrap(), None);
    assert!(
        TcpListener::bind((Ipv4Addr::LOCALHOST, port_happy))
            .await
            .is_err(),
        "callback listener must stay bound past CANCEL_TEARDOWN_GRACE until done_rx"
    );
    // Duplicate callback and manual completion must both be rejected while exchanging.
    let dup_resp = http
        .get(format!(
            "http://127.0.0.1:{port_happy}{CODEX_CALLBACK_PATH}?code=slow_happy&state={state_happy}"
        ))
        .send()
        .await
        .expect("duplicate callback should reach live listener");
    assert_eq!(dup_resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        matches!(
            manager
                .complete_login_manual(&format!("slow_happy#{state_happy}"))
                .await,
            Err(ProviderError::OAuth(_))
        ),
        "manual completion must fail while callback exchange is in-flight"
    );
    assert_eq!(token_hits.load(Ordering::SeqCst), 1);

    happy_release.notify_one();
    let cb_resp = cb_task
        .await
        .expect("callback task join")
        .expect("callback HTTP response");
    assert_eq!(cb_resp.status(), StatusCode::OK);
    assert!(!manager.is_login_pending().await);
    let saved_happy = store
        .load_codex()
        .unwrap()
        .expect("auth/codex.json persisted");
    assert_eq!(saved_happy.account_id, "acct_slow_happy");

    let mut released = false;
    for _ in 0..100 {
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port_happy))
            .await
            .is_ok()
        {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        released,
        "listener must release port via done_rx after save"
    );

    // 2. disconnect() mid-exchange prevents credential resurrection even after slow /oauth/token finishes.
    manager.disconnect().await.unwrap();
    let s_disc = manager.start_login().await.unwrap();
    let port_disc = s_disc.callback_port.unwrap();
    let state_disc = parse_query_map(&s_disc.authorize_url)
        .remove("state")
        .unwrap();

    let http_disc = http.clone();
    let cb_disc_task = tokio::spawn(async move {
        http_disc
            .get(format!(
                "http://127.0.0.1:{port_disc}{CODEX_CALLBACK_PATH}?code=slow_disconnect&state={state_disc}"
            ))
            .send()
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), disc_arrived.notified())
        .await
        .expect("slow_disconnect must reach /oauth/token");
    manager.disconnect().await.unwrap();
    assert!(!manager.is_login_pending().await);
    assert_eq!(store.load_codex().unwrap(), None);

    disc_release.notify_one();
    let _ = cb_disc_task.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        store.load_codex().unwrap(),
        None,
        "slow callback must never resurrect auth/codex.json after disconnect()"
    );

    // 3. start_login() Session 2 mid-exchange cancels Session 1 and Session 1 CANNOT overwrite Session 2.
    let s1 = manager.start_login().await.unwrap();
    let port_s1 = s1.callback_port.unwrap();
    let state_s1 = parse_query_map(&s1.authorize_url).remove("state").unwrap();

    let http_s1 = http.clone();
    let cb_s1_task = tokio::spawn(async move {
        http_s1
            .get(format!(
                "http://127.0.0.1:{port_s1}{CODEX_CALLBACK_PATH}?code=slow_session1&state={state_s1}"
            ))
            .send()
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), s1_arrived.notified())
        .await
        .expect("slow_session1 must reach /oauth/token");

    let s2 = manager.start_login().await.unwrap();
    let rebind_s1 = TcpListener::bind((Ipv4Addr::LOCALHOST, port_s1))
        .await
        .expect("starting Session 2 must deterministically release Session 1 callback port");
    drop(rebind_s1);
    let port_s2 = s2.callback_port.unwrap();
    let state_s2 = parse_query_map(&s2.authorize_url).remove("state").unwrap();
    let cb_s2_resp = http
        .get(format!(
            "http://127.0.0.1:{port_s2}{CODEX_CALLBACK_PATH}?code=fast_session2&state={state_s2}"
        ))
        .send()
        .await
        .expect("session 2 callback");
    assert_eq!(cb_s2_resp.status(), StatusCode::OK);
    assert_eq!(
        store.load_codex().unwrap().unwrap().account_id,
        "acct_fast_session2"
    );

    s1_release.notify_one();
    let _ = cb_s1_task.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        store.load_codex().unwrap().unwrap().account_id,
        "acct_fast_session2",
        "stale Session 1 callback must never overwrite Session 2 credentials"
    );

    // 4. disconnect() during in-flight complete_login_manual prevents credential resurrection.
    manager.disconnect().await.unwrap();
    let s_manual = manager.start_login().await.unwrap();
    let state_manual = parse_query_map(&s_manual.authorize_url)
        .remove("state")
        .unwrap();
    let mgr_manual = manager.clone();
    let manual_task = tokio::spawn(async move {
        mgr_manual
            .complete_login_manual(&format!("slow_manual#{state_manual}"))
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), manual_arrived.notified())
        .await
        .expect("slow_manual must reach /oauth/token");
    assert!(manager.is_login_pending().await);

    manager.disconnect().await.unwrap();
    assert!(!manager.is_login_pending().await);

    manual_release.notify_one();
    let manual_res = manual_task.await.expect("manual task join");
    assert!(
        matches!(manual_res, Err(ProviderError::OAuth(_))),
        "disconnected in-flight manual exchange must fail closed, got {manual_res:?}"
    );
    assert_eq!(
        store.load_codex().unwrap(),
        None,
        "disconnected in-flight manual exchange must never resurrect auth/codex.json"
    );

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_commit_guarded_against_concurrent_disconnect_and_account_switch() {
    use tokio::sync::Notify;

    type RefreshGate = (Arc<Notify>, Arc<Notify>);

    let gates: Arc<Mutex<HashMap<String, RefreshGate>>> = Arc::new(Mutex::new(HashMap::new()));
    let make_gate = |rt: &str| {
        (
            rt.to_string(),
            Arc::new(Notify::new()),
            Arc::new(Notify::new()),
        )
    };
    let (rt_disc, disc_arrived, disc_release) = make_gate("rt_acct_a_disc");
    let (rt_switch, switch_arrived, switch_release) = make_gate("rt_acct_a_switch");
    let (rt_xproc, xproc_arrived, xproc_release) = make_gate("rt_acct_a_xproc");
    {
        let mut g = gates.lock().await;
        g.insert(rt_disc, (disc_arrived.clone(), disc_release.clone()));
        g.insert(rt_switch, (switch_arrived.clone(), switch_release.clone()));
        g.insert(rt_xproc, (xproc_arrived.clone(), xproc_release.clone()));
    }

    let gates_route = gates.clone();
    let router = Router::new().route(
        "/oauth/token",
        post(move |body: Bytes| {
            let gates = gates_route.clone();
            async move {
                let pairs: HashMap<String, String> = form_urlencoded::parse(&body)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let grant_type = pairs.get("grant_type").map(String::as_str).unwrap_or("");
                match grant_type {
                    "refresh_token" => {
                        let rt = pairs.get("refresh_token").cloned().unwrap_or_default();
                        let gate = gates.lock().await.get(&rt).cloned();
                        if let Some((arrived, release)) = gate {
                            arrived.notify_one();
                            release.notified().await;
                        }
                        let jwt = make_test_jwt(&json!({
                            "exp": (current_utc_epoch_ms() / 1000) + 7200,
                            "https://api.openai.com/auth": {
                                "chatgpt_account_id": "acct_a_stale_refreshed",
                                "chatgpt_plan_type": "pro"
                            }
                        }));
                        axum::Json(json!({
                            "access_token": jwt,
                            "refresh_token": format!("{rt}_rotated"),
                            "expires_in": 7200
                        }))
                    }
                    "authorization_code" => {
                        let jwt = make_test_jwt(&json!({
                            "exp": (current_utc_epoch_ms() / 1000) + 7200,
                            "https://api.openai.com/auth": {
                                "chatgpt_account_id": "acct_b_new",
                                "chatgpt_plan_type": "plus"
                            }
                        }));
                        axum::Json(json!({
                            "access_token": jwt,
                            "refresh_token": "rt_acct_b_new",
                            "expires_in": 7200
                        }))
                    }
                    other => panic!("unexpected grant_type: {other}"),
                }
            }
        }),
    );
    let (issuer, server_handle) = spawn_mock_oauth_server(router).await;

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let store = Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("store"));
    let external_store =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("external store"));
    let manager = CodexAuthManager::with_options(
        store.clone(),
        CodexAuthOptions {
            oauth_issuer: issuer,
            callback_bind_port: 0,
            login_ttl: Duration::from_secs(30),
            refresh_margin: Duration::from_secs(300),
            request_timeout: Duration::from_secs(10),
            wake_detector: None,
        },
    )
    .expect("manager");

    let make_acct_a = |access: &str, refresh: &str| CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new(access),
        refresh_token: SecretString::new(refresh),
        id_token: None,
        account_id: "acct_a_initial".to_string(),
        expires_at_ms: current_utc_epoch_ms() + 3_600_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("a***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    };

    // (a) disconnect() called mid-refresh returns promptly without deadlock,
    //     valid_credentials(true) returns NotAuthenticated, and auth/codex.json stays None.
    store
        .save_codex(&make_acct_a("tok_a_disc", "rt_acct_a_disc"))
        .unwrap();
    let mgr_a = manager.clone();
    let refresh_a = tokio::spawn(async move { mgr_a.valid_credentials(true).await });

    tokio::time::timeout(Duration::from_secs(2), disc_arrived.notified())
        .await
        .expect("refresh (a) must reach /oauth/token");

    tokio::time::timeout(Duration::from_secs(2), manager.disconnect())
        .await
        .expect("disconnect() must not deadlock while refresh is in-flight")
        .expect("disconnect() succeeds");
    assert_eq!(store.load_codex().unwrap(), None);

    disc_release.notify_one();
    let res_a = refresh_a.await.expect("refresh (a) join");
    assert!(
        matches!(res_a, Err(ProviderError::NotAuthenticated(_))),
        "stale refresh after disconnect() must fail with NotAuthenticated, got {res_a:?}"
    );
    assert_eq!(
        store.load_codex().unwrap(),
        None,
        "stale refresh must never resurrect auth/codex.json after disconnect()"
    );
    assert!(!store.codex_path().exists());

    // (b) disconnect() + signing into Account B via complete_login_manual mid-Account-A-refresh
    //     leaves store holding Account B while Account A's stale refresh returns NotAuthenticated.
    store
        .save_codex(&make_acct_a("tok_a_switch", "rt_acct_a_switch"))
        .unwrap();
    let mgr_b = manager.clone();
    let refresh_b = tokio::spawn(async move { mgr_b.valid_credentials(true).await });

    tokio::time::timeout(Duration::from_secs(2), switch_arrived.notified())
        .await
        .expect("refresh (b) must reach /oauth/token");

    tokio::time::timeout(Duration::from_secs(2), manager.disconnect())
        .await
        .expect("disconnect() in (b) must not deadlock")
        .expect("disconnect() succeeds");
    let login_b = manager.start_login().await.expect("start Account B login");
    let state_b = parse_query_map(&login_b.authorize_url)
        .remove("state")
        .unwrap();
    let creds_b = manager
        .complete_login_manual(&format!("code_acct_b#{state_b}"))
        .await
        .expect("complete Account B manual login");
    assert_eq!(creds_b.account_id, "acct_b_new");
    assert_eq!(
        store.load_codex().unwrap().unwrap().account_id,
        "acct_b_new"
    );

    switch_release.notify_one();
    let res_b = refresh_b.await.expect("refresh (b) join");
    assert!(
        matches!(res_b, Err(ProviderError::NotAuthenticated(_))),
        "stale Account A refresh after Account B sign-in must return NotAuthenticated, got {res_b:?}"
    );
    let stored_after_b = store
        .load_codex()
        .unwrap()
        .expect("Account B credentials must remain persisted");
    assert_eq!(
        stored_after_b.account_id, "acct_b_new",
        "stale Account A refresh must never clobber Account B"
    );
    assert_eq!(stored_after_b.refresh_token.expose(), "rt_acct_b_new");

    // (c) Cross-process disconnect (external_store.clear_codex() without touching manager's
    //     in-process disconnect_epoch) mid-refresh is also caught by pre-save load_codex() check.
    store
        .save_codex(&make_acct_a("tok_a_xproc", "rt_acct_a_xproc"))
        .unwrap();
    let mgr_c = manager.clone();
    let refresh_c = tokio::spawn(async move { mgr_c.valid_credentials(true).await });

    tokio::time::timeout(Duration::from_secs(2), xproc_arrived.notified())
        .await
        .expect("refresh (c) must reach /oauth/token");

    external_store.clear_codex().expect("cross-process clear");
    xproc_release.notify_one();
    let res_c = refresh_c.await.expect("refresh (c) join");
    assert!(
        matches!(res_c, Err(ProviderError::NotAuthenticated(_))),
        "stale refresh after cross-process clear must return NotAuthenticated, got {res_c:?}"
    );
    assert_eq!(
        store.load_codex().unwrap(),
        None,
        "stale refresh must never resurrect auth/codex.json after cross-process clear"
    );

    server_handle.abort();
}
