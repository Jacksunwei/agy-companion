use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use companion_providers::agents::AgentRuntimeEnv;
use http::{StatusCode, header};
use tempfile::TempDir;
use tokio::net::TcpListener;

use super::*;
use crate::sidecar_ui::agents::AgentProvidersStatusCache;
use crate::sidecar_ui::{
    SIDECAR_TOKEN_HEADER, build_sidecar_ui_router, build_sidecar_ui_router_with_agent_cache,
};

#[cfg(unix)]
fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_provider_routes_enforce_auth_content_type_and_deny_unknown_fields() {
    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let router = build_sidecar_ui_router(ui, Some("secret-agent-token".to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    for path in [
        "/_api/test_agent_provider",
        "/_api/setup_grok_build_runtime",
    ] {
        let unauth = client
            .post(format!("http://{addr}{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("unauth");
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let wrong_ct = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, "secret-agent-token")
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("wrong ct");
        assert_eq!(wrong_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    let missing_provider = client
        .post(format!("http://{addr}/_api/test_agent_provider"))
        .header(SIDECAR_TOKEN_HEADER, "secret-agent-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("missing provider");
    assert_eq!(missing_provider.status(), StatusCode::BAD_REQUEST);

    let unknown_test_field = client
        .post(format!("http://{addr}/_api/test_agent_provider"))
        .header(SIDECAR_TOKEN_HEADER, "secret-agent-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"codex","extra":true}"#)
        .send()
        .await
        .expect("unknown test field");
    assert_eq!(unknown_test_field.status(), StatusCode::BAD_REQUEST);

    let unknown_setup_field = client
        .post(format!("http://{addr}/_api/setup_grok_build_runtime"))
        .header(SIDECAR_TOKEN_HEADER, "secret-agent-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"extra":true}"#)
        .send()
        .await
        .expect("unknown setup field");
    assert_eq!(unknown_setup_field.status(), StatusCode::BAD_REQUEST);

    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_overlays_agent_providers_status_saves_toggles_tests_and_installs_runtime() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("data").join("usage");
    write_usage_config(&tmp, &usage_dir);

    let bin_dir = tmp.path().join("bin");
    let home_dir = tmp.path().join("home");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(&home_dir).expect("home dir");

    let codex_bin = write_exec_script(
        &bin_dir,
        "codex",
        r#"
if [ "$1" = "--version" ]; then echo "codex-cli 0.149.1"; exit 0; fi
if [ "$1" = "login" ]; then echo "Logged in using ChatGPT"; exit 0; fi
exit 1
"#,
    );
    let claude_bin = write_exec_script(
        &bin_dir,
        "claude",
        r#"
if [ "$1" = "--version" ]; then echo "2.1.330 (Claude Code)"; exit 0; fi
if [ "$1" = "auth" ]; then echo '{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"pro"}'; exit 0; fi
exit 1
"#,
    );
    let node_bin = write_exec_script(
        &bin_dir,
        "node",
        r#"
if [ "$1" = "--version" ]; then echo "v24.16.0"; exit 0; fi
read -r _line
echo '{"type":"probe_result","ok":true,"userEmail":"dev@example.com"}'
"#,
    );
    let npm_bin = write_exec_script(
        &bin_dir,
        "npm",
        r#"
/bin/mkdir -p node_modules/@cursor/sdk
printf '{"name":"@cursor/sdk","main":"index.mjs"}\n' > node_modules/@cursor/sdk/package.json
printf 'export class Cursor {}\n' > node_modules/@cursor/sdk/index.mjs
"#,
    );

    let env = AgentRuntimeEnv {
        codex_bin: Some(codex_bin),
        claude_bin: Some(claude_bin),
        node_bin: Some(node_bin),
        npm_bin: Some(npm_bin),
        grok_sdk_dir: None,
        home_dir: Some(home_dir),
        path_env: Some(bin_dir.into_os_string()),
        timeout_override: Some(Duration::from_secs(2)),
        extra_env_before_scrub: Vec::new(),
    };

    let ui = isolated_ui_server(&tmp);
    let cache = Arc::new(AgentProvidersStatusCache::with_ttl_and_env(
        Arc::clone(&ui),
        Duration::from_secs(60),
        Duration::from_millis(250),
        env,
    ));
    let router =
        build_sidecar_ui_router_with_agent_cache(ui, Some("tok-agents".to_string()), cache);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 1. Initial get_settings populates agent_providers_status quickly without blocking.
    let get_resp = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-agents")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("get_settings");
    assert_eq!(get_resp.status(), StatusCode::OK);
    let snap: serde_json::Value = get_resp.json().await.expect("json");
    assert_eq!(
        snap["agent_providers_status"]["codex"]["cli_found"].as_bool(),
        Some(true)
    );
    assert_eq!(
        snap["agent_providers_status"]["codex"]["authenticated"].as_bool(),
        Some(true)
    );
    assert_eq!(
        snap["agent_providers_status"]["claude"]["plan_hint"].as_str(),
        Some("pro")
    );
    assert_eq!(
        snap["agent_providers_status"]["grok_build"]["runtime_ready"].as_bool(),
        Some(false)
    );

    // 2. save_settings persists codex toggle/mode/model and grok_build key without leaking plaintext.
    let secret = "grok_sidecar_route_secret_1234";
    let save_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-agents")
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "agent_providers": {
                    "codex": { "enabled": true, "default_mode": "agent", "default_model": "gpt-5.4" },
                    "grok_build": { "api_key": { "set": secret }, "enabled": true }
                }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("save_settings");
    assert_eq!(save_resp.status(), StatusCode::OK);
    let save_text = save_resp.text().await.expect("save text");
    assert!(
        !save_text.contains(secret),
        "save_settings must never leak plaintext grok key"
    );
    let saved: serde_json::Value = serde_json::from_str(&save_text).expect("saved json");
    assert_eq!(
        saved["config"]["agent_providers"]["codex"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        saved["config"]["agent_providers"]["grok_build"]["api_key_hint"].as_str(),
        Some("grok...1234")
    );
    assert_eq!(
        saved["agent_providers_status"]["grok_build"]["authenticated"].as_bool(),
        Some(true)
    );

    // 3. One-click setup_grok_build_runtime installs SDK and updates status.
    let setup_resp = client
        .post(format!("http://{addr}/_api/setup_grok_build_runtime"))
        .header(SIDECAR_TOKEN_HEADER, "tok-agents")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("setup runtime");
    assert_eq!(setup_resp.status(), StatusCode::OK);
    let setup_json: serde_json::Value = setup_resp.json().await.expect("setup json");
    assert_eq!(setup_json["ok"].as_bool(), Some(true));
    assert_eq!(setup_json["status"]["runtime_ready"].as_bool(), Some(true));
    assert_eq!(setup_json["status"]["authenticated"].as_bool(), Some(true));

    // 4. test_agent_provider probes Grok Build live and updates cache.
    let test_resp = client
        .post(format!("http://{addr}/_api/test_agent_provider"))
        .header(SIDECAR_TOKEN_HEADER, "tok-agents")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"grok-build"}"#)
        .send()
        .await
        .expect("test agent provider");
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_json: serde_json::Value = test_resp.json().await.expect("test json");
    assert_eq!(test_json["ok"].as_bool(), Some(true));
    assert_eq!(test_json["provider"].as_str(), Some("grok-build"));
    assert_eq!(
        test_json["status"]["account_hint"].as_str(),
        Some("d***@example.com")
    );

    // 5. Replacing the Grok Build key immediately clears stale live account_hint from the cache.
    let replace_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-agents")
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "agent_providers": {
                    "grok_build": { "api_key": { "set": "grok_replaced_key_5678" } }
                }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("replace grok key");
    assert_eq!(replace_resp.status(), StatusCode::OK);
    let replaced: serde_json::Value = replace_resp.json().await.expect("replaced json");
    assert_eq!(
        replaced["agent_providers_status"]["grok_build"]["authenticated"].as_bool(),
        Some(true)
    );
    assert_eq!(
        replaced["agent_providers_status"]["grok_build"]["account_hint"].as_str(),
        Some("grok...5678")
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_settings_does_not_block_on_slow_agent_probe() {
    let tmp = TempDir::new().expect("tmp");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    let slow_codex = write_exec_script(&bin_dir, "codex", "/bin/sleep 2");

    let env = AgentRuntimeEnv {
        codex_bin: Some(slow_codex),
        claude_bin: Some(tmp.path().join("missing-claude")),
        node_bin: Some(tmp.path().join("missing-node")),
        npm_bin: None,
        grok_sdk_dir: None,
        home_dir: Some(tmp.path().to_path_buf()),
        path_env: Some(bin_dir.into_os_string()),
        timeout_override: Some(Duration::from_secs(3)),
        extra_env_before_scrub: Vec::new(),
    };

    let ui = isolated_ui_server(&tmp);
    let cache = Arc::new(AgentProvidersStatusCache::with_ttl_and_env(
        Arc::clone(&ui),
        Duration::from_secs(60),
        Duration::from_millis(50),
        env,
    ));
    let router = build_sidecar_ui_router_with_agent_cache(ui, Some("tok-slow".to_string()), cache);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    let started = Instant::now();
    let resp = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-slow")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("get_settings");
    let elapsed = started.elapsed();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        elapsed < Duration::from_millis(300),
        "get_settings blocked for {elapsed:?} on slow agent probe"
    );
    let json: serde_json::Value = resp.json().await.expect("json");
    assert!(
        json.get("agent_providers_status").is_none(),
        "cold slow probe should omit agent_providers_status instead of blocking"
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn login_agent_provider_enforces_token_rejects_grok_and_logs_in() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let marker = tmp.path().join("claude-signed-in");

    let claude_script = bin_dir.join("claude");
    std::fs::write(
        &claude_script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"2.1.330\"; exit 0; fi\n\
             if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"login\" ]; then : > \"{}\"; exit 0; fi\n\
             if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then\n\
               if [ -f \"{}\" ]; then echo '{{\"loggedIn\":true,\"authMethod\":\"claudeai\",\"subscriptionType\":\"pro\"}}';\n\
               else echo '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'; fi\n\
               exit 0;\n\
             fi\nexit 1\n",
            marker.display(),
            marker.display()
        ),
    )
    .expect("write claude script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&claude_script)
            .expect("meta")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&claude_script, perms).expect("chmod");
    }

    let env = AgentRuntimeEnv {
        codex_bin: Some(tmp.path().join("missing-codex")),
        claude_bin: Some(claude_script),
        node_bin: Some(tmp.path().join("missing-node")),
        npm_bin: None,
        grok_sdk_dir: None,
        home_dir: Some(tmp.path().to_path_buf()),
        path_env: Some(bin_dir.into_os_string()),
        timeout_override: Some(Duration::from_secs(3)),
        extra_env_before_scrub: Vec::new(),
    };

    let ui = isolated_ui_server(&tmp);
    let cache = Arc::new(AgentProvidersStatusCache::with_ttl_and_env(
        Arc::clone(&ui),
        Duration::from_secs(60),
        Duration::from_millis(50),
        env,
    ));
    let router = build_sidecar_ui_router_with_agent_cache(ui, Some("tok-login".to_string()), cache);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 401 without token
    let unauth = client
        .post(format!("http://{addr}/_api/login_agent_provider"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"claude"}"#)
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 400 for grok-build
    let bad = client
        .post(format!("http://{addr}/_api/login_agent_provider"))
        .header(SIDECAR_TOKEN_HEADER, "tok-login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"grok-build"}"#)
        .send()
        .await
        .expect("bad");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // 200 for claude
    let ok_resp = client
        .post(format!("http://{addr}/_api/login_agent_provider"))
        .header(SIDECAR_TOKEN_HEADER, "tok-login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"claude"}"#)
        .send()
        .await
        .expect("ok");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let body: serde_json::Value = ok_resp.json().await.expect("json");
    assert_eq!(body["ok"], true, "body={body}");
    assert_eq!(body["status"]["authenticated"], true);
    assert_eq!(body["status"]["plan_hint"], "pro");

    server.abort();
}
