use std::fs;

use tempfile::TempDir;

use super::*;

#[test]
fn defaults_to_schema_version_1_nested_layout() {
    let cfg = Config::default();
    assert_eq!(cfg.schema_version, 1);
    assert_eq!(cfg.proxy.host, LoopbackHost::Ipv4Loopback);
    assert_eq!(cfg.proxy.host.as_str(), "127.0.0.1");
    assert_eq!(cfg.proxy.port.get(), 24141);
    assert_eq!(cfg.cloudcode.upstream, CloudCodeUpstream::Auto);
    assert_eq!(
        cfg.providers.gemini.base_url,
        "https://generativelanguage.googleapis.com"
    );
    assert_eq!(cfg.providers.gemini.default_model, "gemini-helium");
    assert_eq!(cfg.providers.gemini.timeout_secs, 900);
    assert!(cfg.usage_dir.is_none());
    assert!(cfg.validate().is_ok());

    let from_empty: Config = serde_json::from_str("{}").expect("empty object deserializes");
    assert_eq!(from_empty, cfg);
}

#[test]
fn check_for_updates_defaults_none_omits_from_json_and_round_trips() {
    let mut cfg = Config::default();
    assert_eq!(cfg.check_for_updates, None);
    assert!(cfg.updates_enabled());

    // When None, field is omitted from both Config and RedactedConfig JSON.
    let cfg_json = serde_json::to_string(&cfg).expect("serialize default config");
    assert!(!cfg_json.contains("check_for_updates"), "{cfg_json}");
    let redacted_json = serde_json::to_string(&cfg.redacted_with_auth(None, None, None))
        .expect("serialize redacted");
    assert!(
        !redacted_json.contains("check_for_updates"),
        "{redacted_json}"
    );

    // Patch to Some(false) and verify round-trip through from_json_str and redacted_with_auth.
    cfg.apply_patch(ConfigPatch {
        check_for_updates: Some(Some(false)),
        ..Default::default()
    })
    .expect("patch check_for_updates");
    assert_eq!(cfg.check_for_updates, Some(false));
    assert!(!cfg.updates_enabled());

    let saved = serde_json::to_string(&cfg).expect("serialize disabled config");
    assert!(saved.contains("\"check_for_updates\":false"), "{saved}");
    let parsed =
        Config::from_json_str(&saved, Path::new("config.json")).expect("parse saved config");
    assert_eq!(parsed.check_for_updates, Some(false));
    assert_eq!(
        parsed
            .redacted_with_auth(None, None, None)
            .check_for_updates,
        Some(false)
    );
}

#[test]
fn rejects_zero_timeout_bad_schema_and_bad_model_including_bug4_cases() {
    let mut cfg = Config::default();
    cfg.providers.gemini.timeout_secs = 0;
    assert!(matches!(cfg.validate(), Err(CoreError::InvalidTimeout)));

    for bad_schema in [0, 2] {
        let cfg = Config {
            schema_version: bad_schema,
            ..Default::default()
        };
        assert!(matches!(
            cfg.validate(),
            Err(CoreError::UnsupportedSchemaVersion {
                found,
                supported: 1
            }) if found == bad_schema
        ));
    }

    for bad_model in [
        "",
        "   ",
        "gemini-4-hydrogen?key=secret",
        "gemini-4-hydrogen#frag",
        "../evil",
        "models/gemini-4-hydrogen",
        "gemini-4-hydrogen\nX-Test: 1",
        "gemini-3.7-flash",
        "gemini-3-pro",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "gemini-1.5-pro",
        "gemini-3",
        "gemini-4",
        "gemini-5",
        "gemini-3-",
        "gemini-4.",
        "gemini-5-",
        "gemini-5.",
        "gemini-5pro",
        "gemini-helium-",
        "gemini-helium.",
        "gemini-heliumx",
        "gemini-pro",
        "gemma3:4b",
        "gpt-4o",
    ] {
        let mut cfg = Config::default();
        cfg.providers.gemini.default_model = bad_model.to_string();
        assert!(
            matches!(cfg.validate(), Err(CoreError::InvalidModel { .. })),
            "expected InvalidModel for '{bad_model}'"
        );
    }

    for good_model in [
        "gemini-helium",
        "gemini-helium-preview",
        "gemini-4-hydrogen",
        "gemini-4-argon",
        "gemini-4-neon",
        "gemini-4-carbon",
        "gemini-4.1-pro",
        "gemini-5-pro",
        "gemini-5.0-flash",
        "gemini-3.8-flash",
        "gemini-3.9-pro",
        "gemini-3.10-flash",
    ] {
        let mut cfg = Config::default();
        cfg.providers.gemini.default_model = good_model.to_string();
        assert!(
            cfg.validate().is_ok(),
            "expected valid default_model '{good_model}'"
        );
    }
}

#[test]
fn rejects_path_traversal_in_config_and_usage_paths() {
    for bad in ["../evil.json", "/tmp/../etc/passwd", "", "   ", "bad\0path"] {
        assert!(fs_safe::validate_path(Path::new(bad)).is_err());
    }

    let mut cfg = Config {
        usage_dir: Some(PathBuf::from("../usage")),
        ..Default::default()
    };
    assert!(matches!(
        cfg.validate(),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
    assert!(matches!(
        cfg.effective_usage_dir(),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));

    cfg.usage_dir = Some(PathBuf::from("/tmp/custom-usage"));
    assert_eq!(
        cfg.effective_usage_dir().expect("valid override"),
        PathBuf::from("/tmp/custom-usage")
    );
}

#[test]
fn save_secure_writes_atomic_0600_and_round_trips_nested_json() {
    let tmp = TempDir::new().expect("temp dir");
    let nested_dir = tmp.path().join("nested").join("agy-companion");
    let cfg_path = nested_dir.join("config.json");

    let cfg = Config {
        proxy: ProxyConfig {
            host: LoopbackHost::Localhost,
            port: NonZeroU16::new(4242).unwrap(),
        },
        providers: ProvidersConfig {
            opencode_go: Default::default(),
            gemini: GeminiConfig {
                default_model: "gemini-4-neon".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };

    cfg.save_secure(&cfg_path).expect("save_secure succeeds");

    let loaded = Config::load_or_default(&cfg_path).expect("load_or_default succeeds");
    assert_eq!(loaded, cfg);

    // Verify exact nested JSON shape on disk and zero api_key field in config.json
    let raw_text = fs::read_to_string(&cfg_path).unwrap();
    assert!(
        !raw_text.contains("api_key"),
        "config.json must never persist api_key: {raw_text}"
    );
    let raw_val: serde_json::Value = serde_json::from_str(&raw_text).unwrap();
    assert_eq!(raw_val["schema_version"], 1);
    assert_eq!(raw_val["proxy"]["host"], "localhost");
    assert_eq!(raw_val["proxy"]["port"], 4242);
    assert_eq!(raw_val["cloudcode"]["upstream"], "auto");
    assert_eq!(
        raw_val["providers"]["gemini"]["default_model"],
        "gemini-4-neon"
    );
    assert!(raw_val["providers"]["gemini"].get("api_key").is_none());

    let sibling_temps: Vec<_> = fs::read_dir(&nested_dir)
        .expect("read_dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(sibling_temps.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let file_mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = fs::metadata(&nested_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644)).expect("set 0644");
        cfg.save_secure(&cfg_path).expect("overwrite save_secure");
        let tightened = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(tightened, 0o600);
    }

    // Invalid manually constructed Fixed upstream fails save_secure without writing
    let invalid = Config {
        cloudcode: CloudCodeConfig {
            upstream: CloudCodeUpstream::Fixed("http://evil.example.com".to_string()),
        },
        ..Default::default()
    };
    let invalid_path = tmp.path().join("should_not_exist.json");
    assert!(matches!(
        invalid.save_secure(&invalid_path),
        Err(CoreError::InvalidBaseUrl { .. })
    ));
    assert!(!invalid_path.exists());
}

#[test]
fn load_or_default_preserves_domain_errors_and_ignores_legacy_api_key_field() {
    let tmp = TempDir::new().expect("temp dir");
    let missing = tmp.path().join("does-not-exist.json");
    let loaded = Config::load_or_default(&missing).expect("missing returns default");
    assert_eq!(loaded, Config::default());

    let invalid_host_path = tmp.path().join("bad-host.json");
    fs::write(&invalid_host_path, r#"{"proxy":{"host":"0.0.0.0"}}"#).expect("write bad host");
    let err = Config::load_or_default(&invalid_host_path).expect_err("rejects 0.0.0.0");
    assert!(matches!(err, CoreError::InvalidListenHost { .. }));

    let zero_port_path = tmp.path().join("zero-port.json");
    fs::write(&zero_port_path, r#"{"proxy":{"port":0}}"#).expect("write zero port");
    let err = Config::load_or_default(&zero_port_path).expect_err("rejects port 0");
    assert!(matches!(err, CoreError::InvalidListenPort));

    // Legacy config.json containing providers.gemini.api_key loads cleanly (field ignored)
    // and omits api_key completely when re-saved.
    let legacy_path = tmp.path().join("legacy-key.json");
    fs::write(
        &legacy_path,
        r#"{"schema_version":1,"providers":{"gemini":{"api_key":"AIzaSyLegacyIgnored01","default_model":"gemini-4-neon"}}}"#,
    )
    .expect("write legacy config");
    let loaded = Config::load_or_default(&legacy_path).expect("legacy api_key field ignored");
    assert_eq!(loaded.providers.gemini.default_model, "gemini-4-neon");
    let redacted = loaded.redacted_with_auth(None, None, None);
    assert!(!redacted.providers.gemini.api_key_configured);
    assert_eq!(redacted.providers.gemini.api_key_hint, None);

    loaded
        .save_secure(&legacy_path)
        .expect("resave scrubs legacy field");
    let resaved_raw = fs::read_to_string(&legacy_path).unwrap();
    assert!(!resaved_raw.contains("api_key"));
    assert!(!resaved_raw.contains("AIzaSyLegacyIgnored01"));

    let corrupt_path = tmp.path().join("corrupt.json");
    fs::write(&corrupt_path, "{ not valid json").expect("write corrupt");
    let err = Config::load_or_default(&corrupt_path).expect_err("rejects corrupt json");
    assert!(matches!(err, CoreError::ParseConfig { .. }));

    // from_json_bytes invalid UTF-8
    assert!(matches!(
        Config::from_json_bytes(&[0xff, 0xfe], Path::new("bad.json")),
        Err(CoreError::Fs(FsError::InvalidUtf8 { .. }))
    ));
}

#[test]
fn debug_redacts_api_key_patch_and_parse_error_leaks_nothing() {
    let secret = "AIzaSyTopSecretKey9999";

    let patch_debug = format!("{:?}", ApiKeyPatch::Set(secret.to_string()));
    assert!(!patch_debug.contains(secret));
    assert!(patch_debug.contains("AIza...9999"));

    let tmp = TempDir::new().expect("temp dir");
    let corrupt_path = tmp.path().join("corrupt-secret.json");
    fs::write(
        &corrupt_path,
        format!(r#"{{"providers": {{"gemini": {{"api_key": "{secret}", broken"#),
    )
    .expect("write corrupt file");
    let err = Config::load_or_default(&corrupt_path).expect_err("corrupt file fails");
    assert!(matches!(err, CoreError::ParseConfig { .. }));
    assert!(!format!("{err}").contains(secret));
    assert!(!format!("{err:?}").contains(secret));
}

#[test]
fn apply_patch_is_transactional_trims_host_and_rolls_back_on_error() {
    let mut cfg = Config::default();

    // Successful patch with padded host, model, base_url, upstream, and timeout
    cfg.apply_patch(ConfigPatch {
        proxy: Some(ProxyConfigPatch {
            host: Some("  localhost  ".to_string()),
            port: Some(25000),
        }),
        cloudcode: Some(CloudCodeConfigPatch {
            upstream: Some("  https://daily-cloudcode-pa.googleapis.com  ".to_string()),
        }),
        providers: Some(ProvidersConfigPatch {
            opencode_go: None,
            gemini: Some(GeminiConfigPatch {
                base_url: Some("  https://generativelanguage.googleapis.com/v1beta  ".to_string()),
                default_model: Some("  gemini-5-pro  ".to_string()),
                enabled_models: None,
                timeout_secs: Some(600),
            }),
            codex: None,
            ollama: None,
            ollama_local: None,
            openrouter: None,
        }),
        launcher_auto_start: None,
        check_for_updates: None,
    })
    .expect("valid patch succeeds");

    assert_eq!(cfg.proxy.host, LoopbackHost::Localhost);
    assert_eq!(cfg.proxy.port.get(), 25000);
    assert_eq!(
        cfg.cloudcode.upstream,
        CloudCodeUpstream::Fixed("https://daily-cloudcode-pa.googleapis.com".to_string())
    );
    assert_eq!(cfg.providers.gemini.default_model, "gemini-5-pro");
    assert_eq!(cfg.providers.gemini.timeout_secs, 600);

    // Failing patch leaves `cfg` completely unchanged (transactional)
    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            proxy: Some(ProxyConfigPatch {
                host: Some("127.0.0.1".to_string()),
                port: Some(26000),
            }),
            cloudcode: None,
            providers: Some(ProvidersConfigPatch {
                opencode_go: None,
                gemini: Some(GeminiConfigPatch {
                    timeout_secs: Some(0),
                    ..Default::default()
                }),
                codex: None,
                ollama: None,
                ollama_local: None,
                openrouter: None,
            }),
            launcher_auto_start: None,
            check_for_updates: None,
        })
        .expect_err("zero timeout must fail");
    assert!(matches!(err, CoreError::InvalidTimeout));
    assert_eq!(cfg, before, "failed patch must not partially mutate Config");
}

#[test]
fn save_secure_cleans_up_temp_file_when_rename_fails() {
    let tmp = TempDir::new().expect("temp dir");
    let target_is_dir = tmp.path().join("config.json");
    fs::create_dir(&target_is_dir).expect("create directory at target path");

    let cfg = Config::default();
    let err = cfg
        .save_secure(&target_is_dir)
        .expect_err("renaming file over directory must fail");
    assert!(matches!(err, CoreError::Fs(FsError::Io { .. })));

    let leftover_temps: Vec<_> = fs::read_dir(tmp.path())
        .expect("read_dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftover_temps.is_empty());
}

#[cfg(unix)]
#[test]
fn load_and_save_reject_symlink_config_files_without_mutating_target() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("temp dir");

    // (i) Symlink to a valid config file.
    let target = tmp.path().join("victim.json");
    let mut target_cfg = Config::default();
    target_cfg.providers.gemini.default_model = "gemini-4-victim-sentinel".to_string();
    target_cfg.save_secure(&target).expect("write target");
    let original_target_bytes = fs::read(&target).expect("read original");

    let sym_to_file = tmp.path().join("sym_config.json");
    symlink(&target, &sym_to_file).expect("symlink to file");

    // (ii) Dangling symlink.
    let dangling_target = tmp.path().join("does_not_exist.json");
    let sym_dangling = tmp.path().join("dangling_config.json");
    symlink(&dangling_target, &sym_dangling).expect("dangling symlink");

    // (iii) Trailing-slash symlink to file and trailing-slash symlink to dir.
    let sym_trailing = PathBuf::from(format!("{}/", sym_to_file.display()));
    let real_dir = tmp.path().join("real_dir");
    fs::create_dir(&real_dir).expect("create real dir");
    let sym_to_dir = tmp.path().join("sym_dir");
    symlink(&real_dir, &sym_to_dir).expect("create symlink to dir");
    let sym_dir_trailing = PathBuf::from(format!("{}/", sym_to_dir.display()));

    let mut updated_cfg = Config::default();
    updated_cfg.providers.gemini.default_model = "gemini-3.8-flash".to_string();

    for (label, path) in [
        ("symlink to valid config", &sym_to_file),
        ("dangling symlink", &sym_dangling),
        ("trailing-slash symlink to file", &sym_trailing),
        ("trailing-slash symlink to dir", &sym_dir_trailing),
    ] {
        let load_err = Config::load_or_default(path)
            .expect_err(&format!("load_or_default must reject {label}"));
        assert!(
            matches!(&load_err, CoreError::Fs(FsError::SymlinkRejected { .. }))
                && load_err.to_string().contains("symbolic link"),
            "load_or_default({label}) returned unexpected error: {load_err:?}"
        );
        let save_err = updated_cfg
            .save_secure(path)
            .expect_err(&format!("save_secure must reject {label}"));
        assert!(
            matches!(&save_err, CoreError::Fs(FsError::SymlinkRejected { .. }))
                && save_err.to_string().contains("symbolic link"),
            "save_secure({label}) returned unexpected error: {save_err:?}"
        );
    }

    // Target file must remain byte-for-byte untouched, symlinks untouched, zero .tmp. files created.
    assert_eq!(fs::read(&target).unwrap(), original_target_bytes);
    assert!(
        fs::symlink_metadata(&sym_to_file)
            .expect("lstat sym_to_file")
            .file_type()
            .is_symlink(),
        "sym_to_file must remain a symlink"
    );
    assert!(
        fs::symlink_metadata(&sym_dangling)
            .expect("lstat sym_dangling")
            .file_type()
            .is_symlink(),
        "sym_dangling must remain a symlink"
    );
    assert!(
        !dangling_target.exists(),
        "dangling target must not be created"
    );
    assert!(
        fs::symlink_metadata(&sym_to_dir)
            .expect("lstat sym_to_dir")
            .file_type()
            .is_symlink(),
        "sym_to_dir must remain a symlink"
    );

    let leftover_temps: Vec<_> = fs::read_dir(tmp.path())
        .expect("read_dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftover_temps.is_empty(),
        "no .tmp. files may be created when rejecting symlinks: {leftover_temps:?}"
    );
}

#[test]
fn load_or_default_rejects_oversized_file_directory_and_fifo_without_blocking() {
    let tmp = TempDir::new().expect("temp dir");

    let oversized_path = tmp.path().join("oversized.json");
    let mut oversized = br#"{"schema_version":1}"#.to_vec();
    oversized.resize(1024 * 1024 + 1, b' ');
    fs::write(&oversized_path, oversized).expect("write oversized");
    assert!(matches!(
        Config::load_or_default(&oversized_path),
        Err(CoreError::Fs(FsError::SizeLimitExceeded { .. }))
    ));

    let dir_path = tmp.path().join("config_dir");
    fs::create_dir(&dir_path).expect("create dir");
    assert!(matches!(
        Config::load_or_default(&dir_path),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));

    #[cfg(unix)]
    {
        let fifo_path = tmp.path().join("config.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success());

        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_clone = fifo_path.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(Config::load_or_default(&fifo_clone));
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("load_or_default hung on FIFO");
        handle.join().expect("join");
        assert!(matches!(
            res,
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
    }
}

#[test]
fn cloudcode_upstream_url_defaults_deserializes_compatibly_and_validates_s3() {
    let cfg = Config::default();
    assert_eq!(cfg.cloudcode.upstream, CloudCodeUpstream::Auto);
    assert_eq!(
        cfg.cloudcode.upstream.as_str(),
        DEFAULT_CLOUDCODE_UPSTREAM_URL
    );
    assert_eq!(
        cfg.redacted_with_auth(None, None, None).cloudcode.upstream,
        CloudCodeUpstream::Auto
    );

    // Config JSON omitting cloudcode deserializes to Auto and validates cleanly.
    let omitted = Config::from_json_str(
        r#"{
            "schema_version": 1,
            "proxy": { "host": "127.0.0.1", "port": 24141 },
            "providers": {
                "gemini": {
                    "base_url": "https://generativelanguage.googleapis.com",
                    "default_model": "gemini-4-hydrogen",
                    "timeout_secs": 900
                }
            }
        }"#,
        Path::new("omitted-cloudcode.json"),
    )
    .expect("config omitting cloudcode must deserialize");
    assert_eq!(omitted.cloudcode.upstream, CloudCodeUpstream::Auto);
    omitted.validate().expect("omitted cloudcode must validate");

    // "auto", loopback http, and https prod URLs are accepted.
    for ok_url in [
        "auto",
        "https://daily-cloudcode-pa.googleapis.com",
        "https://cloudcode-pa.googleapis.com",
        "http://127.0.0.1:49999",
        "http://localhost:49999",
    ] {
        let parsed = CloudCodeUpstream::parse(ok_url)
            .unwrap_or_else(|e| panic!("expected {ok_url} to parse, got {e}"));
        let c = Config {
            cloudcode: CloudCodeConfig { upstream: parsed },
            ..Default::default()
        };
        c.validate()
            .unwrap_or_else(|e| panic!("expected {ok_url} to be valid, got {e}"));
    }

    // Non-loopback http, embedded creds, traversal, ftp, empty, and manually constructed
    // Fixed("auto") / Fixed("  AUTO  ") are rejected by Config::validate (S3).
    for bad_url in [
        "http://daily-cloudcode-pa.googleapis.com",
        "https://user:pass@cloudcode-pa.googleapis.com",
        "https://cloudcode-pa.googleapis.com/../secret",
        "ftp://cloudcode-pa.googleapis.com",
        "",
        "auto",
        "  AUTO  ",
    ] {
        let c = Config {
            cloudcode: CloudCodeConfig {
                upstream: CloudCodeUpstream::Fixed(bad_url.to_string()),
            },
            ..Default::default()
        };
        assert!(
            matches!(c.validate(), Err(CoreError::InvalidBaseUrl { .. })),
            "expected InvalidBaseUrl for Fixed('{bad_url}')"
        );
    }
}

#[test]
fn resolves_unix_xdg_config_and_usage_precedence() {
    assert_eq!(XDG_CONFIG_HOME_ENV_VAR, "XDG_CONFIG_HOME");
    assert_eq!(XDG_DATA_HOME_ENV_VAR, "XDG_DATA_HOME");

    let home = PathBuf::from("/Users/test");
    let macos_app_support = PathBuf::from("/Users/test/Library/Application Support");

    // Direct wrapper sanity
    assert_eq!(
        resolve_config_path(None, Some(home.clone())).unwrap(),
        PathBuf::from("/Users/test/.config/agy-companion/config.json")
    );
    assert_eq!(
        resolve_config_path(Some("/custom/cfg.json"), Some(home.clone())).unwrap(),
        PathBuf::from("/custom/cfg.json")
    );
    assert!(matches!(
        resolve_config_path(Some("../escape.json"), Some(home.clone())),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
    assert!(matches!(
        resolve_config_path(None, None),
        Err(CoreError::HomeDirUnavailable)
    ));

    // AGY_COMPANION_CONFIG overrides XDG_CONFIG_HOME and short-circuits invalid XDG.
    let env_wins = resolve_config_path_for_platform(
        Some("/custom/cfg.json"),
        Some("/tmp/../bad"),
        Some(macos_app_support.clone()),
        None,
        TargetPlatform::Unix,
    )
    .expect("env override short-circuits XDG");
    assert_eq!(env_wins, PathBuf::from("/custom/cfg.json"));

    // Invalid AGY_COMPANION_CONFIG fails closed and never falls through to XDG.
    let invalid_env = resolve_config_path_for_platform(
        Some("../escape.json"),
        Some("/xdg/config"),
        None,
        Some(home.clone()),
        TargetPlatform::Unix,
    )
    .expect_err("invalid env override must fail closed");
    assert!(matches!(
        invalid_env,
        CoreError::Fs(FsError::ParentDirTraversal)
    ));

    // Blank/whitespace AGY_COMPANION_CONFIG falls through to valid XDG_CONFIG_HOME.
    for blank in ["", "   ", "\t\n"] {
        let from_xdg = resolve_config_path_for_platform(
            Some(blank),
            Some("/xdg/config"),
            Some(macos_app_support.clone()),
            None,
            TargetPlatform::Unix,
        )
        .expect("blank env override falls through to XDG");
        assert_eq!(
            from_xdg,
            PathBuf::from("/xdg/config")
                .join("agy-companion")
                .join("config.json")
        );
    }

    // Valid XDG_CONFIG_HOME with trailing slash, spaces, and benign dotted names.
    for xdg in [
        "/xdg/cfg/",
        "/Users/Jane Doe/xdg config",
        "/tmp/my..dir",
        "/tmp/...",
    ] {
        let resolved = resolve_config_path_for_platform(
            None,
            Some(xdg),
            Some(macos_app_support.clone()),
            None,
            TargetPlatform::Unix,
        )
        .expect("valid XDG_CONFIG_HOME resolves without home");
        assert_eq!(
            resolved,
            PathBuf::from(xdg).join("agy-companion").join("config.json")
        );
    }

    // Unset XDG on Unix ignores platform_config_dir (no macOS Library/Application Support drift).
    let unix_default_cfg = resolve_config_path_for_platform(
        None,
        None,
        Some(macos_app_support.clone()),
        Some(home.clone()),
        TargetPlatform::Unix,
    )
    .expect("unix default config path");
    assert_eq!(
        unix_default_cfg,
        home.join(".config")
            .join("agy-companion")
            .join("config.json")
    );
    assert!(
        !unix_default_cfg
            .to_string_lossy()
            .contains("Library/Application Support")
    );

    // XDG_DATA_HOME resolves without home; unset XDG ignores platform_data_local_dir.
    let xdg_usage = resolve_usage_dir_for_platform(
        Some("/xdg/data"),
        Some(macos_app_support.clone()),
        None,
        TargetPlatform::Unix,
    )
    .expect("valid XDG_DATA_HOME resolves without home");
    assert_eq!(
        xdg_usage,
        PathBuf::from("/xdg/data")
            .join("agy-companion")
            .join("usage")
    );

    let unix_default_usage = resolve_usage_dir_for_platform(
        None,
        Some(macos_app_support),
        Some(home.clone()),
        TargetPlatform::Unix,
    )
    .expect("unix default usage dir");
    assert_eq!(
        unix_default_usage,
        home.join(".local")
            .join("share")
            .join("agy-companion")
            .join("usage")
    );
    assert!(
        !unix_default_usage
            .to_string_lossy()
            .contains("Library/Application Support")
    );
}

#[test]
fn ignores_empty_and_relative_xdg_paths_and_rejects_traversal() {
    let home = PathBuf::from("/Users/test");
    let expected_cfg = home
        .join(".config")
        .join("agy-companion")
        .join("config.json");
    let expected_usage = home
        .join(".local")
        .join("share")
        .join("agy-companion")
        .join("usage");

    // Unset, empty, whitespace, benign relative, leading-space, or Windows paths on Unix
    // are ignored per XDG spec and fall back to ~/.config & ~/.local/share.
    for ignored in [
        "",
        "   ",
        "\t\n",
        "relative/dir",
        "./xdg",
        " /tmp/xdg",
        r"C:\Users\alice\cfg",
    ] {
        let cfg = resolve_config_path_for_platform(
            None,
            Some(ignored),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .unwrap_or_else(|err| panic!("expected fallback for XDG_CONFIG_HOME='{ignored}': {err:?}"));
        assert_eq!(
            cfg, expected_cfg,
            "config fallback mismatch for '{ignored}'"
        );

        let usage = resolve_usage_dir_for_platform(
            Some(ignored),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .unwrap_or_else(|err| panic!("expected fallback for XDG_DATA_HOME='{ignored}': {err:?}"));
        assert_eq!(
            usage, expected_usage,
            "usage fallback mismatch for '{ignored}'"
        );
    }

    // '..' traversal fails closed on both absolute and relative XDG inputs.
    for bad in [
        "/tmp/xdg/../evil",
        "/var/..",
        "/../etc",
        "../escape",
        "..",
        "foo/../bar",
    ] {
        let cfg_err = resolve_config_path_for_platform(
            None,
            Some(bad),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .expect_err(&format!(
            "expected ParentDirTraversal for XDG_CONFIG_HOME='{bad}'"
        ));
        assert!(
            matches!(cfg_err, CoreError::Fs(FsError::ParentDirTraversal)),
            "unexpected error for XDG_CONFIG_HOME='{bad}': {cfg_err:?}"
        );

        let usage_err = resolve_usage_dir_for_platform(
            Some(bad),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .expect_err(&format!(
            "expected ParentDirTraversal for XDG_DATA_HOME='{bad}'"
        ));
        assert!(
            matches!(usage_err, CoreError::Fs(FsError::ParentDirTraversal)),
            "unexpected error for XDG_DATA_HOME='{bad}': {usage_err:?}"
        );
    }

    // NUL bytes fail closed on both absolute and relative XDG inputs.
    for bad_nul in ["/tmp/xdg\0evil", "rel\0evil"] {
        let cfg_err = resolve_config_path_for_platform(
            None,
            Some(bad_nul),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .expect_err(&format!(
            "expected ContainsNul for XDG_CONFIG_HOME='{bad_nul:?}'"
        ));
        assert!(
            matches!(cfg_err, CoreError::Fs(FsError::ContainsNul)),
            "unexpected error for XDG_CONFIG_HOME='{bad_nul:?}': {cfg_err:?}"
        );

        let usage_err = resolve_usage_dir_for_platform(
            Some(bad_nul),
            None,
            Some(home.clone()),
            TargetPlatform::Unix,
        )
        .expect_err(&format!(
            "expected ContainsNul for XDG_DATA_HOME='{bad_nul:?}'"
        ));
        assert!(
            matches!(usage_err, CoreError::Fs(FsError::ContainsNul)),
            "unexpected error for XDG_DATA_HOME='{bad_nul:?}': {usage_err:?}"
        );
    }

    // HomeDirUnavailable when XDG is unset/ignored and home is None.
    assert!(matches!(
        resolve_config_path_for_platform(None, None, None, None, TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_config_path_for_platform(
            None,
            Some("relative/cfg"),
            None,
            None,
            TargetPlatform::Unix
        ),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_usage_dir_for_platform(None, None, None, TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_usage_dir_for_platform(Some("./rel"), None, None, TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));
}

#[test]
fn resolves_windows_known_folders_xdg_and_userprofile_fallback() {
    let appdata = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
    let localappdata = PathBuf::from(r"C:\Users\alice\AppData\Local");
    let userprofile = PathBuf::from(r"C:\Users\alice");

    // Known folders (%APPDATA% and %LOCALAPPDATA%) resolve even when home is None.
    let win_cfg = resolve_config_path_for_platform(
        None,
        None,
        Some(appdata.clone()),
        None,
        TargetPlatform::Windows,
    )
    .expect("Windows APPDATA config path");
    assert_eq!(win_cfg, appdata.join("agy-companion").join("config.json"));

    let win_usage = resolve_usage_dir_for_platform(
        None,
        Some(localappdata.clone()),
        None,
        TargetPlatform::Windows,
    )
    .expect("Windows LOCALAPPDATA usage dir");
    assert_eq!(win_usage, localappdata.join("agy-companion").join("usage"));

    // Fallback to %USERPROFILE% when platform Known Folder is None or empty/blank.
    for missing_dir in [None, Some(PathBuf::from("")), Some(PathBuf::from("   "))] {
        let fallback_cfg = resolve_config_path_for_platform(
            None,
            None,
            missing_dir.clone(),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .expect("Windows USERPROFILE config fallback");
        assert_eq!(
            fallback_cfg,
            userprofile
                .join(".config")
                .join("agy-companion")
                .join("config.json")
        );

        let fallback_usage = resolve_usage_dir_for_platform(
            None,
            missing_dir,
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .expect("Windows USERPROFILE usage fallback");
        assert_eq!(
            fallback_usage,
            userprofile
                .join(".local")
                .join("share")
                .join("agy-companion")
                .join("usage")
        );
    }

    // HomeDirUnavailable when both Known Folder and home are None.
    assert!(matches!(
        resolve_config_path_for_platform(None, None, None, None, TargetPlatform::Windows),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_usage_dir_for_platform(None, None, None, TargetPlatform::Windows),
        Err(CoreError::HomeDirUnavailable)
    ));

    // AGY_COMPANION_CONFIG overrides Windows XDG & %APPDATA% (and short-circuits bad XDG).
    let env_cfg = resolve_config_path_for_platform(
        Some(r"D:\work\agy-config.json"),
        Some(r"C:\Users\..\Admin"),
        Some(appdata.clone()),
        Some(userprofile.clone()),
        TargetPlatform::Windows,
    )
    .expect("AGY_COMPANION_CONFIG overrides Windows XDG and APPDATA");
    assert_eq!(env_cfg, PathBuf::from(r"D:\work\agy-config.json"));

    // Invalid backslash traversal in AGY_COMPANION_CONFIG fails closed on Windows.
    let bad_env_cfg = resolve_config_path_for_platform(
        Some(r"C:\Users\alice\..\evil.json"),
        Some(r"C:\Users\alice\xdg"),
        Some(appdata.clone()),
        Some(userprofile.clone()),
        TargetPlatform::Windows,
    )
    .expect_err("Windows backslash traversal in env override rejected");
    assert!(matches!(
        bad_env_cfg,
        CoreError::Fs(FsError::ParentDirTraversal)
    ));

    // Valid absolute Windows XDG values (drive-rooted, lowercase drive, forward-slash drive,
    // UNC including UTF-8, verbatim, benign dotted segments) override %APPDATA% / %LOCALAPPDATA%.
    for valid_xdg in [
        r"C:\Users\alice\xdg",
        r"c:\foo",
        "D:/Users/alice/xdg",
        r"\\server\share\xdg",
        "//server/share/xdg",
        r"\\é\ø",
        r"\\?\C:\Users\alice\xdg",
        r"\\?\c:\",
        r"\\?\UNC\server\share\xdg",
        r"\\?\UNC\é\ø",
        r"C:\Users\my..dir",
        r"C:\Users\...",
    ] {
        let xdg_cfg = resolve_config_path_for_platform(
            None,
            Some(valid_xdg),
            Some(appdata.clone()),
            None,
            TargetPlatform::Windows,
        )
        .unwrap_or_else(|err| {
            panic!("valid Windows XDG_CONFIG_HOME '{valid_xdg}' failed: {err:?}")
        });
        assert_eq!(
            xdg_cfg,
            PathBuf::from(valid_xdg)
                .join("agy-companion")
                .join("config.json")
        );

        let xdg_usage = resolve_usage_dir_for_platform(
            Some(valid_xdg),
            Some(localappdata.clone()),
            None,
            TargetPlatform::Windows,
        )
        .unwrap_or_else(|err| panic!("valid Windows XDG_DATA_HOME '{valid_xdg}' failed: {err:?}"));
        assert_eq!(
            xdg_usage,
            PathBuf::from(valid_xdg).join("agy-companion").join("usage")
        );
    }

    // Non-absolute Windows XDG values fall back to %APPDATA% / %LOCALAPPDATA%.
    for ignored_win_xdg in [
        "",
        "   ",
        r"relative\dir",
        r".\cfg",
        "C:relative",
        r"\rooted",
        "/unix/path",
        r"\\",
        r"\\server",
        r"\\server\",
        r"\\server\.",
        r"\\server\?",
        r"\\ . \share",
        r"\\ ? \share",
        r"\\.\COM1",
        r"\\.\pipe\foo",
        "//./COM1",
        r"\\?\COM1",
        r"\\?\C:/foo",
        r"\\?\UNC\server\",
        r"\\?\UNC\server\.",
        r"\\?\UNC\server\?",
        r"\\?\UNC\ . \share",
        "\\\\?\\é\\foo",
        "é:\\foo",
        "C:é",
        "é:",
        "🔥:\\foo",
        r" C:\Users\alice\xdg",
    ] {
        let cfg = resolve_config_path_for_platform(
            None,
            Some(ignored_win_xdg),
            Some(appdata.clone()),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .unwrap_or_else(|err| {
            panic!(
                "expected APPDATA fallback for Windows XDG_CONFIG_HOME='{ignored_win_xdg}': {err:?}"
            )
        });
        assert_eq!(
            cfg,
            appdata.join("agy-companion").join("config.json"),
            "Windows config fallback mismatch for '{ignored_win_xdg}'"
        );

        let usage = resolve_usage_dir_for_platform(
            Some(ignored_win_xdg),
            Some(localappdata.clone()),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .unwrap_or_else(|err| {
            panic!(
                "expected LOCALAPPDATA fallback for Windows XDG_DATA_HOME='{ignored_win_xdg}': {err:?}"
            )
        });
        assert_eq!(
            usage,
            localappdata.join("agy-companion").join("usage"),
            "Windows usage fallback mismatch for '{ignored_win_xdg}'"
        );
    }

    // Windows traversal payloads fail closed even when tests run on macOS/Linux.
    for bad_win_xdg in [
        r"C:\Users\alice\..\evil",
        "C:/Users/alice/../evil",
        r"C:\a\b\..",
        r"C:..\evil",
        "C:..",
        r"..\escape",
        r"\\server\share\..\evil",
        r"\\?\C:\Users\..\Admin",
    ] {
        let cfg_err = resolve_config_path_for_platform(
            None,
            Some(bad_win_xdg),
            Some(appdata.clone()),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .expect_err(&format!(
            "expected ParentDirTraversal for Windows XDG_CONFIG_HOME='{bad_win_xdg}'"
        ));
        assert!(
            matches!(cfg_err, CoreError::Fs(FsError::ParentDirTraversal)),
            "unexpected error for '{bad_win_xdg}': {cfg_err:?}"
        );

        let usage_err = resolve_usage_dir_for_platform(
            Some(bad_win_xdg),
            Some(localappdata.clone()),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        )
        .expect_err(&format!(
            "expected ParentDirTraversal for Windows XDG_DATA_HOME='{bad_win_xdg}'"
        ));
        assert!(
            matches!(usage_err, CoreError::Fs(FsError::ParentDirTraversal)),
            "unexpected error for '{bad_win_xdg}': {usage_err:?}"
        );
    }

    // Windows NUL payload fails closed with ContainsNul.
    let win_nul = "C:\\Users\\alice\\xdg\0bad";
    assert!(matches!(
        resolve_config_path_for_platform(
            None,
            Some(win_nul),
            Some(appdata),
            Some(userprofile.clone()),
            TargetPlatform::Windows,
        ),
        Err(CoreError::Fs(FsError::ContainsNul))
    ));
    assert!(matches!(
        resolve_usage_dir_for_platform(
            Some(win_nul),
            Some(localappdata),
            Some(userprofile),
            TargetPlatform::Windows,
        ),
        Err(CoreError::Fs(FsError::ContainsNul))
    ));
}

#[test]
fn rejects_empty_whitespace_traversal_and_nul_in_home_and_known_folders() {
    let valid_win_home = PathBuf::from(r"C:\Users\alice");

    // 1. Empty and whitespace-only home -> HomeDirUnavailable on both Unix & Windows
    //    and via public resolve_config_path / resolve_usage_dir wrappers.
    for blank in ["", "   ", "\t\n"] {
        let blank_home = Some(PathBuf::from(blank));

        for platform in [TargetPlatform::Unix, TargetPlatform::Windows] {
            let cfg_err =
                resolve_config_path_for_platform(None, None, None, blank_home.clone(), platform)
                    .unwrap_err();
            assert!(
                matches!(cfg_err, CoreError::HomeDirUnavailable),
                "expected HomeDirUnavailable for {platform:?} config home='{blank}', got {cfg_err:?}"
            );

            let usage_err =
                resolve_usage_dir_for_platform(None, None, blank_home.clone(), platform)
                    .unwrap_err();
            assert!(
                matches!(usage_err, CoreError::HomeDirUnavailable),
                "expected HomeDirUnavailable for {platform:?} usage home='{blank}', got {usage_err:?}"
            );
        }

        let pub_cfg_err = resolve_config_path(None, blank_home.clone()).unwrap_err();
        assert!(
            matches!(pub_cfg_err, CoreError::HomeDirUnavailable),
            "expected HomeDirUnavailable for public resolve_config_path home='{blank}', got {pub_cfg_err:?}"
        );

        let pub_usage_err = resolve_usage_dir(blank_home).unwrap_err();
        assert!(
            matches!(pub_usage_err, CoreError::HomeDirUnavailable),
            "expected HomeDirUnavailable for public resolve_usage_dir home='{blank}', got {pub_usage_err:?}"
        );
    }

    // 2. Traversal and NUL in home fail closed on Unix (and public wrappers).
    for (bad_unix_home, is_nul) in [
        ("/Users/alice/../evil", false),
        ("/Users/alice\0evil", true),
    ] {
        let bad_home = Some(PathBuf::from(bad_unix_home));
        let check = |err: CoreError, label: &str| {
            if is_nul {
                assert!(
                    matches!(err, CoreError::Fs(FsError::ContainsNul)),
                    "expected ContainsNul for {label}, got {err:?}"
                );
            } else {
                assert!(
                    matches!(err, CoreError::Fs(FsError::ParentDirTraversal)),
                    "expected ParentDirTraversal for {label}, got {err:?}"
                );
            }
        };

        check(
            resolve_config_path_for_platform(
                None,
                None,
                None,
                bad_home.clone(),
                TargetPlatform::Unix,
            )
            .unwrap_err(),
            "Unix config home",
        );
        check(
            resolve_usage_dir_for_platform(None, None, bad_home.clone(), TargetPlatform::Unix)
                .unwrap_err(),
            "Unix usage home",
        );
        check(
            resolve_config_path(None, bad_home.clone()).unwrap_err(),
            "public resolve_config_path home",
        );
        check(
            resolve_usage_dir(bad_home).unwrap_err(),
            "public resolve_usage_dir home",
        );
    }

    // 3. Traversal and NUL in Windows home fail closed.
    for (bad_win_home, is_nul) in [
        (r"C:\Users\..\evil", false),
        ("C:\\Users\\alice\0evil", true),
    ] {
        let bad_home = Some(PathBuf::from(bad_win_home));
        let cfg_err = resolve_config_path_for_platform(
            None,
            None,
            None,
            bad_home.clone(),
            TargetPlatform::Windows,
        )
        .unwrap_err();
        let usage_err =
            resolve_usage_dir_for_platform(None, None, bad_home, TargetPlatform::Windows)
                .unwrap_err();
        if is_nul {
            assert!(matches!(cfg_err, CoreError::Fs(FsError::ContainsNul)));
            assert!(matches!(usage_err, CoreError::Fs(FsError::ContainsNul)));
        } else {
            assert!(matches!(
                cfg_err,
                CoreError::Fs(FsError::ParentDirTraversal)
            ));
            assert!(matches!(
                usage_err,
                CoreError::Fs(FsError::ParentDirTraversal)
            ));
        }
    }

    // 4. Traversal and NUL in Windows platform_config_dir / platform_data_local_dir fail closed
    //    even when a valid home fallback is present.
    for (bad_known_folder, is_nul) in [
        (r"C:\Users\..\evil", false),
        ("C:\\Users\\alice\0evil", true),
    ] {
        let bad_dir = Some(PathBuf::from(bad_known_folder));
        let cfg_err = resolve_config_path_for_platform(
            None,
            None,
            bad_dir.clone(),
            Some(valid_win_home.clone()),
            TargetPlatform::Windows,
        )
        .unwrap_err();
        let usage_err = resolve_usage_dir_for_platform(
            None,
            bad_dir,
            Some(valid_win_home.clone()),
            TargetPlatform::Windows,
        )
        .unwrap_err();
        if is_nul {
            assert!(matches!(cfg_err, CoreError::Fs(FsError::ContainsNul)));
            assert!(matches!(usage_err, CoreError::Fs(FsError::ContainsNul)));
        } else {
            assert!(matches!(
                cfg_err,
                CoreError::Fs(FsError::ParentDirTraversal)
            ));
            assert!(matches!(
                usage_err,
                CoreError::Fs(FsError::ParentDirTraversal)
            ));
        }
    }
}

#[test]
fn resolves_data_dir_and_plugins_dir_with_s6_precedence() {
    // Unix XDG_DATA_HOME precedence & fallback (no macOS Library/Application Support drift).
    let unix_xdg = resolve_data_dir_for_platform(
        Some("/tmp/xdg-data"),
        Some(PathBuf::from("/Users/test/Library/Application Support")),
        Some(PathBuf::from("/Users/test")),
        TargetPlatform::Unix,
    )
    .expect("unix xdg data dir");
    assert_eq!(unix_xdg, PathBuf::from("/tmp/xdg-data/agy-companion"));

    let unix_default = resolve_data_dir_for_platform(
        Some("relative/path"),
        Some(PathBuf::from("/Users/test/Library/Application Support")),
        Some(PathBuf::from("/Users/test")),
        TargetPlatform::Unix,
    )
    .expect("unix relative xdg falls back to ~/.local/share");
    assert_eq!(
        unix_default,
        PathBuf::from("/Users/test/.local/share/agy-companion")
    );

    let unix_blank = resolve_data_dir_for_platform(
        Some("   "),
        None,
        Some(PathBuf::from("/Users/test")),
        TargetPlatform::Unix,
    )
    .expect("blank xdg falls back");
    assert_eq!(
        unix_blank,
        PathBuf::from("/Users/test/.local/share/agy-companion")
    );

    // Windows precedence: XDG_DATA_HOME -> %LOCALAPPDATA% -> %USERPROFILE%\.local\share.
    let win_xdg = resolve_data_dir_for_platform(
        Some(r"C:\XdgData"),
        Some(PathBuf::from(r"C:\Users\Alice\AppData\Local")),
        Some(PathBuf::from(r"C:\Users\Alice")),
        TargetPlatform::Windows,
    )
    .expect("windows xdg data dir");
    assert_eq!(win_xdg, PathBuf::from(r"C:\XdgData").join("agy-companion"));

    let win_local = resolve_data_dir_for_platform(
        None,
        Some(PathBuf::from(r"C:\Users\Alice\AppData\Local")),
        Some(PathBuf::from(r"C:\Users\Alice")),
        TargetPlatform::Windows,
    )
    .expect("windows localappdata");
    assert_eq!(
        win_local,
        PathBuf::from(r"C:\Users\Alice\AppData\Local").join("agy-companion")
    );

    let win_home = resolve_data_dir_for_platform(
        None,
        None,
        Some(PathBuf::from(r"C:\Users\Alice")),
        TargetPlatform::Windows,
    )
    .expect("windows home fallback");
    assert_eq!(
        win_home,
        PathBuf::from(r"C:\Users\Alice")
            .join(".local")
            .join("share")
            .join("agy-companion")
    );

    // Fail-closed traversal / NUL / missing home checks.
    assert!(matches!(
        resolve_data_dir_for_platform(
            Some("/tmp/../escape"),
            None,
            Some(PathBuf::from("/Users/test")),
            TargetPlatform::Unix,
        ),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
    assert!(matches!(
        resolve_data_dir_for_platform(
            Some("/tmp/bad\0data"),
            None,
            Some(PathBuf::from("/Users/test")),
            TargetPlatform::Unix,
        ),
        Err(CoreError::Fs(FsError::ContainsNul))
    ));
    assert!(matches!(
        resolve_data_dir_for_platform(None, None, None, TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));

    // Parity between default_usage_dir() and default_data_dir().join("usage").
    if let (Ok(data_dir), Ok(usage_dir)) = (default_data_dir(), default_usage_dir()) {
        assert_eq!(usage_dir, data_dir.join("usage"));
    }
    let resolved_data =
        resolve_data_dir(Some(PathBuf::from("/Users/test"))).expect("resolve_data_dir");
    let resolved_usage =
        resolve_usage_dir(Some(PathBuf::from("/Users/test"))).expect("resolve_usage_dir");
    assert_eq!(resolved_usage, resolved_data.join("usage"));

    // Plugins dir resolution on Unix & Windows + fail-closed checks.
    assert_eq!(
        resolve_plugins_dir_for_platform(Some(PathBuf::from("/Users/test")), TargetPlatform::Unix)
            .expect("unix plugins dir"),
        PathBuf::from("/Users/test/.gemini/config/plugins")
    );
    assert_eq!(
        resolve_plugins_dir_for_platform(
            Some(PathBuf::from(r"C:\Users\Alice")),
            TargetPlatform::Windows
        )
        .expect("windows plugins dir"),
        PathBuf::from(r"C:\Users\Alice")
            .join(".gemini")
            .join("config")
            .join("plugins")
    );
    assert_eq!(
        resolve_plugins_dir(Some(PathBuf::from("/Users/test"))).expect("resolve_plugins_dir"),
        PathBuf::from("/Users/test/.gemini/config/plugins")
    );
    assert!(matches!(
        resolve_plugins_dir_for_platform(None, TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_plugins_dir_for_platform(Some(PathBuf::from("   ")), TargetPlatform::Unix),
        Err(CoreError::HomeDirUnavailable)
    ));
    assert!(matches!(
        resolve_plugins_dir_for_platform(
            Some(PathBuf::from("/Users/../escape")),
            TargetPlatform::Unix
        ),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
}

#[test]
fn enabled_models_and_launcher_auto_start_defaults_dedup_validation_and_roundtrip() {
    // Legacy v1 JSON omitting enabled_models and launcher_auto_start loads defaults.
    let legacy_json = r#"{
        "schema_version": 1,
        "proxy": { "host": "127.0.0.1", "port": 24141 },
        "providers": { "gemini": { "default_model": "gemini-4-hydrogen" } }
    }"#;
    let legacy = Config::from_json_str(legacy_json, Path::new("legacy.json")).unwrap();
    assert_eq!(
        legacy.providers.gemini.enabled_models,
        default_enabled_gemini_models()
    );
    assert_eq!(legacy.launcher_auto_start, None);
    let redacted = legacy.redacted_with_auth(None, None, None);
    assert_eq!(
        redacted.providers.gemini.enabled_models,
        default_enabled_gemini_models()
    );
    assert_eq!(redacted.launcher_auto_start, None);

    // Deduplicates preserving order and supports launcher_auto_start = true / false / null.
    let dedup_json = r#"{
        "schema_version": 1,
        "launcher_auto_start": false,
        "providers": {
            "gemini": {
                "enabled_models": ["gemini-4-neon", "gemini-4-carbon", "gemini-4-neon"]
            }
        }
    }"#;
    let dedup_cfg = Config::from_json_str(dedup_json, Path::new("dedup.json")).unwrap();
    assert_eq!(
        dedup_cfg.providers.gemini.enabled_models,
        vec!["gemini-4-neon".to_string(), "gemini-4-carbon".to_string()]
    );
    assert_eq!(dedup_cfg.launcher_auto_start, Some(false));
    assert_eq!(
        dedup_cfg
            .redacted_with_auth(None, None, None)
            .launcher_auto_start,
        Some(false)
    );

    // Empty enabled_models is allowed and round-trips through save_secure / load_or_default.
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let mut roundtrip = Config::default();
    roundtrip.providers.gemini.enabled_models = Vec::new();
    roundtrip.launcher_auto_start = Some(true);
    roundtrip.save_secure(&path).unwrap();
    let reloaded = Config::load_or_default(&path).unwrap();
    assert!(reloaded.providers.gemini.enabled_models.is_empty());
    assert_eq!(reloaded.launcher_auto_start, Some(true));

    // Invalid model in enabled_models fails closed; malformed launcher_auto_start yields ParseConfig.
    let bad_model_json = r#"{
        "schema_version": 1,
        "providers": { "gemini": { "enabled_models": ["gemini-4-carbon", "gemini-2.5-pro"] } }
    }"#;
    assert!(matches!(
        Config::from_json_str(bad_model_json, Path::new("bad.json")),
        Err(CoreError::InvalidModel { .. })
    ));
    let bad_flag_json = r#"{ "schema_version": 1, "launcher_auto_start": "yes" }"#;
    assert!(matches!(
        Config::from_json_str(bad_flag_json, Path::new("bad.json")),
        Err(CoreError::ParseConfig { .. })
    ));

    // Config::validate also rejects invalid enabled_models set directly on struct.
    let mut direct = Config::default();
    direct.providers.gemini.enabled_models = vec!["../evil".to_string()];
    assert!(matches!(
        direct.validate(),
        Err(CoreError::InvalidModel { .. })
    ));
}

#[test]
fn apply_patch_updates_enabled_models_and_launcher_auto_start_transactionally() {
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            opencode_go: None,
            gemini: Some(GeminiConfigPatch {
                enabled_models: Some(vec![
                    "  gemini-4-argon  ".to_string(),
                    "gemini-4-carbon".to_string(),
                    "gemini-4-argon".to_string(),
                ]),
                ..Default::default()
            }),
            codex: None,
            ollama: None,
            ollama_local: None,
            openrouter: None,
        }),
        launcher_auto_start: Some(Some(false)),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        cfg.providers.gemini.enabled_models,
        vec!["gemini-4-argon".to_string(), "gemini-4-carbon".to_string()]
    );
    assert_eq!(cfg.launcher_auto_start, Some(false));

    // Empty enabled_models clears the list; launcher_auto_start: None leaves it unchanged.
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            opencode_go: None,
            gemini: Some(GeminiConfigPatch {
                enabled_models: Some(Vec::new()),
                ..Default::default()
            }),
            codex: None,
            ollama: None,
            ollama_local: None,
            openrouter: None,
        }),
        launcher_auto_start: None,
        ..Default::default()
    })
    .unwrap();
    assert!(cfg.providers.gemini.enabled_models.is_empty());
    assert_eq!(cfg.launcher_auto_start, Some(false));

    // Invalid model in patch rolls back completely (including launcher_auto_start).
    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                opencode_go: None,
                gemini: Some(GeminiConfigPatch {
                    enabled_models: Some(vec!["gemini-2.5-pro".to_string()]),
                    ..Default::default()
                }),
                codex: None,
                ollama: None,
                ollama_local: None,
                openrouter: None,
            }),
            launcher_auto_start: Some(Some(true)),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidModel { .. }));
    assert_eq!(cfg, before);
}

#[test]
fn codex_config_defaults_additive_v1_load_validation_and_transactional_patch() {
    let def = Config::default();
    assert_eq!(def.providers.codex.base_url, DEFAULT_CODEX_BASE_URL);
    assert_eq!(def.providers.codex.default_model, DEFAULT_CODEX_MODEL);
    assert_eq!(
        def.providers.codex.enabled_models,
        default_enabled_codex_models()
    );
    assert_eq!(def.providers.codex.timeout_secs, DEFAULT_TIMEOUT_SECS);
    def.validate().expect("default codex config validates");

    // Existing v1 JSON omitting `providers.codex` loads Codex defaults seamlessly.
    let v1_without_codex = r#"{
        "schema_version": 1,
        "proxy": { "host": "127.0.0.1", "port": 24141 },
        "providers": { "gemini": { "default_model": "gemini-4-hydrogen" } }
    }"#;
    let loaded = Config::from_json_str(v1_without_codex, Path::new("v1-no-codex.json")).unwrap();
    assert_eq!(loaded.providers.codex, CodexConfig::default());

    // Deduplicates codex enabled_models and supports empty pause.
    let with_codex = r#"{
        "schema_version": 1,
        "providers": {
            "codex": {
                "base_url": "https://chatgpt.com/backend-api/codex",
                "default_model": "gpt-6.2-astra",
                "enabled_models": ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.2-sol"],
                "timeout_secs": 300
            }
        }
    }"#;
    let parsed = Config::from_json_str(with_codex, Path::new("codex.json")).unwrap();
    assert_eq!(parsed.providers.codex.default_model, "gpt-6.2-astra");
    assert_eq!(
        parsed.providers.codex.enabled_models,
        vec!["gpt-6.2-sol".to_string(), "gpt-6.2-astra".to_string()]
    );
    assert_eq!(parsed.providers.codex.timeout_secs, 300);

    // Validation rejects zero timeout, non-HTTPS remote base_url (S3), and Gemini collision.
    let mut bad_timeout = Config::default();
    bad_timeout.providers.codex.timeout_secs = 0;
    assert!(matches!(
        bad_timeout.validate(),
        Err(CoreError::InvalidTimeout)
    ));

    let mut bad_url = Config::default();
    bad_url.providers.codex.base_url = "http://chatgpt.com/backend-api/codex".to_string();
    assert!(matches!(
        bad_url.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut gemini_collision = Config::default();
    gemini_collision.providers.codex.default_model = "gemini-4-hydrogen".to_string();
    assert!(matches!(
        gemini_collision.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    // Transactional Codex patch applies cleanly and rolls back on failure.
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            opencode_go: None,
            gemini: None,
            codex: Some(CodexConfigPatch {
                base_url: Some("  http://127.0.0.1:18080/codex  ".to_string()),
                default_model: Some("  gpt-6.2-astra  ".to_string()),
                enabled_models: Some(vec![
                    "  gpt-6-luna  ".to_string(),
                    "gpt-6.2-astra".to_string(),
                    "gpt-6-luna".to_string(),
                ]),
                timeout_secs: Some(120),
            }),
            ollama: None,
            ollama_local: None,
            openrouter: None,
        }),
        ..Default::default()
    })
    .expect("valid codex patch succeeds");
    assert_eq!(cfg.providers.codex.base_url, "http://127.0.0.1:18080/codex");
    assert_eq!(cfg.providers.codex.default_model, "gpt-6.2-astra");
    assert_eq!(
        cfg.providers.codex.enabled_models,
        vec!["gpt-6-luna".to_string(), "gpt-6.2-astra".to_string()]
    );
    assert_eq!(cfg.providers.codex.timeout_secs, 120);

    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                opencode_go: None,
                gemini: Some(GeminiConfigPatch {
                    timeout_secs: Some(300),
                    ..Default::default()
                }),
                codex: Some(CodexConfigPatch {
                    enabled_models: Some(vec!["gemini-4-carbon".to_string()]),
                    ..Default::default()
                }),
                ollama: None,
                ollama_local: None,
                openrouter: None,
            }),
            ..Default::default()
        })
        .expect_err("gemini collision in codex patch must fail");
    assert!(matches!(err, CoreError::InvalidModel { .. }));
    assert_eq!(cfg, before, "failed codex patch must roll back completely");
}

#[test]
fn ollama_config_defaults_additive_v1_load_validation_and_transactional_patch() {
    let def = Config::default();
    assert_eq!(def.providers.ollama.base_url, DEFAULT_OLLAMA_BASE_URL);
    assert_eq!(def.providers.ollama.default_model, DEFAULT_OLLAMA_MODEL);
    assert_eq!(
        def.providers.ollama.enabled_models,
        default_enabled_ollama_models()
    );
    assert_eq!(def.providers.ollama.timeout_secs, DEFAULT_TIMEOUT_SECS);
    def.validate().expect("default ollama config validates");

    // Existing v1 JSON omitting `providers.ollama` loads Ollama defaults seamlessly.
    let v1_without_ollama = r#"{
        "schema_version": 1,
        "proxy": { "host": "127.0.0.1", "port": 24141 },
        "providers": { "gemini": { "default_model": "gemini-4-hydrogen" } }
    }"#;
    let loaded = Config::from_json_str(v1_without_ollama, Path::new("v1-no-ollama.json")).unwrap();
    assert_eq!(loaded.providers.ollama, OllamaConfig::default());

    // Deduplicates ollama enabled_models (allowing colon tags), supports empty pause,
    // and scrubs rogue `api_key` on save_secure (S2).
    let with_ollama = r#"{
        "schema_version": 1,
        "providers": {
            "ollama": {
                "api_key": "sk-ollama-rogue-field-ignored",
                "base_url": "https://ollama.com",
                "default_model": "gemma4:31b",
                "enabled_models": ["gemma4:31b", "gpt-oss:120b", "gemma4:31b"],
                "timeout_secs": 300
            }
        }
    }"#;
    let parsed = Config::from_json_str(with_ollama, Path::new("ollama.json")).unwrap();
    assert_eq!(parsed.providers.ollama.default_model, "gemma4:31b");
    assert_eq!(
        parsed.providers.ollama.enabled_models,
        vec!["gemma4:31b".to_string(), "gpt-oss:120b".to_string()]
    );
    assert_eq!(parsed.providers.ollama.timeout_secs, 300);

    let tmp = TempDir::new().unwrap();
    let saved_path = tmp.path().join("config.json");
    parsed.save_secure(&saved_path).unwrap();
    let saved_raw = fs::read_to_string(&saved_path).unwrap();
    assert!(!saved_raw.contains("api_key"));
    assert!(!saved_raw.contains("rogue-field-ignored"));

    let empty_enabled = r#"{
        "schema_version": 1,
        "providers": { "ollama": { "enabled_models": [] } }
    }"#;
    let paused = Config::from_json_str(empty_enabled, Path::new("paused.json")).unwrap();
    assert!(paused.providers.ollama.enabled_models.is_empty());

    // Validation rejects zero timeout, non-HTTPS remote base_url (S3), allows loopback HTTP,
    // and rejects invalid/Gemini/Codex-colliding models.
    let mut bad_timeout = Config::default();
    bad_timeout.providers.ollama.timeout_secs = 0;
    assert!(matches!(
        bad_timeout.validate(),
        Err(CoreError::InvalidTimeout)
    ));

    let mut bad_url = Config::default();
    bad_url.providers.ollama.base_url = "http://ollama.com".to_string();
    assert!(matches!(
        bad_url.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut loopback_http = Config::default();
    loopback_http.providers.ollama.base_url = "http://127.0.0.1:11434".to_string();
    loopback_http
        .validate()
        .expect("loopback HTTP allowed per S3");

    for bad_model in ["gemini-4-hydrogen", "gpt-6.2-sol", "gemma4:", "a:b:c"] {
        let mut bad = Config::default();
        bad.providers.ollama.default_model = bad_model.to_string();
        assert!(
            matches!(bad.validate(), Err(CoreError::InvalidModel { .. })),
            "expected InvalidModel for '{bad_model}'"
        );
    }

    // Transactional Ollama patch trims fields and rolls back completely on failure.
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            opencode_go: None,
            gemini: None,
            codex: None,
            ollama: Some(OllamaConfigPatch {
                base_url: Some("  http://127.0.0.1:11434  ".to_string()),
                default_model: Some("  gpt-oss:120b  ".to_string()),
                enabled_models: Some(vec![
                    "  gemma4:31b  ".to_string(),
                    "gpt-oss:120b".to_string(),
                    "gemma4:31b".to_string(),
                ]),
                timeout_secs: Some(120),
            }),
            ollama_local: None,
            openrouter: None,
        }),
        ..Default::default()
    })
    .expect("valid ollama patch succeeds");
    assert_eq!(cfg.providers.ollama.base_url, "http://127.0.0.1:11434");
    assert_eq!(cfg.providers.ollama.default_model, "gpt-oss:120b");
    assert_eq!(
        cfg.providers.ollama.enabled_models,
        vec!["gemma4:31b".to_string(), "gpt-oss:120b".to_string()]
    );
    assert_eq!(cfg.providers.ollama.timeout_secs, 120);

    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                opencode_go: None,
                gemini: Some(GeminiConfigPatch {
                    timeout_secs: Some(300),
                    ..Default::default()
                }),
                codex: None,
                ollama: Some(OllamaConfigPatch {
                    enabled_models: Some(vec!["gemini-4-carbon".to_string()]),
                    ..Default::default()
                }),
                ollama_local: None,
                openrouter: None,
            }),
            ..Default::default()
        })
        .expect_err("gemini collision in ollama patch must fail");
    assert!(matches!(err, CoreError::InvalidModel { .. }));
    assert_eq!(cfg, before, "failed ollama patch must roll back completely");
}

#[test]
fn openrouter_config_defaults_default_omission_pause_validation_and_transactional_patch() {
    let def = Config::default();
    assert_eq!(
        def.providers.openrouter.base_url,
        DEFAULT_OPENROUTER_BASE_URL
    );
    assert_eq!(
        def.providers.openrouter.enabled_models,
        default_enabled_openrouter_models()
    );
    assert_eq!(def.providers.openrouter.timeout_secs, DEFAULT_TIMEOUT_SECS);
    assert!(!def.providers.openrouter.zdr_only);
    assert!(def.providers.openrouter.is_default());
    def.validate().expect("default openrouter config validates");

    // Default OpenRouterConfig is omitted from serialized config.json
    let def_val = serde_json::to_value(&def).expect("serialize default config");
    assert!(
        def_val["providers"].get("openrouter").is_none(),
        "default openrouter config must be omitted from config.json: {def_val}"
    );

    // Existing v1 JSON omitting `providers.openrouter` loads defaults seamlessly; unknown fields tolerated (forward-compat)
    let v1_without_or = r#"{
        "schema_version": 1,
        "proxy": { "host": "127.0.0.1", "port": 24141 },
        "providers": { "openrouter": { "future_field": true } }
    }"#;
    let loaded = Config::from_json_str(v1_without_or, Path::new("v1-no-or.json")).unwrap();
    assert_eq!(loaded.providers.openrouter, OpenRouterConfig::default());

    // Explicit `enabled_models: []` is non-destructive pause (is_default() == false, preserved across save/load)
    let paused_json = r#"{
        "schema_version": 1,
        "providers": { "openrouter": { "enabled_models": [] } }
    }"#;
    let paused = Config::from_json_str(paused_json, Path::new("or-paused.json")).unwrap();
    assert!(paused.providers.openrouter.enabled_models.is_empty());
    assert!(!paused.providers.openrouter.is_default());
    let paused_val = serde_json::to_value(&paused).unwrap();
    assert_eq!(
        paused_val["providers"]["openrouter"]["enabled_models"],
        serde_json::json!([])
    );

    // Deduplicates enabled_models preserving order, rejects > 64 models, rejects non-HTTPS remote URLs, allows loopback HTTP
    let with_or = r#"{
        "schema_version": 1,
        "providers": {
            "openrouter": {
                "api_key": "sk-or-v1-rogue-field-ignored",
                "base_url": "https://openrouter.ai/api/v1",
                "enabled_models": ["openai/gpt-5.4", "anthropic/claude-sonnet-4.6", "openai/gpt-5.4"],
                "timeout_secs": 300
            }
        }
    }"#;
    let parsed = Config::from_json_str(with_or, Path::new("or.json")).unwrap();
    assert_eq!(
        parsed.providers.openrouter.enabled_models,
        vec![
            "openai/gpt-5.4".to_string(),
            "anthropic/claude-sonnet-4.6".to_string()
        ]
    );
    assert_eq!(parsed.providers.openrouter.timeout_secs, 300);

    let mut bad_timeout = Config::default();
    bad_timeout.providers.openrouter.timeout_secs = 0;
    assert!(matches!(
        bad_timeout.validate(),
        Err(CoreError::InvalidTimeout)
    ));

    let mut bad_url = Config::default();
    bad_url.providers.openrouter.base_url = "http://openrouter.ai/api/v1".to_string();
    assert!(matches!(
        bad_url.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut ipv6_http = Config::default();
    ipv6_http.providers.openrouter.base_url = "http://[::1]:8080/api/v1".to_string();
    assert!(matches!(
        ipv6_http.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut loopback_http = Config::default();
    loopback_http.providers.openrouter.base_url = "http://127.0.0.1:8080/api/v1".to_string();
    loopback_http
        .validate()
        .expect("127.0.0.1 HTTP allowed per S3");

    let mut over_cap = Config::default();
    over_cap.providers.openrouter.enabled_models = (0..=MAX_OPENROUTER_ENABLED_MODELS)
        .map(|i| format!("org/model-{i}"))
        .collect();
    assert!(matches!(
        over_cap.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    // Explicit `zdr_only: true` marks config non-default, serializes cleanly, and round-trips
    let zdr_json = r#"{
        "schema_version": 1,
        "providers": { "openrouter": { "zdr_only": true } }
    }"#;
    let zdr_cfg = Config::from_json_str(zdr_json, Path::new("or-zdr.json")).unwrap();
    assert!(zdr_cfg.providers.openrouter.zdr_only);
    assert!(!zdr_cfg.providers.openrouter.is_default());
    let zdr_val = serde_json::to_value(&zdr_cfg).unwrap();
    assert_eq!(zdr_val["providers"]["openrouter"]["zdr_only"], true);
    let zdr_redacted = zdr_cfg.redacted_with_all_auth(None, None, None, None);
    assert!(zdr_redacted.providers.openrouter.zdr_only);
    assert!(!zdr_redacted.providers.openrouter.is_default());

    // Transactional patch trims fields and rolls back completely on failure
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            openrouter: Some(OpenRouterConfigPatch {
                base_url: Some("  http://localhost:9090/api/v1  ".to_string()),
                enabled_models: Some(vec![
                    "  openai/o3-mini-high  ".to_string(),
                    "meta-llama/llama-4-maverick:free".to_string(),
                    "openai/o3-mini-high".to_string(),
                ]),
                timeout_secs: Some(180),
                zdr_only: Some(true),
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("valid openrouter patch succeeds");
    assert_eq!(
        cfg.providers.openrouter.base_url,
        "http://localhost:9090/api/v1"
    );
    assert_eq!(
        cfg.providers.openrouter.enabled_models,
        vec![
            "openai/o3-mini-high".to_string(),
            "meta-llama/llama-4-maverick:free".to_string()
        ]
    );
    assert_eq!(cfg.providers.openrouter.timeout_secs, 180);
    assert!(cfg.providers.openrouter.zdr_only);

    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                gemini: Some(GeminiConfigPatch {
                    timeout_secs: Some(300),
                    ..Default::default()
                }),
                openrouter: Some(OpenRouterConfigPatch {
                    enabled_models: Some(vec!["invalid-no-slash".to_string()]),
                    zdr_only: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect_err("invalid openrouter model must fail");
    assert!(matches!(err, CoreError::InvalidModel { .. }));
    assert_eq!(
        cfg, before,
        "failed openrouter patch must roll back completely"
    );
}

#[test]
fn opencode_go_config_defaults_validation_and_transactional_patch() {
    let def = Config::default();
    assert_eq!(
        def.providers.opencode_go.base_url,
        crate::opencode_go::DEFAULT_OPENCODE_GO_BASE_URL
    );
    assert_eq!(
        def.providers.opencode_go.enabled_models,
        crate::opencode_go::default_enabled_opencode_go_models()
    );
    assert_eq!(def.providers.opencode_go.timeout_secs, DEFAULT_TIMEOUT_SECS);
    assert!(def.providers.opencode_go.is_default());
    def.validate()
        .expect("default opencode_go config validates");

    // Default OpenCodeGoConfig is omitted from serialized config.json
    let def_val = serde_json::to_value(&def).expect("serialize default config");
    assert!(
        def_val["providers"].get("opencode_go").is_none(),
        "default opencode_go config must be omitted from config.json: {def_val}"
    );

    // Existing v1 JSON omitting `providers.opencode_go` or carrying unknown fields loads defaults
    let v1_with_future = r#"{
        "schema_version": 1,
        "proxy": { "host": "127.0.0.1", "port": 24141 },
        "providers": { "opencode_go": { "future_field": true } }
    }"#;
    let loaded = Config::from_json_str(v1_with_future, Path::new("v1-ocgo.json")).unwrap();
    assert_eq!(loaded.providers.opencode_go, OpenCodeGoConfig::default());

    // Explicit `enabled_models: []` is non-destructive pause (is_default() == false, preserved across save/load)
    let paused_json = r#"{
        "schema_version": 1,
        "providers": { "opencode_go": { "enabled_models": [] } }
    }"#;
    let paused = Config::from_json_str(paused_json, Path::new("ocgo-paused.json")).unwrap();
    assert!(paused.providers.opencode_go.enabled_models.is_empty());
    assert!(!paused.providers.opencode_go.is_default());
    let paused_val = serde_json::to_value(&paused).unwrap();
    assert_eq!(
        paused_val["providers"]["opencode_go"]["enabled_models"],
        serde_json::json!([])
    );

    // Deduplicates enabled_models preserving order and tolerates unknown fields like rogue api_key
    let with_ocgo = r#"{
        "schema_version": 1,
        "providers": {
            "opencode_go": {
                "api_key": "sk-ocgo-rogue-field-ignored",
                "base_url": "https://opencode.ai/inference/go",
                "enabled_models": ["glm-5.4", "kimi-k3.1-pro", "glm-5.4"],
                "timeout_secs": 300
            }
        }
    }"#;
    let parsed = Config::from_json_str(with_ocgo, Path::new("ocgo.json")).unwrap();
    assert_eq!(
        parsed.providers.opencode_go.enabled_models,
        vec!["glm-5.4".to_string(), "kimi-k3.1-pro".to_string()]
    );
    assert_eq!(parsed.providers.opencode_go.timeout_secs, 300);

    // Validation: zero timeout, non-HTTPS remote URL, IPv6 HTTP URL, invalid model ID; loopback HTTP allowed (S3)
    let mut bad_timeout = Config::default();
    bad_timeout.providers.opencode_go.timeout_secs = 0;
    assert!(matches!(
        bad_timeout.validate(),
        Err(CoreError::InvalidTimeout)
    ));

    let mut bad_url = Config::default();
    bad_url.providers.opencode_go.base_url = "http://opencode.ai/inference/go".to_string();
    assert!(matches!(
        bad_url.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut ipv6_http = Config::default();
    ipv6_http.providers.opencode_go.base_url = "http://[::1]:8080/inference/go".to_string();
    assert!(matches!(
        ipv6_http.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut loopback_http = Config::default();
    loopback_http.providers.opencode_go.base_url = "http://127.0.0.1:8080/inference/go".to_string();
    loopback_http
        .validate()
        .expect("127.0.0.1 HTTP allowed per S3");

    let mut bad_model = Config::default();
    bad_model.providers.opencode_go.enabled_models = vec!["Bad/Model".to_string()];
    assert!(matches!(
        bad_model.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    // Transactional patch trims fields and rolls back completely on failure
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            opencode_go: Some(OpenCodeGoConfigPatch {
                base_url: Some("  http://localhost:9090/inference/go  ".to_string()),
                enabled_models: Some(vec![
                    "  glm-5.4  ".to_string(),
                    "deepseek-v4.1-flash".to_string(),
                    "glm-5.4".to_string(),
                ]),
                timeout_secs: Some(180),
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("valid opencode_go patch succeeds");
    assert_eq!(
        cfg.providers.opencode_go.base_url,
        "http://localhost:9090/inference/go"
    );
    assert_eq!(
        cfg.providers.opencode_go.enabled_models,
        vec!["glm-5.4".to_string(), "deepseek-v4.1-flash".to_string()]
    );
    assert_eq!(cfg.providers.opencode_go.timeout_secs, 180);

    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                gemini: Some(GeminiConfigPatch {
                    timeout_secs: Some(300),
                    ..Default::default()
                }),
                opencode_go: Some(OpenCodeGoConfigPatch {
                    enabled_models: Some(vec!["INVALID_UPPERCASE".to_string()]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect_err("invalid opencode_go model must fail");
    assert!(matches!(err, CoreError::InvalidModel { .. }));
    assert_eq!(
        cfg, before,
        "failed opencode_go patch must roll back completely"
    );
}

#[test]
fn deepseek_v4_1_flash_migrates_legacy_snapshots_on_load_patch_and_detects_migration() {
    let tmp = TempDir::new().unwrap();
    let missing_path = tmp.path().join("missing-config.json");
    let (missing_cfg, missing_migrated) =
        Config::load_or_default_with_migrated(&missing_path).unwrap();
    assert!(!missing_migrated);
    assert!(
        missing_cfg
            .providers
            .ollama
            .enabled_models
            .contains(&"deepseek-v4.1-flash".to_string())
    );
    assert!(
        missing_cfg
            .providers
            .openrouter
            .enabled_models
            .contains(&"deepseek-v4.1-flash".to_string())
    );

    let legacy_json = r#"{
        "schema_version": 1,
        "providers": {
            "ollama": {
                "default_model": "deepseek-v4.1-flash:1017",
                "enabled_models": [
                    "deepseek-v4.1-flash:1017",
                    "deepseek-v4.1-flash:1214",
                    "gemma4:31b"
                ]
            },
            "openrouter": {
                "enabled_models": [
                    "deepseek/deepseek-v4.1-flash",
                    "deepseek/deepseek-v4.1-flash-1017",
                    "deepseek/deepseek-v4.1-flash-1214",
                    "deepseek/deepseek-v4.1-flash:tee"
                ]
            }
        }
    }"#;
    let legacy_path = tmp.path().join("legacy-config.json");
    std::fs::write(&legacy_path, legacy_json).unwrap();
    let (legacy_cfg, legacy_migrated) =
        Config::load_or_default_with_migrated(&legacy_path).unwrap();
    assert!(legacy_migrated);
    assert_eq!(
        legacy_cfg.providers.ollama.default_model,
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        legacy_cfg.providers.ollama.enabled_models,
        vec!["deepseek-v4.1-flash".to_string(), "gemma4:31b".to_string()]
    );
    assert_eq!(
        legacy_cfg.providers.openrouter.enabled_models,
        vec![
            "deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string()
        ]
    );
    // load_or_default_with_migrated must remain strictly read-only on disk.
    assert_eq!(
        std::fs::read_to_string(&legacy_path).unwrap(),
        legacy_json,
        "load_or_default_with_migrated must not mutate config.json on disk"
    );

    // Already-canonical config reports migrated = false.
    let canonical_path = tmp.path().join("canonical-config.json");
    legacy_cfg.save_secure(&canonical_path).unwrap();
    let (reloaded_cfg, reloaded_migrated) =
        Config::load_or_default_with_migrated(&canonical_path).unwrap();
    assert!(!reloaded_migrated);
    assert_eq!(reloaded_cfg, legacy_cfg);

    // apply_patch normalizes and deduplicates legacy IDs cleanly.
    let mut patched = Config::default();
    patched
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                ollama: Some(OllamaConfigPatch {
                    default_model: Some("deepseek-v4.1-flash:1214".to_string()),
                    enabled_models: Some(vec![
                        "deepseek-v4.1-flash:1017".to_string(),
                        "deepseek-v4.1-flash:1214".to_string(),
                        "gemma4:31b".to_string(),
                    ]),
                    ..Default::default()
                }),
                openrouter: Some(OpenRouterConfigPatch {
                    enabled_models: Some(vec![
                        "deepseek/deepseek-v4.1-flash-1214".to_string(),
                        "deepseek/deepseek-v4.1-flash".to_string(),
                        "deepseek/deepseek-v4.1-flash:tee".to_string(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect("legacy DeepSeek patch normalizes cleanly");
    assert_eq!(
        patched.providers.ollama.default_model,
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        patched.providers.ollama.enabled_models,
        vec!["deepseek-v4.1-flash".to_string(), "gemma4:31b".to_string()]
    );
    assert_eq!(
        patched.providers.openrouter.enabled_models,
        vec![
            "deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string()
        ]
    );
}

#[test]
fn ollama_local_config_defaults_omission_validation_and_transactional_patch() {
    let default_cfg = Config::default();
    assert!(!default_cfg.providers.ollama_local.enabled);
    assert_eq!(
        default_cfg.providers.ollama_local.base_url,
        DEFAULT_OLLAMA_LOCAL_BASE_URL
    );
    assert!(default_cfg.providers.ollama_local.enabled_models.is_empty());
    assert_eq!(
        default_cfg.providers.ollama_local.timeout_secs,
        DEFAULT_TIMEOUT_SECS
    );
    assert_eq!(default_cfg.providers.ollama_local.num_ctx, None);
    assert!(default_cfg.providers.ollama_local.is_default());

    // Default ollama_local is omitted from both config.json and RedactedConfig.
    let serialized = serde_json::to_value(&default_cfg).expect("serialize default config");
    assert!(serialized["providers"].get("ollama_local").is_none());
    let redacted = default_cfg.redacted_with_all_auth(None, None, None, None);
    let redacted_val = serde_json::to_value(&redacted).expect("serialize default redacted config");
    assert!(redacted_val["providers"].get("ollama_local").is_none());

    // Round-trip non-default config including HF/namespaced tags and num_ctx.
    let raw = r#"{
        "schema_version": 1,
        "providers": {
            "ollama_local": {
                "enabled": true,
                "base_url": "http://localhost:11435",
                "enabled_models": [
                    "qwen3:32b",
                    "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M",
                    "qwen3:32b"
                ],
                "timeout_secs": 600,
                "num_ctx": 32768
            }
        }
    }"#;
    let parsed = Config::from_json_str(raw, Path::new("config.json")).expect("parse ollama_local");
    assert!(parsed.providers.ollama_local.enabled);
    assert_eq!(
        parsed.providers.ollama_local.base_url,
        "http://localhost:11435"
    );
    assert_eq!(
        parsed.providers.ollama_local.enabled_models,
        vec![
            "qwen3:32b".to_string(),
            "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M".to_string()
        ]
    );
    assert_eq!(parsed.providers.ollama_local.timeout_secs, 600);
    assert_eq!(parsed.providers.ollama_local.num_ctx, Some(32_768));

    let redacted_active = parsed.redacted_with_all_auth(None, None, None, None);
    let redacted_active_val =
        serde_json::to_value(&redacted_active).expect("serialize active redacted config");
    assert_eq!(
        redacted_active_val["providers"]["ollama_local"]["enabled"],
        true
    );
    assert_eq!(
        redacted_active_val["providers"]["ollama_local"]["num_ctx"],
        32_768
    );

    // Charter C3 validation: reject remote plaintext HTTP, allow HTTPS and loopback HTTP.
    let mut bad_url = Config::default();
    bad_url.providers.ollama_local.base_url = "http://192.168.1.50:11434".to_string();
    assert!(matches!(
        bad_url.validate(),
        Err(CoreError::InvalidBaseUrl { .. })
    ));

    let mut https_url = Config::default();
    https_url.providers.ollama_local.base_url = "https://ollama.example.com".to_string();
    https_url.validate().expect("remote HTTPS allowed");

    let mut bad_num_ctx = Config::default();
    bad_num_ctx.providers.ollama_local.num_ctx = Some(128);
    assert!(matches!(
        bad_num_ctx.validate(),
        Err(CoreError::InvalidField { .. })
    ));

    let mut bad_timeout = Config::default();
    bad_timeout.providers.ollama_local.timeout_secs = 0;
    assert!(matches!(
        bad_timeout.validate(),
        Err(CoreError::InvalidTimeout)
    ));

    // Transactional patch trims fields, updates num_ctx, and rolls back on failure.
    let mut cfg = Config::default();
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            ollama_local: Some(OllamaLocalConfigPatch {
                enabled: Some(true),
                base_url: Some("  http://127.0.0.1:11434  ".to_string()),
                enabled_models: Some(vec!["  qwen3:32b  ".to_string(), "qwen3:32b".to_string()]),
                timeout_secs: Some(300),
                num_ctx: Some(Some(65_536)),
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("valid ollama_local patch succeeds");
    assert!(cfg.providers.ollama_local.enabled);
    assert_eq!(
        cfg.providers.ollama_local.enabled_models,
        vec!["qwen3:32b".to_string()]
    );
    assert_eq!(cfg.providers.ollama_local.num_ctx, Some(65_536));

    // Clearing num_ctx via Some(None) succeeds.
    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            ollama_local: Some(OllamaLocalConfigPatch {
                num_ctx: Some(None),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("clearing num_ctx succeeds");
    assert_eq!(cfg.providers.ollama_local.num_ctx, None);

    // Invalid patch rolls back cleanly.
    let before = cfg.clone();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                ollama_local: Some(OllamaLocalConfigPatch {
                    enabled: Some(false),
                    base_url: Some("http://evil.example.com:11434".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect_err("non-loopback HTTP must fail");
    assert!(matches!(err, CoreError::InvalidBaseUrl { .. }));
    assert_eq!(cfg, before, "failed patch must roll back completely");
}

#[test]
fn agent_providers_config_defaults_omission_validation_and_transactional_patch() {
    let default_cfg = Config::default();
    assert!(default_cfg.agent_providers.is_default());
    assert!(!default_cfg.agent_providers.codex.enabled);
    assert_eq!(
        default_cfg.agent_providers.codex.default_mode,
        AgentMode::Plan
    );
    assert_eq!(default_cfg.agent_providers.codex.default_model, None);
    assert_eq!(default_cfg.agent_providers.codex.default_effort, None);
    assert!(!default_cfg.agent_providers.claude.enabled);
    assert!(!default_cfg.agent_providers.grok_build.enabled);

    // Default agent_providers MUST be omitted from config.json so existing configs stay byte-identical.
    let default_val = serde_json::to_value(&default_cfg).expect("serialize default config");
    assert!(
        default_val.get("agent_providers").is_none(),
        "default agent_providers must be omitted: {default_val}"
    );
    let default_without_field = Config {
        usage_dir: None,
        ..Config::default()
    };
    assert_eq!(
        serde_json::to_string(&default_cfg).unwrap(),
        serde_json::to_string(&default_without_field).unwrap()
    );

    // AgentProviderId & AgentMode kebab-case / lowercase serde & FromStr
    assert_eq!(
        serde_json::to_string(&AgentProviderId::GrokBuild).unwrap(),
        "\"grok-build\""
    );
    assert_eq!(
        "grok-build".parse::<AgentProviderId>().unwrap(),
        AgentProviderId::GrokBuild
    );
    assert_eq!(
        "codex".parse::<AgentProviderId>().unwrap(),
        AgentProviderId::Codex
    );
    assert_eq!(
        "claude".parse::<AgentProviderId>().unwrap(),
        AgentProviderId::Claude
    );
    assert!("xai".parse::<AgentProviderId>().is_err());

    assert_eq!(serde_json::to_string(&AgentMode::Plan).unwrap(), "\"plan\"");
    assert_eq!(
        serde_json::to_string(&AgentMode::Agent).unwrap(),
        "\"agent\""
    );
    assert_eq!("agent".parse::<AgentMode>().unwrap(), AgentMode::Agent);

    // Round-trip customized agent_providers (while still omitting untouched harnesses).
    let raw = r#"{
        "schema_version": 1,
        "agent_providers": {
            "codex": {
                "enabled": true,
                "default_mode": "agent",
                "default_model": "gpt-5.4",
                "default_effort": "high"
            },
            "grok_build": {
                "enabled": true,
                "default_mode": "plan"
            }
        }
    }"#;
    let parsed =
        Config::from_json_str(raw, Path::new("config.json")).expect("parse agent_providers");
    assert!(parsed.agent_providers.codex.enabled);
    assert_eq!(parsed.agent_providers.codex.default_mode, AgentMode::Agent);
    assert_eq!(
        parsed.agent_providers.codex.default_model.as_deref(),
        Some("gpt-5.4")
    );
    assert_eq!(
        parsed.agent_providers.codex.default_effort.as_deref(),
        Some("high")
    );
    assert!(parsed.agent_providers.claude.is_default());
    assert!(parsed.agent_providers.grok_build.enabled);
    assert_eq!(
        parsed.agent_providers.grok_build.default_mode,
        AgentMode::Plan
    );

    let parsed_val = serde_json::to_value(&parsed).expect("serialize parsed");
    assert!(
        parsed_val["agent_providers"].get("claude").is_none(),
        "untouched claude harness should be omitted: {parsed_val}"
    );
    assert_eq!(parsed_val["agent_providers"]["codex"]["enabled"], true);
    assert_eq!(
        parsed_val["agent_providers"]["codex"]["default_mode"],
        "agent"
    );

    // Validation rejects flag-injection, control chars, whitespace, and empty strings.
    for bad_token in ["", "   ", "--danger", "gpt 5", "gpt\n5"] {
        let mut bad = Config::default();
        bad.agent_providers.claude.default_model = Some(bad_token.to_string());
        assert!(
            matches!(bad.validate(), Err(CoreError::InvalidField { .. })),
            "expected InvalidField for model '{bad_token}'"
        );
    }

    // Transactional apply_agent_providers_patch trims/updates and rolls back on error.
    let mut cfg = Config::default();
    cfg.apply_agent_providers_patch(AgentProvidersConfigPatch {
        claude: Some(AgentHarnessConfigPatch {
            enabled: Some(true),
            default_mode: Some(AgentMode::Agent),
            default_model: Some(Some("  claude-sonnet-4-6  ".to_string())),
            default_effort: Some(Some("  high  ".to_string())),
        }),
        ..Default::default()
    })
    .expect("patch claude");
    assert!(cfg.agent_providers.claude.enabled);
    assert_eq!(cfg.agent_providers.claude.default_mode, AgentMode::Agent);
    assert_eq!(
        cfg.agent_providers.claude.default_model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(
        cfg.agent_providers.claude.default_effort.as_deref(),
        Some("high")
    );

    // Clearing default_model via Some(Some("")) or Some(None) works.
    cfg.apply_agent_providers_patch(AgentProvidersConfigPatch {
        claude: Some(AgentHarnessConfigPatch {
            default_model: Some(Some("   ".to_string())),
            default_effort: Some(None),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("clear claude model/effort");
    assert_eq!(cfg.agent_providers.claude.default_model, None);
    assert_eq!(cfg.agent_providers.claude.default_effort, None);

    let before = cfg.clone();
    let err = cfg
        .apply_agent_providers_patch(AgentProvidersConfigPatch {
            codex: Some(AgentHarnessConfigPatch {
                enabled: Some(true),
                default_model: Some(Some("--exec-flag".to_string())),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect_err("flag-like model must fail");
    assert!(matches!(err, CoreError::InvalidField { .. }));
    assert_eq!(cfg, before, "failed patch must roll back");
}
