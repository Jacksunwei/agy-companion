use super::*;
use companion_core::{
    AgentMode, AgentProviderId, PROXY_PLACEHOLDER_API_KEY, RedactedAgentProvidersConfig,
    XAI_API_KEY_WRONG_HARNESS_MSG,
};
use companion_providers::agents::AgentRuntimeEnv;

#[cfg(unix)]
fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    path
}

#[test]
fn agent_providers_settings_args_deny_unknown_fields_at_every_nesting_level() {
    for bad in [
        r#"{"agent_providers":{"unknown_agent":1}}"#,
        r#"{"agent_providers":{"codex":{"unknown_field":1}}}"#,
        r#"{"agent_providers":{"claude":{"unknown_field":1}}}"#,
        r#"{"agent_providers":{"grok_build":{"unknown_field":1}}}"#,
    ] {
        assert!(
            serde_json::from_str::<SaveSettingsArgs>(bad).is_err(),
            "must reject unknown field in SaveSettingsArgs: {bad}"
        );
    }

    assert!(
        serde_json::from_str::<TestAgentProviderArgs>(r#"{"provider":"codex","extra":1}"#).is_err()
    );
    assert!(serde_json::from_str::<TestAgentProviderArgs>(r#"{"provider":"unknown"}"#).is_err());
    assert!(serde_json::from_str::<SetupGrokBuildRuntimeArgs>(r#"{"extra":1}"#).is_err());

    assert_eq!(
        serde_json::from_str::<TestAgentProviderArgs>(r#"{"provider":"grok-build"}"#)
            .expect("valid test args"),
        TestAgentProviderArgs {
            provider: Some(AgentProviderId::GrokBuild),
        }
    );
    assert_eq!(
        serde_json::from_str::<SetupGrokBuildRuntimeArgs>(r#"{}"#).expect("valid setup args"),
        SetupGrokBuildRuntimeArgs {}
    );
}

#[tokio::test]
async fn save_settings_agent_providers_persists_config_and_grok_build_key_without_leaking() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let mut initial = config_with_port(free_closed_port().await);
    initial.usage_dir = Some(tmp.path().join("usage"));
    initial.save_secure(&cfg_path).expect("save initial");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());
    let secret = "grok_super_secret_agent_key_3581";

    // 1. Reject xai- inference keys and placeholder keys without mutating disk.
    let xai_err = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    grok_build: Some(GrokBuildSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("xai-wrong-harness-key".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("must reject xai- key");
    assert!(
        xai_err.contains(XAI_API_KEY_WRONG_HARNESS_MSG),
        "unexpected xai- error: {xai_err}"
    );
    assert!(auth_store.load_grok_build().expect("load").is_none());

    let placeholder_err = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    grok_build: Some(GrokBuildSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(PROXY_PLACEHOLDER_API_KEY.to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("must reject placeholder key");
    assert!(placeholder_err.contains("agy-companion-local"));

    // 2. Save toggles, default modes, default models, and Grok Build API key.
    let saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    codex: Some(AgentHarnessSettingsPatch {
                        enabled: Some(true),
                        default_mode: Some(AgentMode::Agent),
                        default_model: Some(Some("gpt-5.4".to_string())),
                        default_effort: Some(Some("high".to_string())),
                    }),
                    claude: Some(AgentHarnessSettingsPatch {
                        enabled: Some(true),
                        default_mode: Some(AgentMode::Plan),
                        ..Default::default()
                    }),
                    grok_build: Some(GrokBuildSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(secret.to_string())),
                        enabled: Some(true),
                        default_mode: Some(AgentMode::Agent),
                        default_model: Some(Some("grok-4.7".to_string())),
                        default_effort: None,
                    }),
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save agent providers");

    let serialized = serde_json::to_string(&saved).expect("serialize");
    assert!(!serialized.contains(secret), "leaked grok key in snapshot");
    assert!(saved.config.agent_providers.codex.enabled);
    assert_eq!(
        saved.config.agent_providers.codex.default_mode,
        AgentMode::Agent
    );
    assert_eq!(
        saved.config.agent_providers.codex.default_model.as_deref(),
        Some("gpt-5.4")
    );
    assert!(saved.config.agent_providers.claude.enabled);
    assert!(saved.config.agent_providers.grok_build.api_key_configured);
    assert_eq!(
        saved
            .config
            .agent_providers
            .grok_build
            .api_key_hint
            .as_deref(),
        Some("grok...3581")
    );

    let disk_cfg = fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(
        !disk_cfg.contains(secret) && !disk_cfg.contains("api_key"),
        "config.json must never store plaintext grok key"
    );
    let stored = auth_store
        .load_grok_build()
        .expect("load")
        .expect("persisted creds");
    assert_eq!(stored.api_key.expose(), secret);

    #[cfg(unix)]
    {
        let mode = fs::metadata(auth_store.grok_build_path())
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 3. Toggling enabled without api_key preserves stored key; null clears default_model.
    let preserved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    codex: Some(AgentHarnessSettingsPatch {
                        default_model: Some(None),
                        ..Default::default()
                    }),
                    grok_build: Some(GrokBuildSettingsPatch {
                        enabled: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("preserve key");
    assert_eq!(preserved.config.agent_providers.codex.default_model, None);
    assert!(!preserved.config.agent_providers.grok_build.harness.enabled);
    assert!(
        preserved
            .config
            .agent_providers
            .grok_build
            .api_key_configured
    );

    // 4. Clearing Grok Build key removes grok-build.json and clears redacted hint.
    let cleared = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    grok_build: Some(GrokBuildSettingsPatch {
                        api_key: Some(ApiKeyPatch::Clear),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("clear grok key");
    assert!(!cleared.config.agent_providers.grok_build.api_key_configured);
    assert_eq!(cleared.config.agent_providers.grok_build.api_key_hint, None);
    assert!(auth_store.load_grok_build().expect("load").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn test_agent_provider_and_setup_grok_build_runtime_use_isolated_env() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(tmp.path().join("usage"));
    cfg.save_secure(&cfg_path).expect("save config");

    let bin_dir = tmp.path().join("bin");
    let home_dir = tmp.path().join("home");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(&home_dir).expect("home dir");

    let codex_bin = write_exec_script(
        &bin_dir,
        "codex",
        r#"
if [ "$1" = "--version" ]; then
  echo "codex-cli 0.149.1"
  exit 0
fi
if [ "$1" = "login" ] && [ "$2" = "status" ]; then
  echo "Logged in using ChatGPT"
  exit 0
fi
exit 1
"#,
    );
    let claude_bin = write_exec_script(
        &bin_dir,
        "claude",
        r#"
if [ "$1" = "--version" ]; then
  echo "2.1.330 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"max","email":"dev@example.com"}'
  exit 0
fi
exit 1
"#,
    );
    let node_bin = write_exec_script(
        &bin_dir,
        "node",
        r#"
if [ "$1" = "--version" ]; then
  echo "v24.16.0"
  exit 0
fi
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

    let server = isolated_ui_server(&tmp, cfg_path);
    server
        .save_settings_snapshot(
            SaveSettingsArgs {
                agent_providers: Some(AgentProvidersSettingsPatch {
                    grok_build: Some(GrokBuildSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("grok_test_live_probe_9999".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save grok key");

    let codex_res = server
        .test_agent_provider_with_env(AgentProviderId::Codex, &env)
        .await
        .expect("codex probe");
    assert!(codex_res.ok);
    assert_eq!(codex_res.status.cli_version.as_deref(), Some("0.149.1"));
    assert_eq!(
        codex_res.status.auth_source.as_deref(),
        Some("chatgpt_oauth")
    );

    let claude_res = server
        .test_agent_provider_with_env(AgentProviderId::Claude, &env)
        .await
        .expect("claude probe");
    assert!(claude_res.ok);
    assert_eq!(claude_res.status.plan_hint.as_deref(), Some("max"));
    assert_eq!(
        claude_res.status.account_hint.as_deref(),
        Some("d***@example.com")
    );

    // Before runtime install, @cursor/sdk is missing.
    let pre_grok = server
        .test_agent_provider_with_env(AgentProviderId::GrokBuild, &env)
        .await
        .expect("pre setup grok probe");
    assert!(!pre_grok.ok);
    assert!(!pre_grok.status.runtime_ready);

    // One-click setup installs @cursor/sdk and preserves stored grok_build auth state.
    let setup = server
        .setup_grok_build_runtime_with_env(&env)
        .await
        .expect("setup grok build runtime");
    assert!(setup.ok);
    assert!(setup.status.runtime_ready);
    assert!(setup.status.authenticated);
    assert_eq!(setup.status.account_hint.as_deref(), Some("grok...9999"));

    // Now live Grok Build probe succeeds with stored key + installed SDK.
    let post_grok = server
        .test_agent_provider_with_env(AgentProviderId::GrokBuild, &env)
        .await
        .expect("post setup grok probe");
    assert!(post_grok.ok);
    assert!(post_grok.status.authenticated);
    assert!(post_grok.status.runtime_ready);
    assert_eq!(
        post_grok.status.account_hint.as_deref(),
        Some("d***@example.com")
    );

    // If npm exits 0 without actually installing @cursor/sdk, setup reports not-ready instead of ready.
    let empty_tmp = TempDir::new().expect("empty tmp");
    let empty_cfg = empty_tmp.path().join("config.json");
    let mut empty_cfg_val = config_with_port(free_closed_port().await);
    empty_cfg_val.usage_dir = Some(empty_tmp.path().join("usage"));
    empty_cfg_val
        .save_secure(&empty_cfg)
        .expect("save empty cfg");
    let noop_npm = write_exec_script(empty_tmp.path(), "npm-noop", "exit 0");
    let mut noop_env = env.clone();
    noop_env.npm_bin = Some(noop_npm);
    let empty_server = isolated_ui_server(&empty_tmp, empty_cfg);
    let noop_setup = empty_server
        .setup_grok_build_runtime_with_env(&noop_env)
        .await
        .expect("noop setup");
    assert!(!noop_setup.ok);
    assert!(!noop_setup.status.runtime_ready);
    assert!(!noop_setup.message.contains("runtime ready"));
}

#[test]
fn golden_agent_providers_wire_fixture_matches_rust_serialization() {
    const FIXTURE: &str = include_str!("../../../../ui/tests/fixtures/agent_providers.json");
    let raw: Value = serde_json::from_str(FIXTURE).expect("parse fixture");

    let parsed_cfg: RedactedAgentProvidersConfig =
        serde_json::from_value(raw["agent_providers"].clone()).expect("deserialize cfg");
    assert_eq!(
        serde_json::to_value(&parsed_cfg).expect("serialize cfg"),
        raw["agent_providers"]
    );

    let parsed_status: AgentProvidersStatus =
        serde_json::from_value(raw["agent_providers_status"].clone()).expect("deserialize status");
    assert_eq!(
        serde_json::to_value(&parsed_status).expect("serialize status"),
        raw["agent_providers_status"]
    );

    let parsed_test: TestAgentProviderPayload =
        serde_json::from_value(raw["test_payload"].clone()).expect("deserialize test payload");
    assert_eq!(
        serde_json::to_value(&parsed_test).expect("serialize test payload"),
        raw["test_payload"]
    );

    let parsed_setup: SetupGrokBuildRuntimePayload =
        serde_json::from_value(raw["setup_payload"].clone()).expect("deserialize setup payload");
    assert_eq!(
        serde_json::to_value(&parsed_setup).expect("serialize setup payload"),
        raw["setup_payload"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn login_agent_provider_runs_cli_and_rejects_grok_build() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let cfg = Config {
        usage_dir: Some(tmp.path().join("usage")),
        ..Config::default()
    };
    cfg.save_secure(&cfg_path).expect("save cfg");
    let server = isolated_ui_server(&tmp, cfg_path);

    let err = server
        .login_agent_provider_with_env(AgentProviderId::GrokBuild, &AgentRuntimeEnv::default())
        .await
        .expect_err("grok-build must fail");
    assert!(err.contains("API key"), "{err}");

    let marker = tmp.path().join("claude-authed");
    let claude_bin = write_exec_script(
        tmp.path(),
        "fake-claude-login",
        &format!(
            r#"if [ "$1" = "--version" ]; then echo "2.1.330"; exit 0; fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then touch "{}"; exit 0; fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -f "{}" ]; then echo '{{"loggedIn":true,"authMethod":"claudeai","subscriptionType":"pro"}}';
  else echo '{{"loggedIn":false,"authMethod":"none"}}'; fi
  exit 0
fi
exit 1"#,
            marker.display(),
            marker.display(),
        ),
    );
    let env = AgentRuntimeEnv {
        claude_bin: Some(claude_bin),
        home_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let payload = server
        .login_agent_provider_with_env(AgentProviderId::Claude, &env)
        .await
        .expect("login succeeds");
    assert!(payload.ok);
    assert!(payload.status.authenticated);
    assert!(payload.message.contains("Signed in"), "{}", payload.message);
}
