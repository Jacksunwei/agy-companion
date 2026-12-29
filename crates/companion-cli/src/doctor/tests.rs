use std::fs;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use companion_core::{
    ApiKey, AuthStore, Config, FileAuthStore, GEMINI_AUTH_FILENAME, HealthResponse,
    MAX_AUTH_FILE_BYTES, PROTOCOL_VERSION, auth_dir_for_config_path,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

use super::{
    CheckStatus, DoctorEnv, DoctorOptions, EnvKeyState, EnvUrlState, evaluate_health_response,
    format_doctor_human, format_doctor_json, run_doctor,
};

async fn spawn_mock_health_router(router: Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (port, handle)
}

fn healthy_router() -> Router {
    Router::new().route(
        "/health",
        get(|| async {
            axum::Json(HealthResponse {
                status: "ok".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                protocol_version: PROTOCOL_VERSION,
                role: None,
            })
        }),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_detects_version_skew_between_binary_and_health_response() {
    let router = Router::new().route(
        "/health",
        get(|| async {
            axum::Json(HealthResponse {
                status: "ok".to_string(),
                version: "9.9.9".to_string(),
                protocol_version: PROTOCOL_VERSION,
                role: None,
            })
        }),
    );
    let (port, handle) = spawn_mock_health_router(router).await;
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("config.json");
    Config::default()
        .save_secure(&cfg_path)
        .expect("save_secure");

    let report = run_doctor(
        DoctorOptions {
            config_override: Some(cfg_path),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("doctor report");
    handle.abort();

    assert!(report.version_skew);
    assert!(!report.protocol_skew);
    assert!(!report.ok);
    let version_check = report
        .checks
        .iter()
        .find(|c| c.name == "version_match")
        .expect("version_match check");
    assert_eq!(version_check.status, CheckStatus::Fail);
    assert!(version_check.message.contains("version skew"));
    assert!(version_check.message.contains(env!("CARGO_PKG_VERSION")));
    assert!(version_check.message.contains("9.9.9"));
}

#[test]
fn doctor_detects_protocol_skew_and_non_ok_status() {
    let protocol_skew = evaluate_health_response(
        &HealthResponse {
            status: "ok".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: 99,
            role: None,
        },
        env!("CARGO_PKG_VERSION"),
        PROTOCOL_VERSION,
    );
    assert!(protocol_skew.status_ok);
    assert!(!protocol_skew.version_skew);
    assert!(protocol_skew.protocol_skew);
    assert!(protocol_skew.version_message.contains("protocol skew"));
    assert!(protocol_skew.version_message.contains("99"));

    let degraded = evaluate_health_response(
        &HealthResponse {
            status: "degraded".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            role: None,
        },
        env!("CARGO_PKG_VERSION"),
        PROTOCOL_VERSION,
    );
    assert!(!degraded.status_ok);
    assert!(!degraded.version_skew);
    assert!(!degraded.protocol_skew);

    let healthy = evaluate_health_response(
        &HealthResponse {
            status: "ok".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            role: None,
        },
        env!("CARGO_PKG_VERSION"),
        PROTOCOL_VERSION,
    );
    assert!(healthy.status_ok);
    assert!(!healthy.version_skew);
    assert!(!healthy.protocol_skew);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_maps_probe_failure_to_failed_health_and_skipped_version_without_body_leak() {
    let temp = TempDir::new().expect("tempdir");
    let missing_cfg = temp.path().join("missing.json");

    let err500_router = Router::new().route(
        "/health",
        get(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "secret-body-should-not-echo",
            )
        }),
    );
    let (port, handle) = spawn_mock_health_router(err500_router).await;
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(missing_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("500 report");
    handle.abort();

    assert!(!rep.ok);
    assert!(!rep.proxy.reachable);
    assert!(rep.proxy.error.as_deref().unwrap_or("").contains("500"));
    assert!(!rep.version_skew);
    assert!(!rep.protocol_skew);

    let health_check = rep
        .checks
        .iter()
        .find(|c| c.name == "proxy_health")
        .expect("proxy_health check");
    assert_eq!(health_check.status, CheckStatus::Fail);
    assert!(health_check.critical);

    let version_check = rep
        .checks
        .iter()
        .find(|c| c.name == "version_match")
        .expect("version_match check");
    assert_eq!(version_check.status, CheckStatus::Skip);
    assert!(version_check.critical);

    let json = format_doctor_json(&rep).expect("json");
    assert!(json.contains("500"));
    assert!(!json.contains("secret-body-should-not-echo"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_config_permissions_0600_0400_0644_missing_symlink_and_dir() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Missing config -> non-fatal pass/info, overall ok because proxy is healthy
    let missing = temp.path().join("does-not-exist.json");
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(missing),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("missing report");
    assert!(rep.ok, "missing config should not fail doctor");

    // 2. Valid 0600 regular file -> Pass
    let cfg_0600 = temp.path().join("cfg_0600.json");
    Config::default().save_secure(&cfg_0600).expect("save");
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(cfg_0600.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("0600 report");
    assert!(rep.ok);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // 3. Valid 0400 regular file -> Pass
        let cfg_0400 = temp.path().join("cfg_0400.json");
        Config::default().save_secure(&cfg_0400).expect("save");
        fs::set_permissions(&cfg_0400, fs::Permissions::from_mode(0o400)).expect("chmod 0400");
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg_0400),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("0400 report");
        assert!(rep.ok);

        // 4. Insecure modes 0644, 0640, 0604 -> Fail with octal mode & chmod 600 remediation
        for mode in [0o644u32, 0o640, 0o604] {
            let p = temp.path().join(format!("cfg_{mode:o}.json"));
            Config::default().save_secure(&p).expect("save");
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).expect("chmod");
            let rep = run_doctor(
                DoctorOptions {
                    config_override: Some(p),
                    port_override: Some(port),
                    ..DoctorOptions::default()
                },
                DoctorEnv::from_raw_values(None, None),
            )
            .await
            .expect("insecure mode report");
            assert!(!rep.ok, "mode {mode:04o} must fail doctor");
            let perm_check = rep
                .checks
                .iter()
                .find(|c| c.name == "config_permissions")
                .expect("config_permissions check");
            assert_eq!(perm_check.status, CheckStatus::Fail);
            assert!(perm_check.message.contains(&format!("{mode:04o}")));
            assert!(perm_check.message.contains("chmod 600"));
        }

        // 5. Symlink pointing to a 0600 regular file -> Fail
        let link_path = temp.path().join("cfg_symlink.json");
        std::os::unix::fs::symlink(&cfg_0600, &link_path).expect("symlink");
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(link_path),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("symlink report");
        assert!(!rep.ok, "symlink config must fail doctor");
        let perm_check = rep
            .checks
            .iter()
            .find(|c| c.name == "config_permissions")
            .expect("config_permissions check");
        assert_eq!(perm_check.status, CheckStatus::Fail);
        assert!(perm_check.message.to_lowercase().contains("symlink"));

        // 5b. Dangling symlink -> Fail (must not be treated as missing)
        let dangling_link = temp.path().join("cfg_dangling.json");
        std::os::unix::fs::symlink(temp.path().join("nonexistent_target.json"), &dangling_link)
            .expect("dangling symlink");
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(dangling_link),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("dangling symlink report");
        assert!(!rep.ok, "dangling symlink must fail doctor");

        // 5c. Special mode bit (sticky 01600) -> Fail
        let sticky_path = temp.path().join("cfg_sticky.json");
        Config::default().save_secure(&sticky_path).expect("save");
        fs::set_permissions(&sticky_path, fs::Permissions::from_mode(0o1600)).expect("chmod 1600");
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(sticky_path),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("sticky mode report");
        assert!(!rep.ok, "sticky bit 01600 must fail doctor");
    }

    // 6. Directory at config path -> Fail before reading
    let dir_path = temp.path().join("cfg_dir");
    fs::create_dir(&dir_path).expect("mkdir");
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(dir_path),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("dir report");
    assert!(!rep.ok);

    // 7. Oversized > 1 MiB file -> Fail before reading
    let big_path = temp.path().join("cfg_big.json");
    fs::write(&big_path, vec![b' '; (1024 * 1024) + 16]).expect("write big");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&big_path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(big_path),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("oversized file report");
    assert!(!rep.ok);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_fails_on_invalid_config_json_and_ssrf_host_without_leaking_secret() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // Corrupt JSON containing a secret
    let corrupt = temp.path().join("corrupt.json");
    fs::write(
        &corrupt,
        r#"{"gemini":{"api_key":"AIzaSyDoctorCorruptSecret999"}, invalid"#,
    )
    .expect("write corrupt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&corrupt, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(corrupt),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("corrupt report");
    assert!(!rep.ok);
    assert!(rep.proxy.reachable, "remaining checks must still run");
    let json = format_doctor_json(&rep).expect("json");
    let human = format_doctor_human(&rep);
    assert!(!json.contains("AIzaSyDoctorCorruptSecret999"));
    assert!(!human.contains("AIzaSyDoctorCorruptSecret999"));

    // Non-loopback host + remote http:// upstream
    let ssrf = temp.path().join("ssrf.json");
    fs::write(
        &ssrf,
        r#"{"schema_version":1,"proxy":{"host":"0.0.0.0","port":4141},"providers":{"gemini":{"base_url":"http://evil.com","api_key":"AIzaSyDoctorSsrfSecret888","default_model":"gemini-4-hydrogen","timeout_secs":900}}}"#,
    )
    .expect("write ssrf");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ssrf, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(ssrf),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("ssrf report");
    assert!(!rep.ok);
    let json = format_doctor_json(&rep).expect("json");
    let human = format_doctor_human(&rep);
    assert!(!json.contains("AIzaSyDoctorSsrfSecret888"));
    assert!(!human.contains("AIzaSyDoctorSsrfSecret888"));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_redacts_gemini_api_key_and_sanitizes_base_url_env() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");
    let cfg = temp.path().join("config.json");
    Config::default().save_secure(&cfg).expect("save");

    // 1. Secret in GEMINI_API_KEY + query key in GOOGLE_GEMINI_BASE_URL
    // Use non-numeric suffixes (total length != 39 chars) so OS ephemeral ports never collide.
    let env = DoctorEnv::from_raw_values(
        Some("AIzaSyEnvSecretNeverPrintAlpha"),
        Some(&format!("http://127.0.0.1:{port}?key=AIzaSyUrlSecretBeta")),
    );
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        env,
    )
    .await
    .expect("env report");
    assert!(rep.ok);
    assert!(rep.env.gemini_api_key_set);
    assert!(rep.env.google_gemini_base_url_set);
    assert!(rep.env.google_gemini_base_url_matches_proxy);

    let json = format_doctor_json(&rep).expect("json");
    let human = format_doctor_human(&rep);
    for forbidden in [
        "AIzaSyEnvSecretNeverPrintAlpha",
        "AIza",
        "NeverPrintAlpha",
        "AIzaSyUrlSecretBeta",
        "SecretBeta",
        "?key=",
    ] {
        assert!(!json.contains(forbidden), "JSON leaked '{forbidden}'");
        assert!(!human.contains(forbidden), "Human leaked '{forbidden}'");
    }

    // 2. Whitespace-only GEMINI_API_KEY -> treated as unset
    let blank_env = DoctorEnv::from_raw_values(
        Some("   \t\n  "),
        Some("https://user:supersecretpass@example.com/v1beta#frag"),
    );
    let rep2 = run_doctor(
        DoctorOptions {
            config_override: Some(cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        blank_env,
    )
    .await
    .expect("blank env report");
    assert!(rep2.ok, "advisory env warnings must not fail doctor");
    assert!(!rep2.env.gemini_api_key_set);
    assert!(rep2.env.google_gemini_base_url_set);
    assert!(!rep2.env.google_gemini_base_url_matches_proxy);
    let json2 = format_doctor_json(&rep2).expect("json2");
    let human2 = format_doctor_human(&rep2);
    for forbidden in ["user:", "supersecretpass", "#frag"] {
        assert!(!json2.contains(forbidden), "JSON2 leaked '{forbidden}'");
        assert!(!human2.contains(forbidden), "Human2 leaked '{forbidden}'");
    }

    // 3. Invalid UTF-8 env states -> advisory warning, never fatal
    let non_utf8_env = DoctorEnv {
        gemini_api_key: EnvKeyState::SetInvalidUtf8,
        google_gemini_base_url: EnvUrlState::SetInvalidUtf8,
        ..DoctorEnv::default()
    };
    let rep3 = run_doctor(
        DoctorOptions {
            config_override: Some(cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        non_utf8_env,
    )
    .await
    .expect("non-utf8 env report");
    assert!(rep3.ok);
    assert!(rep3.env.gemini_api_key_set);
    assert!(rep3.env.google_gemini_base_url_set);

    handle.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_rejects_trailing_slash_and_dot_suffix_symlinks() {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    let real_file = temp.path().join("real_0600.json");
    Config::default().save_secure(&real_file).expect("save");
    let real_dir = temp.path().join("real_dir");
    fs::create_dir(&real_dir).expect("mkdir");

    let dangling_link = temp.path().join("dangling_symlink.json");
    symlink(temp.path().join("nonexistent_target.json"), &dangling_link).expect("dangling symlink");

    let file_link = temp.path().join("file_symlink.json");
    symlink(&real_file, &file_link).expect("file symlink");

    let dir_link = temp.path().join("dir_symlink");
    symlink(&real_dir, &dir_link).expect("dir symlink");

    let cases = [
        (
            "dangling/",
            PathBuf::from(format!("{}/", dangling_link.display())),
        ),
        (
            "dangling//",
            PathBuf::from(format!("{}//", dangling_link.display())),
        ),
        (
            "dangling/.",
            PathBuf::from(format!("{}/.", dangling_link.display())),
        ),
        (
            "sym_file/",
            PathBuf::from(format!("{}/", file_link.display())),
        ),
        (
            "sym_file/.",
            PathBuf::from(format!("{}/.", file_link.display())),
        ),
        (
            "sym_dir/",
            PathBuf::from(format!("{}/", dir_link.display())),
        ),
        (
            "sym_dir/.",
            PathBuf::from(format!("{}/.", dir_link.display())),
        ),
    ];

    for (label, path) in cases {
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(path),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("doctor report");

        assert!(!rep.ok, "doctor must reject {label}");
        let perm_check = rep
            .checks
            .iter()
            .find(|c| c.name == "config_permissions")
            .expect("config_permissions check");
        assert_eq!(
            perm_check.status,
            CheckStatus::Fail,
            "{label}: expected config_permissions fail, got {:?}",
            perm_check
        );
        assert!(
            perm_check.message.to_lowercase().contains("symlink"),
            "{label}: expected symlink rejection message, got '{}'",
            perm_check.message
        );

        let cfg_check = rep
            .checks
            .iter()
            .find(|c| c.name == "config")
            .expect("config check");
        assert_eq!(
            cfg_check.status,
            CheckStatus::Fail,
            "{label}: expected config fail, got {:?}",
            cfg_check
        );
        assert!(
            cfg_check.message.to_lowercase().contains("symlink"),
            "{label}: expected symlink message in config check, got '{}'",
            cfg_check.message
        );

        let json = format_doctor_json(&rep).expect("format json");
        assert!(
            json.contains("\"ok\": false"),
            "{label}: json missing ok:false"
        );
        let human = format_doctor_human(&rep);
        assert!(
            human.contains("Result: FAILED"),
            "{label}: human missing FAILED"
        );
        assert!(
            human.to_lowercase().contains("symlink"),
            "{label}: human missing symlink"
        );
    }

    // Edge case: regular 0600 file with trailing slash still fails safely on load (ENOTDIR).
    let regular_trailing_slash = PathBuf::from(format!("{}/", real_file.display()));
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(regular_trailing_slash),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .expect("regular trailing slash report");
    assert!(
        !rep.ok,
        "regular config file with trailing slash must fail safely"
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_fails_on_non_header_safe_api_key_in_auth_store() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    for (label, bad_key) in [
        ("internal space", "AIzaSy Space In Key 1234"),
        ("nbsp", "AIzaSy\u{00A0}NbspKey1234"),
        ("emoji", "AIzaSy\u{1F511}EmojiKey1234"),
    ] {
        let case_dir = temp.path().join(label.replace(' ', "_"));
        fs::create_dir_all(&case_dir).expect("mkdir case");
        let cfg_path = case_dir.join("config.json");
        Config::default()
            .save_secure(&cfg_path)
            .expect("save config");

        let auth_dir = auth_dir_for_config_path(&cfg_path).expect("auth dir");
        fs::create_dir_all(&auth_dir).expect("mkdir auth");
        let auth_file = auth_dir.join(GEMINI_AUTH_FILENAME);
        fs::write(
            &auth_file,
            serde_json::json!({
                "schema_version": 1,
                "api_key": bad_key
            })
            .to_string(),
        )
        .expect("write bad auth");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
            fs::set_permissions(&auth_file, fs::Permissions::from_mode(0o600)).expect("chmod");
        }

        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg_path),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .expect("doctor report");
        assert!(
            !rep.ok,
            "{label}: doctor must fail on non-header-safe api_key in auth/gemini.json"
        );

        let auth_check = rep
            .checks
            .iter()
            .find(|c| c.name == "auth_gemini")
            .expect("auth_gemini check");
        assert_eq!(
            auth_check.status,
            CheckStatus::Fail,
            "{label}: auth_gemini check must fail, got {auth_check:?}"
        );

        let json = format_doctor_json(&rep).expect("format json");
        let human = format_doctor_human(&rep);
        assert!(!json.contains("AIzaSy"), "{label}: JSON leaked secret");
        assert!(!human.contains("AIzaSy"), "{label}: human leaked secret");
    }

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_quarantines_placeholder_gemini_api_key_in_env_and_auth_store() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Placeholder in env (exact & padded) with no auth key -> WARN, gemini_api_key_set == false.
    let cfg_empty = temp.path().join("empty").join("config.json");
    Config::default().save_secure(&cfg_empty).expect("save");
    for raw_env in [
        companion_core::PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
    ] {
        let env = DoctorEnv::from_raw_values(Some(raw_env), None);
        assert_eq!(env.gemini_api_key, EnvKeyState::Placeholder);
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg_empty.clone()),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            env,
        )
        .await
        .expect("doctor report");
        assert!(rep.ok, "advisory placeholder warning must not fail doctor");
        assert!(!rep.env.gemini_api_key_set);
        let check = rep
            .checks
            .iter()
            .find(|c| c.name == "env_gemini_api_key")
            .expect("env_gemini_api_key check");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.message.contains("local proxy placeholder"));
    }

    // 2. Placeholder in BOTH env and legacy config.json -> ignored, still WARN, not PASS.
    let legacy_dir = temp.path().join("legacy");
    fs::create_dir_all(&legacy_dir).expect("mkdir legacy");
    let cfg_legacy = legacy_dir.join("config.json");
    fs::write(
        &cfg_legacy,
        serde_json::json!({
            "schema_version": 1,
            "providers": {
                "gemini": {
                    "api_key": companion_core::PROXY_PLACEHOLDER_API_KEY
                }
            }
        })
        .to_string(),
    )
    .expect("write legacy placeholder");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cfg_legacy, fs::Permissions::from_mode(0o600)).expect("chmod legacy");
    }
    let rep_legacy = run_doctor(
        DoctorOptions {
            config_override: Some(cfg_legacy),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(Some(companion_core::PROXY_PLACEHOLDER_API_KEY), None),
    )
    .await
    .expect("doctor legacy report");
    assert!(rep_legacy.ok);
    assert!(!rep_legacy.env.gemini_api_key_set);
    let check_legacy = rep_legacy
        .checks
        .iter()
        .find(|c| c.name == "env_gemini_api_key")
        .expect("env_gemini_api_key check");
    assert_eq!(check_legacy.status, CheckStatus::Warn);

    // 2b. Placeholder in auth/gemini.json -> quarantined to None -> WARN (never false-passes!).
    let ph_auth_dir = temp.path().join("ph_auth");
    let cfg_ph_auth = ph_auth_dir.join("config.json");
    Config::default().save_secure(&cfg_ph_auth).expect("save");
    let auth_dir = auth_dir_for_config_path(&cfg_ph_auth).expect("auth_dir");
    fs::create_dir_all(&auth_dir).expect("mkdir auth");
    let ph_auth_file = auth_dir.join(GEMINI_AUTH_FILENAME);
    fs::write(
        &ph_auth_file,
        serde_json::json!({
            "schema_version": 1,
            "api_key": companion_core::PROXY_PLACEHOLDER_API_KEY
        })
        .to_string(),
    )
    .expect("write ph auth");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o700)).expect("chmod");
        fs::set_permissions(&ph_auth_file, fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let rep_ph_auth = run_doctor(
        DoctorOptions {
            config_override: Some(cfg_ph_auth),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(Some(companion_core::PROXY_PLACEHOLDER_API_KEY), None),
    )
    .await
    .expect("doctor ph auth report");
    assert!(rep_ph_auth.ok);
    let check_ph_auth = rep_ph_auth
        .checks
        .iter()
        .find(|c| c.name == "env_gemini_api_key")
        .expect("env_gemini_api_key check");
    assert_eq!(check_ph_auth.status, CheckStatus::Warn);

    // 3. Placeholder in env with a REAL saved key in auth/gemini.json -> PASS, gemini_api_key_set == false, zero AIza leak.
    let real_dir = temp.path().join("real");
    let cfg_real = real_dir.join("config.json");
    Config::default().save_secure(&cfg_real).expect("save real");
    FileAuthStore::for_config_path(&cfg_real)
        .expect("store")
        .save_gemini(&companion_core::GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyRealSavedKey1234").expect("valid key"),
        ))
        .expect("save real auth");
    let rep_real = run_doctor(
        DoctorOptions {
            config_override: Some(cfg_real),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(Some(companion_core::PROXY_PLACEHOLDER_API_KEY), None),
    )
    .await
    .expect("doctor real report");
    assert!(rep_real.ok);
    assert!(!rep_real.env.gemini_api_key_set);
    let check_real = rep_real
        .checks
        .iter()
        .find(|c| c.name == "env_gemini_api_key")
        .expect("env_gemini_api_key check");
    assert_eq!(check_real.status, CheckStatus::Pass);
    assert!(check_real.message.contains("local proxy placeholder"));
    assert!(check_real.message.contains("auth/gemini.json"));
    let json = format_doctor_json(&rep_real).expect("json");
    let human = format_doctor_human(&rep_real);
    assert!(!json.contains("AIza"));
    assert!(!human.contains("AIza"));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_auth_dir_and_gemini_auth_permissions_symlink_size_and_corrupt() {
    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Oversized (> 64 KiB) auth/gemini.json fails auth_permissions & auth_gemini
    let big_dir = temp.path().join("big");
    let big_cfg = big_dir.join("config.json");
    Config::default().save_secure(&big_cfg).unwrap();
    let big_auth_dir = auth_dir_for_config_path(&big_cfg).unwrap();
    fs::create_dir_all(&big_auth_dir).unwrap();
    let big_auth_file = big_auth_dir.join(GEMINI_AUTH_FILENAME);
    fs::write(
        &big_auth_file,
        vec![b' '; (MAX_AUTH_FILE_BYTES as usize) + 1],
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&big_auth_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&big_auth_file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let rep_big = run_doctor(
        DoctorOptions {
            config_override: Some(big_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(!rep_big.ok);
    assert_eq!(
        rep_big
            .checks
            .iter()
            .find(|c| c.name == "auth_gemini")
            .unwrap()
            .status,
        CheckStatus::Fail
    );

    // 2. Corrupt JSON in auth/gemini.json fails auth_gemini with zero secret leak
    let corrupt_dir = temp.path().join("corrupt");
    let corrupt_cfg = corrupt_dir.join("config.json");
    Config::default().save_secure(&corrupt_cfg).unwrap();
    let corrupt_auth_dir = auth_dir_for_config_path(&corrupt_cfg).unwrap();
    fs::create_dir_all(&corrupt_auth_dir).unwrap();
    let corrupt_auth_file = corrupt_auth_dir.join(GEMINI_AUTH_FILENAME);
    fs::write(
        &corrupt_auth_file,
        r#"{"schema_version":1,"api_key":"AIzaSyNeverLeakDoc01", broken"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&corrupt_auth_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&corrupt_auth_file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let rep_corrupt = run_doctor(
        DoctorOptions {
            config_override: Some(corrupt_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(!rep_corrupt.ok);
    assert_eq!(
        rep_corrupt
            .checks
            .iter()
            .find(|c| c.name == "auth_gemini")
            .unwrap()
            .status,
        CheckStatus::Fail
    );
    assert!(
        !format_doctor_json(&rep_corrupt)
            .unwrap()
            .contains("NeverLeakDoc01")
    );
    assert!(!format_doctor_human(&rep_corrupt).contains("NeverLeakDoc01"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        // 3. Open permissions on auth/ (0755) and auth/gemini.json (0644) fail auth_permissions
        let perm_dir = temp.path().join("perms");
        let perm_cfg = perm_dir.join("config.json");
        Config::default().save_secure(&perm_cfg).unwrap();
        let store = FileAuthStore::for_config_path(&perm_cfg).unwrap();
        store
            .save_gemini(&companion_core::GeminiCredentials::new(
                ApiKey::parse_strict("AIzaSyPermCheckKey01").unwrap(),
            ))
            .unwrap();

        fs::set_permissions(store.auth_dir().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        let rep_dir_perm = run_doctor(
            DoctorOptions {
                config_override: Some(perm_cfg.clone()),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_dir_perm.ok);
        let dir_check = rep_dir_perm
            .checks
            .iter()
            .find(|c| c.name == "auth_permissions")
            .unwrap();
        assert_eq!(dir_check.status, CheckStatus::Fail);
        assert!(dir_check.message.contains("chmod 700"));

        fs::set_permissions(store.auth_dir().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(store.gemini_path(), fs::Permissions::from_mode(0o644)).unwrap();
        let rep_file_perm = run_doctor(
            DoctorOptions {
                config_override: Some(perm_cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_file_perm.ok);
        let file_check = rep_file_perm
            .checks
            .iter()
            .find(|c| c.name == "auth_permissions")
            .unwrap();
        assert_eq!(file_check.status, CheckStatus::Fail);
        assert!(file_check.message.contains("chmod 600"));

        // 4. Symlinked auth/ dir and symlinked auth/gemini.json fail closed
        let victim_dir = temp.path().join("victim_auth");
        fs::create_dir_all(&victim_dir).unwrap();
        let victim_file = victim_dir.join(GEMINI_AUTH_FILENAME);
        fs::write(
            &victim_file,
            r#"{"schema_version":1,"api_key":"AIzaSyVictimDocKey01"}"#,
        )
        .unwrap();

        for case in ["sym_dir", "sym_file", "dangling_file"] {
            let root = temp.path().join(case);
            let cfg = root.join("config.json");
            Config::default().save_secure(&cfg).unwrap();
            let adir = auth_dir_for_config_path(&cfg).unwrap();
            match case {
                "sym_dir" => symlink(&victim_dir, &adir).unwrap(),
                "sym_file" => {
                    fs::create_dir_all(&adir).unwrap();
                    fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
                    symlink(&victim_file, adir.join(GEMINI_AUTH_FILENAME)).unwrap();
                }
                _ => {
                    fs::create_dir_all(&adir).unwrap();
                    fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
                    symlink(
                        temp.path().join("nonexistent"),
                        adir.join(GEMINI_AUTH_FILENAME),
                    )
                    .unwrap();
                }
            }
            let rep = run_doctor(
                DoctorOptions {
                    config_override: Some(cfg),
                    port_override: Some(port),
                    ..DoctorOptions::default()
                },
                DoctorEnv::from_raw_values(None, None),
            )
            .await
            .unwrap();
            assert!(!rep.ok, "{case}: doctor must fail");
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_permissions")
                    .unwrap()
                    .status,
                CheckStatus::Fail,
                "{case}: auth_permissions must fail"
            );
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_gemini")
                    .unwrap()
                    .status,
                CheckStatus::Fail,
                "{case}: auth_gemini must fail"
            );
        }
    }

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_codex_auth_valid_expired_multi_provider_corrupt_oversized_and_unix_guards() {
    use super::current_utc_epoch_ms;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CODEX_AUTH_FILENAME, CodexAuthMode, CodexCredentials,
        GeminiCredentials, SecretString,
    };

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    let make_codex = |expires_at_ms: u64| CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("eyJhbGciOiJSUzI1NiJ9.doctor_codex_access_secret.sig"),
        refresh_token: SecretString::new("rt_doctor_codex_refresh_secret"),
        id_token: Some(SecretString::new(
            "eyJhbGciOiJSUzI1NiJ9.doctor_codex_id_secret.sig",
        )),
        account_id: "acct_doctor_99887766wxyz".to_string(),
        expires_at_ms,
        quota_binding: None,
        plan_type: Some("pro".to_string()),
        email_hint: Some("j***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
    };

    // 1. Codex-only valid auth -> ok == true, auth_codex == Pass, provider_auth == Pass,
    //    env_gemini_api_key == Info, zero raw token/account_id leak.
    let codex_only_cfg = temp.path().join("codex_only").join("config.json");
    Config::default().save_secure(&codex_only_cfg).unwrap();
    let store = FileAuthStore::for_config_path(&codex_only_cfg).unwrap();
    store
        .save_codex(&make_codex(current_utc_epoch_ms() + 3_600_000))
        .unwrap();
    let rep_codex = run_doctor(
        DoctorOptions {
            config_override: Some(codex_only_cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_codex.ok);
    assert_eq!(
        rep_codex
            .checks
            .iter()
            .find(|c| c.name == "auth_codex")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        rep_codex
            .checks
            .iter()
            .find(|c| c.name == "provider_auth")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        rep_codex
            .checks
            .iter()
            .find(|c| c.name == "env_gemini_api_key")
            .unwrap()
            .status,
        CheckStatus::Info
    );
    let json = format_doctor_json(&rep_codex).unwrap();
    let human = format_doctor_human(&rep_codex);
    for forbidden in [
        "doctor_codex_access_secret",
        "rt_doctor_codex_refresh_secret",
        "doctor_codex_id_secret",
        "acct_doctor_99887766wxyz",
    ] {
        assert!(
            !json.contains(forbidden),
            "doctor JSON leaked '{forbidden}'"
        );
        assert!(
            !human.contains(forbidden),
            "doctor human output leaked '{forbidden}'"
        );
    }

    // 2. Both Gemini and Codex configured -> Pass on auth_gemini, auth_codex, provider_auth.
    store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyDocBothKey0001").unwrap(),
        ))
        .unwrap();
    let rep_both = run_doctor(
        DoctorOptions {
            config_override: Some(codex_only_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_both.ok);
    assert_eq!(
        rep_both
            .checks
            .iter()
            .find(|c| c.name == "auth_gemini")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    assert_eq!(
        rep_both
            .checks
            .iter()
            .find(|c| c.name == "auth_codex")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    let both_pa = rep_both
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .unwrap();
    assert_eq!(both_pa.status, CheckStatus::Pass);
    assert!(both_pa.message.contains("Gemini") && both_pa.message.contains("OpenAI Codex"));

    // 3. Expired Codex credentials (no Gemini) -> ok == true, auth_codex == Warn, provider_auth == Warn.
    let expired_cfg = temp.path().join("expired").join("config.json");
    Config::default().save_secure(&expired_cfg).unwrap();
    FileAuthStore::for_config_path(&expired_cfg)
        .unwrap()
        .save_codex(&make_codex(1_000))
        .unwrap();
    let rep_exp = run_doctor(
        DoctorOptions {
            config_override: Some(expired_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_exp.ok);
    assert_eq!(
        rep_exp
            .checks
            .iter()
            .find(|c| c.name == "auth_codex")
            .unwrap()
            .status,
        CheckStatus::Warn
    );
    assert_eq!(
        rep_exp
            .checks
            .iter()
            .find(|c| c.name == "provider_auth")
            .unwrap()
            .status,
        CheckStatus::Warn
    );

    // 4. Corrupt and oversized auth/codex.json -> ok == false, auth_codex == Fail, zero secret leak.
    for (case, bytes) in [
        (
            "corrupt",
            br#"{"schema_version":1,"access_token":"tok_never_leak_doc", broken"#.to_vec(),
        ),
        ("oversized", vec![b' '; (MAX_AUTH_FILE_BYTES as usize) + 1]),
    ] {
        let cfg = temp
            .path()
            .join(format!("codex_{case}"))
            .join("config.json");
        Config::default().save_secure(&cfg).unwrap();
        let adir = auth_dir_for_config_path(&cfg).unwrap();
        fs::create_dir_all(&adir).unwrap();
        let cfile = adir.join(CODEX_AUTH_FILENAME);
        fs::write(&cfile, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&cfile, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep.ok, "{case}: doctor must fail");
        assert_eq!(
            rep.checks
                .iter()
                .find(|c| c.name == "auth_codex")
                .unwrap()
                .status,
            CheckStatus::Fail,
            "{case}: auth_codex must fail"
        );
        assert!(
            !format_doctor_json(&rep)
                .unwrap()
                .contains("tok_never_leak_doc")
        );
    }

    // 5. Unix 0644 permissions + symlink + dangling symlink on auth/codex.json
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let perm_cfg = temp.path().join("codex_0644").join("config.json");
        Config::default().save_secure(&perm_cfg).unwrap();
        let perm_store = FileAuthStore::for_config_path(&perm_cfg).unwrap();
        perm_store
            .save_codex(&make_codex(current_utc_epoch_ms() + 3_600_000))
            .unwrap();
        fs::set_permissions(perm_store.codex_path(), fs::Permissions::from_mode(0o644)).unwrap();
        let rep_perm = run_doctor(
            DoctorOptions {
                config_override: Some(perm_cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_perm.ok);
        let perm_chk = rep_perm
            .checks
            .iter()
            .find(|c| c.name == "auth_permissions")
            .unwrap();
        assert_eq!(perm_chk.status, CheckStatus::Fail);
        assert!(perm_chk.message.contains("chmod 600"));

        let victim = temp.path().join("codex_victim.json");
        fs::write(&victim, "keep-victim").unwrap();
        for (case, target) in [
            ("sym_codex", victim.clone()),
            ("dangling_codex", temp.path().join("does-not-exist")),
        ] {
            let cfg = temp.path().join(case).join("config.json");
            Config::default().save_secure(&cfg).unwrap();
            let adir = auth_dir_for_config_path(&cfg).unwrap();
            fs::create_dir_all(&adir).unwrap();
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            symlink(&target, adir.join(CODEX_AUTH_FILENAME)).unwrap();
            let rep = run_doctor(
                DoctorOptions {
                    config_override: Some(cfg),
                    port_override: Some(port),
                    ..DoctorOptions::default()
                },
                DoctorEnv::from_raw_values(None, None),
            )
            .await
            .unwrap();
            assert!(!rep.ok, "{case}: doctor must fail");
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_permissions")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_codex")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-victim");
    }

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_ollama_auth_valid_multi_provider_corrupt_oversized_and_unix_guards() {
    use super::current_utc_epoch_ms;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, GeminiCredentials,
        OLLAMA_AUTH_FILENAME, OllamaCredentials, SecretString,
    };

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Ollama-only valid auth -> ok == true, auth_ollama == Pass, provider_auth == Pass,
    //    env_gemini_api_key == Info, zero raw key leak.
    let ollama_cfg = temp.path().join("ollama_only").join("config.json");
    Config::default().save_secure(&ollama_cfg).unwrap();
    let store = FileAuthStore::for_config_path(&ollama_cfg).unwrap();
    store
        .save_ollama(&OllamaCredentials::new(SecretString::new(
            "ollama_doctor_secret_key_123",
        )))
        .unwrap();
    let rep_ollama = run_doctor(
        DoctorOptions {
            config_override: Some(ollama_cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_ollama.ok);
    assert_eq!(
        rep_ollama
            .checks
            .iter()
            .find(|c| c.name == "auth_ollama")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    let pa_ollama = rep_ollama
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .unwrap();
    assert_eq!(pa_ollama.status, CheckStatus::Pass);
    assert!(pa_ollama.message.contains("Ollama"));
    assert_eq!(
        rep_ollama
            .checks
            .iter()
            .find(|c| c.name == "env_gemini_api_key")
            .unwrap()
            .status,
        CheckStatus::Info
    );
    let json = format_doctor_json(&rep_ollama).unwrap();
    let human = format_doctor_human(&rep_ollama);
    assert!(!json.contains("ollama_doctor_secret_key_123"));
    assert!(!human.contains("ollama_doctor_secret_key_123"));

    // 2. All 3 providers (Gemini + Codex + Ollama) -> provider_auth lists all 3.
    store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyDocAllThreeKey11").unwrap(),
        ))
        .unwrap();
    store
        .save_codex(&CodexCredentials {
            schema_version: AUTH_SCHEMA_VERSION,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("codex_tok_3"),
            refresh_token: SecretString::new("codex_ref_3"),
            id_token: None,
            account_id: "acct_doc_3".to_string(),
            expires_at_ms: current_utc_epoch_ms() + 3_600_000,
            quota_binding: None,
            plan_type: Some("pro".to_string()),
            email_hint: None,
            last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        })
        .unwrap();
    let rep_all = run_doctor(
        DoctorOptions {
            config_override: Some(ollama_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_all.ok);
    let pa_all = rep_all
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .unwrap();
    assert_eq!(pa_all.status, CheckStatus::Pass);
    assert!(
        pa_all.message.contains("Gemini")
            && pa_all.message.contains("OpenAI Codex")
            && pa_all.message.contains("Ollama")
    );

    // 3. Corrupt and oversized auth/ollama.json -> ok == false, auth_ollama == Fail, zero secret leak.
    for (case, bytes) in [
        (
            "corrupt",
            br#"{"schema_version":1,"api_key":"ollama_never_leak_doc", broken"#.to_vec(),
        ),
        ("oversized", vec![b' '; (MAX_AUTH_FILE_BYTES as usize) + 1]),
    ] {
        let cfg = temp
            .path()
            .join(format!("ollama_{case}"))
            .join("config.json");
        Config::default().save_secure(&cfg).unwrap();
        let adir = auth_dir_for_config_path(&cfg).unwrap();
        fs::create_dir_all(&adir).unwrap();
        let ofile = adir.join(OLLAMA_AUTH_FILENAME);
        fs::write(&ofile, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&ofile, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep.ok, "{case}: doctor must fail");
        assert_eq!(
            rep.checks
                .iter()
                .find(|c| c.name == "auth_ollama")
                .unwrap()
                .status,
            CheckStatus::Fail
        );
        assert!(
            !format_doctor_json(&rep)
                .unwrap()
                .contains("ollama_never_leak_doc")
        );
    }

    // 4. Unix 0644 permissions + symlink + dangling symlink on auth/ollama.json.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let perm_cfg = temp.path().join("ollama_0644").join("config.json");
        Config::default().save_secure(&perm_cfg).unwrap();
        let perm_store = FileAuthStore::for_config_path(&perm_cfg).unwrap();
        perm_store
            .save_ollama(&OllamaCredentials::new(SecretString::new(
                "ollama_perm_key_0644",
            )))
            .unwrap();
        fs::set_permissions(perm_store.ollama_path(), fs::Permissions::from_mode(0o644)).unwrap();
        let rep_perm = run_doctor(
            DoctorOptions {
                config_override: Some(perm_cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_perm.ok);
        let perm_chk = rep_perm
            .checks
            .iter()
            .find(|c| c.name == "auth_permissions")
            .unwrap();
        assert_eq!(perm_chk.status, CheckStatus::Fail);
        assert!(perm_chk.message.contains("chmod 600"));

        let victim = temp.path().join("ollama_victim.json");
        fs::write(&victim, "keep-ollama-victim").unwrap();
        for (case, target) in [
            ("sym_ollama", victim.clone()),
            ("dangling_ollama", temp.path().join("does-not-exist")),
        ] {
            let cfg = temp.path().join(case).join("config.json");
            Config::default().save_secure(&cfg).unwrap();
            let adir = auth_dir_for_config_path(&cfg).unwrap();
            fs::create_dir_all(&adir).unwrap();
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            symlink(&target, adir.join(OLLAMA_AUTH_FILENAME)).unwrap();
            let rep = run_doctor(
                DoctorOptions {
                    config_override: Some(cfg),
                    port_override: Some(port),
                    ..DoctorOptions::default()
                },
                DoctorEnv::from_raw_values(None, None),
            )
            .await
            .unwrap();
            assert!(!rep.ok, "{case}: doctor must fail");
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_permissions")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_ollama")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-ollama-victim");
    }

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_openrouter_auth_absent_valid_multi_provider_corrupt_and_unix_guards() {
    use super::current_utc_epoch_ms;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, GeminiCredentials,
        OPENROUTER_AUTH_FILENAME, OllamaCredentials, OpenRouterCredentials, SecretString,
    };

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Absent auth/openrouter.json -> Pass ("OpenRouter credentials file not present"),
    //    and OpenRouter is not mentioned in provider_auth warning/pass.
    let absent_cfg = temp.path().join("openrouter_absent").join("config.json");
    Config::default().save_secure(&absent_cfg).unwrap();
    let rep_absent = run_doctor(
        DoctorOptions {
            config_override: Some(absent_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_absent.ok);
    let or_absent = rep_absent
        .checks
        .iter()
        .find(|c| c.name == "auth_openrouter")
        .expect("auth_openrouter check");
    assert_eq!(or_absent.status, CheckStatus::Pass);
    assert_eq!(or_absent.message, "OpenRouter credentials file not present");
    let pa_absent = rep_absent
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .expect("provider_auth check");
    assert!(!pa_absent.message.contains("OpenRouter"));

    // 2. OpenRouter-only valid auth -> ok == true, auth_openrouter == Pass, provider_auth == Pass,
    //    env_gemini_api_key == Info, zero raw key leak.
    let or_cfg = temp.path().join("openrouter_only").join("config.json");
    Config::default().save_secure(&or_cfg).unwrap();
    let store = FileAuthStore::for_config_path(&or_cfg).unwrap();
    store
        .save_openrouter(&OpenRouterCredentials::new(SecretString::new(
            "sk-or-v1-doctor-secret-key-987654",
        )))
        .unwrap();
    let rep_or = run_doctor(
        DoctorOptions {
            config_override: Some(or_cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_or.ok);
    let or_check = rep_or
        .checks
        .iter()
        .find(|c| c.name == "auth_openrouter")
        .expect("auth_openrouter");
    assert_eq!(or_check.status, CheckStatus::Pass);
    let pa_or = rep_or
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .expect("provider_auth");
    assert_eq!(pa_or.status, CheckStatus::Pass);
    assert!(pa_or.message.contains("OpenRouter"));
    let env_key = rep_or
        .checks
        .iter()
        .find(|c| c.name == "env_gemini_api_key")
        .expect("env_gemini_api_key");
    assert_eq!(env_key.status, CheckStatus::Info);
    assert!(
        env_key
            .message
            .contains("OpenRouter is configured in auth/openrouter.json")
    );
    let json = format_doctor_json(&rep_or).unwrap();
    let human = format_doctor_human(&rep_or);
    assert!(!json.contains("sk-or-v1-doctor-secret-key-987654"));
    assert!(!human.contains("sk-or-v1-doctor-secret-key-987654"));

    // 3. All 4 providers (Gemini + Codex + Ollama + OpenRouter) -> provider_auth lists all 4.
    store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyDocAllFourKey11").unwrap(),
        ))
        .unwrap();
    store
        .save_codex(&CodexCredentials {
            schema_version: AUTH_SCHEMA_VERSION,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("codex_tok_4"),
            refresh_token: SecretString::new("codex_ref_4"),
            id_token: None,
            account_id: "acct_doc_4".to_string(),
            expires_at_ms: current_utc_epoch_ms() + 3_600_000,
            quota_binding: None,
            plan_type: Some("pro".to_string()),
            email_hint: None,
            last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        })
        .unwrap();
    store
        .save_ollama(&OllamaCredentials::new(SecretString::new(
            "ollama_doc_all_4_key",
        )))
        .unwrap();
    let rep_all = run_doctor(
        DoctorOptions {
            config_override: Some(or_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_all.ok);
    let pa_all = rep_all
        .checks
        .iter()
        .find(|c| c.name == "provider_auth")
        .unwrap();
    assert_eq!(pa_all.status, CheckStatus::Pass);
    assert!(
        pa_all.message.contains("Gemini")
            && pa_all.message.contains("OpenAI Codex")
            && pa_all.message.contains("Ollama")
            && pa_all.message.contains("OpenRouter")
    );

    // 4. Corrupt and oversized auth/openrouter.json -> ok == false, auth_openrouter == Fail, zero leak.
    for (case, bytes) in [
        (
            "corrupt",
            br#"{"schema_version":1,"api_key":"sk-or-v1-never-leak-doc", broken"#.to_vec(),
        ),
        ("oversized", vec![b' '; (MAX_AUTH_FILE_BYTES as usize) + 1]),
    ] {
        let cfg = temp
            .path()
            .join(format!("openrouter_{case}"))
            .join("config.json");
        Config::default().save_secure(&cfg).unwrap();
        let adir = auth_dir_for_config_path(&cfg).unwrap();
        fs::create_dir_all(&adir).unwrap();
        let or_file = adir.join(OPENROUTER_AUTH_FILENAME);
        fs::write(&or_file, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&or_file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let rep = run_doctor(
            DoctorOptions {
                config_override: Some(cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep.ok, "{case}: doctor must fail");
        assert_eq!(
            rep.checks
                .iter()
                .find(|c| c.name == "auth_openrouter")
                .unwrap()
                .status,
            CheckStatus::Fail
        );
        assert!(
            !format_doctor_json(&rep)
                .unwrap()
                .contains("sk-or-v1-never-leak-doc")
        );
    }

    // 5. Unix 0644 permissions + symlink + dangling symlink on auth/openrouter.json.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let perm_cfg = temp.path().join("openrouter_0644").join("config.json");
        Config::default().save_secure(&perm_cfg).unwrap();
        let perm_store = FileAuthStore::for_config_path(&perm_cfg).unwrap();
        perm_store
            .save_openrouter(&OpenRouterCredentials::new(SecretString::new(
                "sk-or-v1-perm-key-0644",
            )))
            .unwrap();
        fs::set_permissions(
            perm_store.openrouter_path(),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let rep_perm = run_doctor(
            DoctorOptions {
                config_override: Some(perm_cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_perm.ok);
        let perm_chk = rep_perm
            .checks
            .iter()
            .find(|c| c.name == "auth_permissions")
            .unwrap();
        assert_eq!(perm_chk.status, CheckStatus::Fail);
        assert!(perm_chk.message.contains("chmod 600"));

        let victim = temp.path().join("openrouter_victim.json");
        fs::write(&victim, "keep-openrouter-victim").unwrap();
        for (case, target) in [
            ("sym_openrouter", victim.clone()),
            ("dangling_openrouter", temp.path().join("does-not-exist")),
        ] {
            let cfg = temp.path().join(case).join("config.json");
            Config::default().save_secure(&cfg).unwrap();
            let adir = auth_dir_for_config_path(&cfg).unwrap();
            fs::create_dir_all(&adir).unwrap();
            fs::set_permissions(&adir, fs::Permissions::from_mode(0o700)).unwrap();
            symlink(&target, adir.join(OPENROUTER_AUTH_FILENAME)).unwrap();
            let rep = run_doctor(
                DoctorOptions {
                    config_override: Some(cfg),
                    port_override: Some(port),
                    ..DoctorOptions::default()
                },
                DoctorEnv::from_raw_values(None, None),
            )
            .await
            .unwrap();
            assert!(!rep.ok, "{case}: doctor must fail");
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_permissions")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
            assert_eq!(
                rep.checks
                    .iter()
                    .find(|c| c.name == "auth_openrouter")
                    .unwrap()
                    .status,
                CheckStatus::Fail
            );
        }
        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            "keep-openrouter-victim"
        );
    }

    handle.abort();
}

#[tokio::test]
async fn doctor_checks_opencode_go_auth_and_lists_provider() {
    use companion_core::OpenCodeGoCredentials;

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");
    let cfg = temp.path().join("ocgo").join("config.json");
    Config::default().save_secure(&cfg).unwrap();
    let store = FileAuthStore::for_config_path(&cfg).unwrap();
    store
        .save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-doctor-secret").unwrap())
        .unwrap();

    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep.ok);
    let check = |name: &str| rep.checks.iter().find(|c| c.name == name).unwrap();
    assert_eq!(check("auth_opencode_go").status, CheckStatus::Pass);
    assert!(
        check("auth_opencode_go")
            .message
            .contains("auth/opencode-go.json")
    );
    assert!(check("provider_auth").message.contains("OpenCode Go"));
    assert_eq!(check("env_gemini_api_key").status, CheckStatus::Info);
    assert!(
        check("env_gemini_api_key")
            .message
            .contains("OpenCode Go is configured in auth/opencode-go.json")
    );
    assert!(
        !format_doctor_json(&rep)
            .unwrap()
            .contains("sk-ocgo-doctor-secret")
    );

    // A corrupt key file is a critical failure that names OpenCode Go, never Ollama.
    std::fs::write(
        temp.path()
            .join("ocgo")
            .join("auth")
            .join("opencode-go.json"),
        r#"{"schema_version":1,"api_key":"bad key"}"#,
    )
    .unwrap();
    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    let bad = rep
        .checks
        .iter()
        .find(|c| c.name == "auth_opencode_go")
        .unwrap();
    assert_eq!(bad.status, CheckStatus::Fail);
    assert!(
        bad.message.contains("OpenCode Go API key"),
        "{}",
        bad.message
    );
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_runs_cli_hub_checks_with_wsl_warning_c5_safety_and_watch_pids() {
    use axum::response::IntoResponse;
    use companion_providers::probe_client::{
        PROXY_CONTROL_TOKEN_HEADER, WatchClientKind, WatchEntry, WatchPidsResponse,
    };
    use std::path::PathBuf;

    let expected_tok = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let router = healthy_router().route(
        "/_internal/watch-pids",
        axum::routing::get(move |headers: axum::http::HeaderMap| async move {
            let tok = headers
                .get(PROXY_CONTROL_TOKEN_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if tok != expected_tok {
                return (axum::http::StatusCode::UNAUTHORIZED, "unauthorized").into_response();
            }
            axum::Json(WatchPidsResponse {
                ok: true,
                port: 0,
                proxy_version: env!("CARGO_PKG_VERSION").to_string(),
                ever_watched: true,
                entries: vec![WatchEntry {
                    pid: 4242,
                    start_token: Some("99".to_string()),
                    kind: WatchClientKind::CliHub,
                    registered_at_ms: 1,
                }],
            })
            .into_response()
        }),
    );
    let (port, handle) = spawn_mock_health_router(router).await;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let data_dir = temp.path().join("data");
    let cfg = temp.path().join("cfg").join("config.json");
    Config::default().save_secure(&cfg).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(home.join(".gemini").join("antigravity-cli")).unwrap();
    fs::write(
        home.join(".gemini")
            .join("antigravity-cli")
            .join(companion_core::AGY_SUMMARIES_DB_FILENAME),
        b"",
    )
    .unwrap();

    // Seed 0600 proxy.pid with matching control_token.
    let pid_info = crate::daemon::ProxyPidInfo::for_current_process(port)
        .with_control_token(crate::daemon::RedactedControlToken::new(expected_tok));
    let _pid_guard = crate::daemon::write_proxy_pid(
        &data_dir.join(crate::daemon::PROXY_PID_FILENAME),
        &pid_info,
    )
    .expect("write proxy.pid");

    // Seed fake /mnt/c/.../agy.exe to verify WSL warning (non-critical).
    let wsl_mnt = temp.path().join("mnt").join("c").join("agy.exe");
    fs::create_dir_all(wsl_mnt.parent().unwrap()).unwrap();
    fs::write(&wsl_mnt, b"exe").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wsl_mnt, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(home.join(".local").join("bin")).unwrap();
        fs::create_dir_all(data_dir.join("bin")).unwrap();
        let stable_bin = data_dir.join("bin").join(crate::BINARY_NAME);
        fs::write(&stable_bin, b"bin").unwrap();
        std::os::unix::fs::symlink(
            &stable_bin,
            home.join(".local")
                .join("bin")
                .join(crate::install::AGYC_BINARY_NAME),
        )
        .unwrap();
    }

    // 1. Both CLOUD_CODE_URL and GOOGLE_GEMINI_BASE_URL match target_port -> Hybrid Mode Pass,
    //    and proxy_watch_clients lists CliHub client without leaking control_token.
    let mut env = DoctorEnv::from_raw_values(None, Some(&format!("http://127.0.0.1:{port}")));
    env.cloud_code_url = EnvUrlState::Set(format!("http://127.0.0.1:{port}"));
    env.home_dir = Some(home.clone());
    env.data_dir_override = Some(data_dir.clone());
    env.cli_discovery.agy_cli_bin = Some(wsl_mnt.clone());
    env.target_os = crate::launch::TargetOs::Linux;
    env.is_wsl = true;

    let rep = run_doctor(
        DoctorOptions {
            config_override: Some(cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        env.clone(),
    )
    .await
    .unwrap();
    assert!(rep.ok, "all 6 new checks must be non-critical");
    let find = |name: &str| rep.checks.iter().find(|c| c.name == name).unwrap();
    for name in [
        "env_cloud_code_url",
        "cli_agy_binary",
        "cli_data_dir",
        "agyc_launcher",
        "proxy_watch_clients",
        "hybrid_mode_readiness",
    ] {
        assert!(!find(name).critical, "{name} must have critical: false");
    }
    assert_eq!(find("env_cloud_code_url").status, CheckStatus::Pass);
    assert_eq!(find("cli_data_dir").status, CheckStatus::Pass);
    assert_eq!(find("proxy_watch_clients").status, CheckStatus::Pass);
    assert!(
        find("proxy_watch_clients").message.contains("cli_hub:1"),
        "{}",
        find("proxy_watch_clients").message
    );
    assert_eq!(find("hybrid_mode_readiness").status, CheckStatus::Pass);
    #[cfg(unix)]
    assert_eq!(find("agyc_launcher").status, CheckStatus::Pass);

    let json = format_doctor_json(&rep).unwrap();
    assert!(!json.contains(expected_tok));

    // 2. Partial env mismatch (CLOUD_CODE_URL set without GOOGLE_GEMINI_BASE_URL) -> Warn;
    //    WSL /mnt/c/.../agy.exe check warns when path starts with /mnt/.
    let mut env_partial = DoctorEnv::from_raw_values(None, None);
    env_partial.cloud_code_url = EnvUrlState::Set(format!("http://127.0.0.1:{port}"));
    env_partial.home_dir = Some(home.clone());
    env_partial.data_dir_override = Some(data_dir.clone());
    env_partial.cli_discovery.agy_cli_bin = Some(PathBuf::from("/mnt/c/Users/dev/agy.exe"));
    env_partial.target_os = crate::launch::TargetOs::Linux;
    env_partial.is_wsl = true;
    let rep_partial = run_doctor(
        DoctorOptions {
            config_override: Some(cfg.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        env_partial,
    )
    .await
    .unwrap();
    assert!(rep_partial.ok);
    let find_p = |name: &str| rep_partial.checks.iter().find(|c| c.name == name).unwrap();
    assert_eq!(find_p("hybrid_mode_readiness").status, CheckStatus::Warn);

    // 3. C5 symlinked ~/.gemini/antigravity-cli triggers cli_data_dir Warn (still non-critical).
    #[cfg(unix)]
    {
        let sym_home = temp.path().join("sym_home");
        let outside = temp.path().join("outside_cli_data");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(sym_home.join(".gemini")).unwrap();
        std::os::unix::fs::symlink(&outside, sym_home.join(".gemini").join("antigravity-cli"))
            .unwrap();
        let mut sym_env = DoctorEnv::from_raw_values(None, None);
        sym_env.home_dir = Some(sym_home);
        let rep_sym = run_doctor(
            DoctorOptions {
                config_override: Some(cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            sym_env,
        )
        .await
        .unwrap();
        assert!(rep_sym.ok);
        let cli_chk = rep_sym
            .checks
            .iter()
            .find(|c| c.name == "cli_data_dir")
            .unwrap();
        assert_eq!(cli_chk.status, CheckStatus::Warn);
        assert!(cli_chk.message.contains("C5"));
    }

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_checks_custom_endpoints_auth_perms_symlinks_keyless_loopback_and_remote_warning() {
    use companion_core::{CustomEndpointConfig, SecretString, custom_endpoint_auth_filename};

    let (port, handle) = spawn_mock_health_router(healthy_router()).await;
    let temp = TempDir::new().expect("tempdir");

    // 1. Keyless loopback endpoint -> auth_custom_endpoints Pass, provider_auth Pass, zero warning.
    let local_cfg_path = temp.path().join("local").join("config.json");
    let mut local_cfg = Config::default();
    local_cfg.providers.custom_endpoints = vec![CustomEndpointConfig {
        id: "local-vllm".to_string(),
        name: "Local vLLM".to_string(),
        base_url: "http://127.0.0.1:4000/v1".to_string(),
        enabled: true,
        preset: None,
        enabled_models: vec!["qwen3".to_string()],
        manual_models: vec![],
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: None,
    }];
    local_cfg.save_secure(&local_cfg_path).unwrap();

    let rep_local = run_doctor(
        DoctorOptions {
            config_override: Some(local_cfg_path),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_local.ok);
    let find_local = |name: &str| rep_local.checks.iter().find(|c| c.name == name).unwrap();
    assert_eq!(
        find_local("auth_custom_endpoints").status,
        CheckStatus::Pass
    );
    assert_eq!(find_local("provider_auth").status, CheckStatus::Pass);
    assert!(
        find_local("provider_auth")
            .message
            .contains("Custom Endpoints")
    );
    assert_eq!(find_local("env_gemini_api_key").status, CheckStatus::Info);

    // 2. Enabled remote https:// endpoint without API key -> Warn (non-critical, ok == true).
    let remote_cfg_path = temp.path().join("remote").join("config.json");
    let mut remote_cfg = Config::default();
    remote_cfg.providers.custom_endpoints = vec![CustomEndpointConfig {
        id: "deepseek".to_string(),
        name: "DeepSeek".to_string(),
        base_url: "https://api.deepseek.com/v1".to_string(),
        enabled: true,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-chat".to_string()],
        manual_models: vec![],
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: None,
    }];
    remote_cfg.save_secure(&remote_cfg_path).unwrap();
    let rep_missing_key = run_doctor(
        DoctorOptions {
            config_override: Some(remote_cfg_path.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_missing_key.ok);
    let missing_chk = rep_missing_key
        .checks
        .iter()
        .find(|c| c.name == "auth_custom_endpoints")
        .unwrap();
    assert_eq!(missing_chk.status, CheckStatus::Warn);
    assert!(!missing_chk.critical);
    assert!(missing_chk.message.contains("deepseek"));

    // 3. Adding key in auth/custom-endpoints.json (0600) turns auth_custom_endpoints to Pass without leaking key.
    let store = FileAuthStore::for_config_path(&remote_cfg_path).unwrap();
    let secret = "sk-custom-doctor-secret-1234";
    store
        .set_custom_endpoint_api_key("deepseek", SecretString::new(secret))
        .unwrap();
    let rep_with_key = run_doctor(
        DoctorOptions {
            config_override: Some(remote_cfg_path.clone()),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(rep_with_key.ok);
    assert_eq!(
        rep_with_key
            .checks
            .iter()
            .find(|c| c.name == "auth_custom_endpoints")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    assert!(!format_doctor_json(&rep_with_key).unwrap().contains(secret));

    // 4. Corrupt JSON in auth/custom-endpoints.json -> critical Fail, zero secret leak.
    let corrupt_cfg = temp.path().join("corrupt_custom").join("config.json");
    Config::default().save_secure(&corrupt_cfg).unwrap();
    let corrupt_adir = auth_dir_for_config_path(&corrupt_cfg).unwrap();
    fs::create_dir_all(&corrupt_adir).unwrap();
    let corrupt_file = corrupt_adir.join(custom_endpoint_auth_filename("deepseek").unwrap());
    fs::write(
        &corrupt_file,
        br#"{"schema_version":1,"api_key":"sk-never-leak-doc", broken"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&corrupt_adir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&corrupt_file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let rep_corrupt = run_doctor(
        DoctorOptions {
            config_override: Some(corrupt_cfg),
            port_override: Some(port),
            ..DoctorOptions::default()
        },
        DoctorEnv::from_raw_values(None, None),
    )
    .await
    .unwrap();
    assert!(!rep_corrupt.ok);
    assert_eq!(
        rep_corrupt
            .checks
            .iter()
            .find(|c| c.name == "auth_custom_endpoints")
            .unwrap()
            .status,
        CheckStatus::Fail
    );
    assert!(
        !format_doctor_json(&rep_corrupt)
            .unwrap()
            .contains("sk-never-leak-doc")
    );

    // 5. Unix 0644 permissions and symlink on auth/custom-endpoints.json fail critically.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        fs::set_permissions(
            store.custom_endpoint_path("deepseek").unwrap(),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let rep_perm = run_doctor(
            DoctorOptions {
                config_override: Some(remote_cfg_path),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_perm.ok);
        assert_eq!(
            rep_perm
                .checks
                .iter()
                .find(|c| c.name == "auth_permissions")
                .unwrap()
                .status,
            CheckStatus::Fail
        );

        let sym_cfg = temp.path().join("sym_custom").join("config.json");
        Config::default().save_secure(&sym_cfg).unwrap();
        let sym_adir = auth_dir_for_config_path(&sym_cfg).unwrap();
        fs::create_dir_all(&sym_adir).unwrap();
        fs::set_permissions(&sym_adir, fs::Permissions::from_mode(0o700)).unwrap();
        let victim = temp.path().join("custom_victim.json");
        fs::write(&victim, "keep-victim").unwrap();
        symlink(
            &victim,
            sym_adir.join(custom_endpoint_auth_filename("deepseek").unwrap()),
        )
        .unwrap();
        let rep_sym = run_doctor(
            DoctorOptions {
                config_override: Some(sym_cfg),
                port_override: Some(port),
                ..DoctorOptions::default()
            },
            DoctorEnv::from_raw_values(None, None),
        )
        .await
        .unwrap();
        assert!(!rep_sym.ok);
        assert_eq!(
            rep_sym
                .checks
                .iter()
                .find(|c| c.name == "auth_custom_endpoints")
                .unwrap()
                .status,
            CheckStatus::Fail
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-victim");
    }

    handle.abort();
}
