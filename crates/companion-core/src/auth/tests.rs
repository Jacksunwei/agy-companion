use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::validation::PROXY_PLACEHOLDER_API_KEY;

#[test]
fn auth_dir_for_config_path_derives_sibling_and_rejects_traversal_nul_empty() {
    assert_eq!(
        auth_dir_for_config_path(Path::new("/tmp/agy-companion/config.json")).unwrap(),
        PathBuf::from("/tmp/agy-companion/auth")
    );
    assert_eq!(
        auth_dir_for_config_path(Path::new("config.json")).unwrap(),
        PathBuf::from("./auth")
    );
    assert_eq!(
        auth_dir_for_config_path(Path::new("/config.json")).unwrap(),
        PathBuf::from("/auth")
    );

    for (bad, expect_traversal, expect_nul, expect_empty) in [
        ("", false, false, true),
        ("   ", false, false, true),
        ("..", true, false, false),
        ("../config.json", true, false, false),
        ("/tmp/a/..", true, false, false),
        ("/tmp/a/../config.json", true, false, false),
        ("/tmp/bad\0cfg", false, true, false),
    ] {
        let err = auth_dir_for_config_path(Path::new(bad))
            .expect_err("expected invalid config path rejection");
        if expect_traversal {
            assert!(matches!(err, CoreError::Fs(FsError::ParentDirTraversal)));
        } else if expect_nul {
            assert!(matches!(err, CoreError::Fs(FsError::ContainsNul)));
        } else if expect_empty {
            assert!(matches!(err, CoreError::Fs(FsError::EmptyPath)));
        }
        assert!(FileAuthStore::for_config_path(Path::new(bad)).is_err());
    }
}

#[test]
fn secret_string_redacts_debug_and_roundtrips_json() {
    let secret = SecretString::new("top-secret-token-xyz");
    assert!(!secret.is_empty());
    assert_eq!(secret.expose(), "top-secret-token-xyz");
    assert_eq!(format!("{secret:?}"), "SecretString([REDACTED])");
    assert!(!format!("{secret:?}").contains("top-secret-token-xyz"));

    let empty = SecretString::new("");
    assert!(empty.is_empty());

    let json = serde_json::to_string(&secret).expect("serialize");
    assert_eq!(json, "\"top-secret-token-xyz\"");
    let parsed: SecretString = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(parsed, secret);
}

#[test]
fn gemini_credentials_disk_load_validation_schema_and_placeholder_quarantine() {
    let path = Path::new("gemini.json");

    // Valid v1 credentials (including padded ASCII spaces)
    let valid = GeminiCredentials::from_json_str(
        r#"{"schema_version": 1, "api_key": "  AIzaSyValidDiskKey01  "}"#,
        path,
    )
    .expect("valid creds")
    .expect("some creds");
    assert_eq!(valid.schema_version, AUTH_SCHEMA_VERSION);
    assert_eq!(valid.api_key.expose(), "AIzaSyValidDiskKey01");
    assert!(!format!("{valid:?}").contains("SyValidDiskKey01"));

    // Missing/null/blank/placeholder normalize to Ok(None)
    for none_json in [
        r#"{}"#,
        r#"{"schema_version": 1}"#,
        r#"{"schema_version": 1, "api_key": null}"#,
        r#"{"schema_version": 1, "api_key": ""}"#,
        r#"{"schema_version": 1, "api_key": "   "}"#,
        &format!(r#"{{"schema_version": 1, "api_key": "{PROXY_PLACEHOLDER_API_KEY}"}}"#),
        &format!(r#"{{"schema_version": 1, "api_key": "  {PROXY_PLACEHOLDER_API_KEY}  "}}"#),
    ] {
        let loaded = GeminiCredentials::from_json_str(none_json, path)
            .unwrap_or_else(|err| panic!("expected Ok(None) for {none_json}: {err}"));
        assert!(
            loaded.is_none(),
            "expected None for {none_json}, got {loaded:?}"
        );
    }

    // Unsupported schema_version fails closed
    for bad_version in [0u32, 2, 99] {
        let json =
            format!(r#"{{"schema_version": {bad_version}, "api_key": "AIzaSyValidDiskKey01"}}"#);
        let err = GeminiCredentials::from_json_str(&json, path)
            .expect_err("unsupported schema must fail");
        assert!(matches!(
            err,
            CoreError::UnsupportedAuthSchemaVersion {
                found,
                supported: 1
            } if found == bad_version
        ));
    }

    // Control chars / internal spaces / non-ASCII fail with InvalidApiKey and zero secret echo
    for bad_key in [
        r"AIzaSyBadSecret\r\nKey",
        r"AIzaSyBadSecret\tKey",
        "AIzaSyBadSecret Key",
        "AIzaSyBadSecret\u{00A0}Key",
        r"\tagy-companion-local\n",
    ] {
        let json = format!(r#"{{"schema_version": 1, "api_key": "{bad_key}"}}"#);
        let err = GeminiCredentials::from_json_str(&json, path)
            .expect_err("expected non-header-safe key rejection");
        assert!(matches!(err, CoreError::InvalidApiKey));
        assert!(!err.to_string().contains("BadSecret"));
        assert!(!format!("{err:?}").contains("BadSecret"));
    }

    // Corrupt JSON fails with ParseAuth and zero secret echo
    let corrupt = r#"{"schema_version": 1, "api_key": "AIzaSyNeverLeakCorrupt", broken"#;
    let err = GeminiCredentials::from_json_str(corrupt, path).expect_err("corrupt json");
    assert!(matches!(err, CoreError::ParseAuth { .. }));
    assert!(!err.to_string().contains("NeverLeakCorrupt"));
    assert!(!format!("{err:?}").contains("NeverLeakCorrupt"));

    // Invalid UTF-8 bytes fail with FsError::InvalidUtf8
    assert!(matches!(
        GeminiCredentials::from_json_bytes(&[0xff, 0xfe], path),
        Err(CoreError::Fs(FsError::InvalidUtf8 { .. }))
    ));
}

#[test]
fn file_auth_store_roundtrip_permissions_and_idempotent_clear() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_path = tmp.path().join("agy-companion").join("config.json");
    let store = FileAuthStore::for_config_path(&cfg_path).expect("store");
    let auth_dir = store.auth_dir().expect("auth_dir").to_path_buf();

    // Day-0 missing auth/ returns Ok(None) and does NOT create auth/
    assert_eq!(store.load_gemini().expect("day-0 load"), None);
    assert_eq!(store.inspect_gemini_stamp(), FileStamp::Missing);
    assert_eq!(
        store.load_gemini_with_stamp().expect("day-0 load_stamp"),
        (FileStamp::Missing, None)
    );
    assert!(!auth_dir.exists(), "load must not create auth/ on Day-0");
    store.clear_gemini().expect("idempotent clear on missing");
    assert!(!auth_dir.exists());

    // Save creates auth/ (0700) and gemini.json (0600) with zero leftover temp files
    let creds = GeminiCredentials::new(ApiKey::parse_strict("AIzaSyStoreRoundTrip01").unwrap());
    store.save_gemini(&creds).expect("save gemini");
    assert_eq!(store.load_gemini().expect("reload"), Some(creds.clone()));

    let (stamp, stamped_creds) = store.load_gemini_with_stamp().expect("load with stamp");
    assert!(matches!(stamp, FileStamp::Present { .. }));
    assert_eq!(stamped_creds, Some(creds.clone()));

    let leftover_temps: Vec<_> = fs::read_dir(&auth_dir)
        .expect("read auth_dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftover_temps.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir_mode = fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(store.gemini_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        // Re-saving tightens loosened 0755 dir and 0644 file back to 0700 / 0600
        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(store.gemini_path(), fs::Permissions::from_mode(0o644)).unwrap();
        let rotated =
            GeminiCredentials::new(ApiKey::parse_strict("AIzaSyStoreRoundTrip02").unwrap());
        store.save_gemini(&rotated).expect("resave tightens");
        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.gemini_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(store.load_gemini().unwrap(), Some(rotated));
    }

    // Invalid schema_version on save fails without mutating disk
    let bad_creds = GeminiCredentials {
        schema_version: 99,
        api_key: ApiKey::parse_strict("AIzaSyBadVersionKey01").unwrap(),
    };
    assert!(matches!(
        store.save_gemini(&bad_creds),
        Err(CoreError::UnsupportedAuthSchemaVersion {
            found: 99,
            supported: 1
        })
    ));

    // Clear removes gemini.json and is idempotent
    store.clear_gemini().expect("clear");
    assert!(!store.gemini_path().exists());
    assert_eq!(store.load_gemini().expect("after clear"), None);
    store.clear_gemini().expect("second clear idempotent");
}

#[test]
fn file_auth_store_rejects_oversized_non_regular_and_symlinks_fail_closed() {
    let tmp = TempDir::new().expect("temp dir");

    // 1. Oversized (> 64 KiB) gemini.json rejected
    let oversized_store =
        FileAuthStore::for_config_path(&tmp.path().join("oversized").join("config.json")).unwrap();
    let oversized_dir = oversized_store.auth_dir().unwrap().to_path_buf();
    fs::create_dir_all(&oversized_dir).unwrap();
    fs::write(
        oversized_store.gemini_path(),
        vec![b' '; (MAX_AUTH_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    assert!(matches!(
        oversized_store.load_gemini(),
        Err(CoreError::Fs(FsError::SizeLimitExceeded {
            max_bytes: MAX_AUTH_FILE_BYTES,
            ..
        }))
    ));
    assert!(matches!(
        oversized_store.load_gemini_with_stamp(),
        Err(CoreError::Fs(FsError::SizeLimitExceeded {
            max_bytes: MAX_AUTH_FILE_BYTES,
            ..
        }))
    ));

    // 2. Directory at gemini.json path rejected on load, save, clear, and stamp
    let dir_as_file_store =
        FileAuthStore::for_config_path(&tmp.path().join("dir_as_file").join("config.json"))
            .unwrap();
    fs::create_dir_all(dir_as_file_store.gemini_path()).unwrap();
    assert_eq!(
        dir_as_file_store.inspect_gemini_stamp(),
        FileStamp::Rejected(RejectedReason::NotRegularFile)
    );
    assert!(matches!(
        dir_as_file_store.load_gemini(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    let dummy = GeminiCredentials::new(ApiKey::parse_strict("AIzaSyDummyCredKey01").unwrap());
    assert!(matches!(
        dir_as_file_store.save_gemini(&dummy),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        dir_as_file_store.clear_gemini(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));

    // 3. Regular file at auth/ path rejected on load, save, clear, and stamp
    let file_as_dir_root = tmp.path().join("file_as_dir");
    fs::create_dir_all(&file_as_dir_root).unwrap();
    fs::write(file_as_dir_root.join("auth"), "not-a-dir").unwrap();
    let file_as_dir_store =
        FileAuthStore::for_config_path(&file_as_dir_root.join("config.json")).unwrap();
    assert_eq!(
        file_as_dir_store.inspect_gemini_stamp(),
        FileStamp::Rejected(RejectedReason::NotRegularFile)
    );
    assert!(matches!(
        file_as_dir_store.load_gemini(),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));
    assert!(matches!(
        file_as_dir_store.save_gemini(&dummy),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));
    assert!(matches!(
        file_as_dir_store.clear_gemini(),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // 4. Symlinked gemini.json (pointing to victim file) rejected without mutating victim
        let victim = tmp.path().join("victim.json");
        let victim_sentinel = r#"{"schema_version":1,"api_key":"AIzaSyVictimKeep0001"}"#;
        fs::write(&victim, victim_sentinel).unwrap();

        let sym_file_store =
            FileAuthStore::for_config_path(&tmp.path().join("sym_file").join("config.json"))
                .unwrap();
        fs::create_dir_all(sym_file_store.auth_dir().unwrap()).unwrap();
        symlink(&victim, sym_file_store.gemini_path()).unwrap();

        assert_eq!(
            sym_file_store.inspect_gemini_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            sym_file_store.load_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_file_store.save_gemini(&dummy),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_file_store.clear_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read_to_string(&victim).unwrap(), victim_sentinel);

        // 5. Dangling symlink at gemini.json rejected
        let dangling_store =
            FileAuthStore::for_config_path(&tmp.path().join("dangling").join("config.json"))
                .unwrap();
        fs::create_dir_all(dangling_store.auth_dir().unwrap()).unwrap();
        symlink(
            tmp.path().join("nonexistent-target"),
            dangling_store.gemini_path(),
        )
        .unwrap();
        assert_eq!(
            dangling_store.inspect_gemini_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            dangling_store.load_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            dangling_store.save_gemini(&dummy),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            dangling_store.clear_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));

        // 6. Symlinked auth/ directory rejected on ALL operations (victim dir untouched)
        let victim_dir = tmp.path().join("victim_auth_dir");
        fs::create_dir_all(&victim_dir).unwrap();
        let victim_in_dir = victim_dir.join(GEMINI_AUTH_FILENAME);
        fs::write(&victim_in_dir, victim_sentinel).unwrap();

        let sym_dir_root = tmp.path().join("sym_auth_dir");
        fs::create_dir_all(&sym_dir_root).unwrap();
        symlink(&victim_dir, sym_dir_root.join(AUTH_DIR_NAME)).unwrap();
        let sym_dir_store =
            FileAuthStore::for_config_path(&sym_dir_root.join("config.json")).unwrap();

        assert_eq!(
            sym_dir_store.inspect_gemini_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            sym_dir_store.load_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_dir_store.load_gemini_with_stamp(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_dir_store.save_gemini(&dummy),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_dir_store.clear_gemini(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            read_verified_auth_bytes_for_stamp(
                sym_dir_store.auth_dir().unwrap(),
                GEMINI_AUTH_FILENAME,
                &FileStamp::Missing,
            ),
            Err(FsError::SymlinkRejected { .. })
        ));
        assert_eq!(fs::read_to_string(&victim_in_dir).unwrap(), victim_sentinel);

        // 7. FIFO at gemini.json rejected without blocking
        let fifo_store =
            FileAuthStore::for_config_path(&tmp.path().join("fifo_case").join("config.json"))
                .unwrap();
        fs::create_dir_all(fifo_store.auth_dir().unwrap()).unwrap();
        let fifo_path = fifo_store.gemini_path();
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success());

        let (tx, rx) = std::sync::mpsc::channel();
        let store_clone = fifo_store.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(store_clone.load_gemini());
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("load_gemini must not hang on FIFO");
        handle.join().expect("join");
        assert!(matches!(
            res,
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
        assert_eq!(
            fifo_store.inspect_gemini_stamp(),
            FileStamp::Rejected(RejectedReason::NotRegularFile)
        );
    }
}

#[test]
fn memory_auth_store_roundtrip_and_validation() {
    let store = MemoryAuthStore::new();
    assert_eq!(store.auth_dir(), None);
    assert_eq!(store.load_gemini().unwrap(), None);

    let creds = GeminiCredentials::new(ApiKey::parse_strict("AIzaSyMemKey0001").unwrap());
    store.save_gemini(&creds).unwrap();
    assert_eq!(store.load_gemini().unwrap(), Some(creds.clone()));

    let bad = GeminiCredentials {
        schema_version: 2,
        api_key: ApiKey::parse_strict("AIzaSyMemKey0002").unwrap(),
    };
    assert!(matches!(
        store.save_gemini(&bad),
        Err(CoreError::UnsupportedAuthSchemaVersion {
            found: 2,
            supported: 1
        })
    ));
    assert_eq!(store.load_gemini().unwrap(), Some(creds));

    store.clear_gemini().unwrap();
    assert_eq!(store.load_gemini().unwrap(), None);

    let seeded =
        MemoryAuthStore::with_gemini_key(ApiKey::parse_strict("AIzaSyMemSeeded01").unwrap());
    assert_eq!(
        seeded.load_gemini().unwrap().unwrap().api_key.expose(),
        "AIzaSyMemSeeded01"
    );
}

fn sample_codex_credentials() -> CodexCredentials {
    CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("eyJhbGciOiJSUzI1NiJ9.codex_access_secret.sig"),
        refresh_token: SecretString::new("rt_codex_refresh_secret"),
        id_token: Some(SecretString::new(
            "eyJhbGciOiJSUzI1NiJ9.codex_id_secret.sig",
        )),
        account_id: "acct_1234567890wxyz".to_string(),
        expires_at_ms: 1_900_000_000_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("é***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    }
}

#[test]
fn compare_and_save_codex_preserves_sign_out_and_replacement() {
    let temp = TempDir::new().unwrap();
    let auth_dir = temp.path().join(AUTH_DIR_NAME);
    let disk_writer = FileAuthStore::new(auth_dir.clone()).unwrap();
    let disk_other = FileAuthStore::new(auth_dir.clone()).unwrap();
    let memory = MemoryAuthStore::new();
    let original = sample_codex_credentials();
    let mut replacement = original.clone();
    replacement.quota_binding = Some(CodexSignInBinding::new_random());
    let relogin = CodexCredentials {
        quota_binding: Some(CodexSignInBinding::new_random()),
        ..original.clone()
    };

    for (writer, other) in [
        (
            &disk_writer as &dyn AuthStore,
            &disk_other as &dyn AuthStore,
        ),
        (&memory, &memory),
    ] {
        assert!(
            !writer
                .compare_and_save_codex(&original, &replacement)
                .unwrap()
        );
        assert_eq!(other.load_codex().unwrap(), None);
        other.save_codex(&original).unwrap();
        assert!(
            writer
                .compare_and_save_codex(&original, &replacement)
                .unwrap()
        );
        assert_eq!(other.load_codex().unwrap(), Some(replacement.clone()));

        other.clear_codex().unwrap();
        assert!(
            !writer
                .compare_and_save_codex(&replacement, &original)
                .unwrap()
        );
        assert_eq!(other.load_codex().unwrap(), None);

        // A new sign-in can return otherwise identical credentials.
        other.save_codex(&relogin).unwrap();
        assert!(
            !writer
                .compare_and_save_codex(&original, &replacement)
                .unwrap()
        );
        assert_eq!(other.load_codex().unwrap(), Some(relogin.clone()));
    }
}

#[cfg(unix)]
#[test]
fn codex_writes_share_guarded_mutation_lock_without_taking_refresh_lock() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = TempDir::new().unwrap();
    let auth_dir = temp.path().join(AUTH_DIR_NAME);
    let store = FileAuthStore::new(auth_dir.clone()).unwrap();
    let original = sample_codex_credentials();
    let mut replacement = original.clone();
    replacement.quota_binding = Some(CodexSignInBinding::new_random());

    let _refresh_lock = CodexRefreshLock::acquire(&auth_dir).unwrap();
    store.save_codex(&original).unwrap();
    assert!(
        store
            .compare_and_save_codex(&original, &replacement)
            .unwrap()
    );
    let lock_path = auth_dir.join(CODEX_MUTATION_LOCK_FILENAME);
    assert_eq!(
        fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let sentinel = temp.path().join("sentinel");
    fs::write(&sentinel, b"keep").unwrap();
    fs::remove_file(&lock_path).unwrap();
    symlink(&sentinel, &lock_path).unwrap();
    for result in [
        store.save_codex(&original),
        store
            .compare_and_save_codex(&replacement, &original)
            .map(|_| ()),
        store.clear_codex(),
    ] {
        assert!(
            matches!(result, Err(CoreError::Fs(FsError::SymlinkRejected { path })) if path == lock_path)
        );
    }
    assert_eq!(store.load_codex().unwrap(), Some(replacement));
    assert_eq!(fs::read(sentinel).unwrap(), b"keep");
}

#[test]
fn codex_quota_binding_is_optional_in_v1_auth() {
    let path = Path::new("codex.json");
    let mut creds = sample_codex_credentials();
    let legacy = serde_json::to_string(&creds).unwrap();
    assert!(!legacy.contains("quota_binding"));
    assert_eq!(
        CodexCredentials::from_json_str(&legacy, path)
            .unwrap()
            .quota_binding,
        None
    );

    let binding = crate::CodexSignInBinding::new_random();
    creds.quota_binding = Some(binding);
    let bound = serde_json::to_string(&creds).unwrap();
    let reloaded = CodexCredentials::from_json_str(&bound, path).unwrap();
    assert_eq!(reloaded, creds);
    assert_eq!(reloaded.quota_binding, Some(binding));
}

#[test]
fn codex_credentials_json_roundtrip_wire_mode_redacted_debug_and_validation() {
    let path = Path::new("codex.json");
    let creds = sample_codex_credentials();

    let debug_str = format!("{creds:?}");
    for secret in [
        "codex_access_secret",
        "rt_codex_refresh_secret",
        "codex_id_secret",
    ] {
        assert!(
            !debug_str.contains(secret),
            "CodexCredentials Debug leaked '{secret}': {debug_str}"
        );
    }

    let json = serde_json::to_string_pretty(&creds).expect("serialize codex creds");
    let val: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["auth_mode"], "chatgpt_oauth");
    assert_eq!(val["account_id"], "acct_1234567890wxyz");
    assert_eq!(val["plan_type"], "pro");
    assert_eq!(val["email_hint"], "é***@example.com");

    let parsed = CodexCredentials::from_json_str(&json, path).expect("roundtrip parse");
    assert_eq!(parsed, creds);
    assert_eq!(parsed.account_hint().as_deref(), Some("é***@example.com"));

    let mut no_email = creds.clone();
    no_email.email_hint = None;
    assert_eq!(no_email.account_hint().as_deref(), Some("...wxyz"));

    // Legacy masked email_hint upgrades automatically to full email from id_token / access_token JWT
    let mut legacy_masked = creds.clone();
    legacy_masked.email_hint = Some("j***@example.com".to_string());
    // {"email":"jack@example.com"} -> eyJlbWFpbCI6ImphY2tAZXhhbXBsZS5jb20ifQ
    legacy_masked.id_token = Some(SecretString::new(
        "eyJhbGciOiJSUzI1NiJ9.eyJlbWFpbCI6ImphY2tAZXhhbXBsZS5jb20ifQ.sig",
    ));
    assert_eq!(
        legacy_masked.account_hint().as_deref(),
        Some("jack@example.com")
    );

    let mut full_email = creds.clone();
    full_email.email_hint = Some("alice@example.com".to_string());
    assert_eq!(
        full_email.account_hint().as_deref(),
        Some("alice@example.com")
    );

    // Unsupported schema_version fails closed even if payload omits future fields
    for bad_ver in [0u32, 2, 99] {
        let err = CodexCredentials::from_json_str(
            &format!(r#"{{"schema_version": {bad_ver}, "future_field": true}}"#),
            path,
        )
        .expect_err("unsupported version must fail");
        assert!(matches!(
            err,
            CoreError::UnsupportedAuthSchemaVersion {
                found,
                supported: 1
            } if found == bad_ver
        ));
    }

    // Corrupt JSON fails with ParseAuth and zero secret echo
    let corrupt = r#"{"schema_version": 1, "access_token": "tok_never_echo_corrupt", broken"#;
    let err = CodexCredentials::from_json_str(corrupt, path).expect_err("corrupt json");
    assert!(matches!(err, CoreError::ParseAuth { .. }));
    assert!(!err.to_string().contains("tok_never_echo_corrupt"));
    assert!(!format!("{err:?}").contains("tok_never_echo_corrupt"));

    // Invalid UTF-8 bytes fail with FsError::InvalidUtf8
    assert!(matches!(
        CodexCredentials::from_json_bytes(&[0xff, 0xfe], path),
        Err(CoreError::Fs(FsError::InvalidUtf8 { .. }))
    ));

    // Non-header-safe tokens/account_id fail closed without echoing secret values
    let bad_cases: [fn(&mut CodexCredentials); 11] = [
        |c| c.access_token = SecretString::new(""),
        |c| c.access_token = SecretString::new("tok_secret\r\nX-Inject: 1"),
        |c| c.access_token = SecretString::new("tok_secret with space"),
        |c| c.refresh_token = SecretString::new(""),
        |c| c.refresh_token = SecretString::new("rt_secret\0nul"),
        |c| c.id_token = Some(SecretString::new("id_secret\n")),
        |c| c.account_id = "acct\r\nheader".to_string(),
        |c| c.account_id = "a".repeat(MAX_ACCOUNT_ID_LEN + 1),
        |c| c.last_refresh_utc = String::new(),
        |c| c.plan_type = Some("pro\n".to_string()),
        |c| c.email_hint = Some("j***@example.com\r".to_string()),
    ];
    for mutate in bad_cases {
        let mut bad = sample_codex_credentials();
        mutate(&mut bad);
        let err = bad.validate().expect_err("invalid creds must fail");
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        assert!(!err.to_string().contains("tok_secret"));
        assert!(!err.to_string().contains("rt_secret"));
        assert!(!err.to_string().contains("id_secret"));
    }
}

#[test]
fn file_auth_store_codex_roundtrip_permissions_and_fail_closed_guards() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_path = tmp.path().join("agy-companion").join("config.json");
    let store = FileAuthStore::for_config_path(&cfg_path).expect("store");
    let auth_dir = store.auth_dir().expect("auth_dir").to_path_buf();

    // Day-0 missing auth/ returns Ok(None) and does NOT create auth/
    assert_eq!(store.load_codex().expect("day-0 load"), None);
    assert_eq!(store.inspect_codex_stamp(), FileStamp::Missing);
    assert_eq!(
        store.load_codex_with_stamp().expect("day-0 stamp"),
        (FileStamp::Missing, None)
    );
    assert!(!auth_dir.exists());
    store.clear_codex().expect("idempotent clear on missing");
    assert!(!auth_dir.exists());

    // Save creates auth/ (0700) and codex.json (0600)
    let creds = sample_codex_credentials();
    store.save_codex(&creds).expect("save codex");
    assert_eq!(store.load_codex().expect("reload"), Some(creds.clone()));

    let (stamp, stamped) = store.load_codex_with_stamp().expect("load_with_stamp");
    assert!(matches!(stamp, FileStamp::Present { .. }));
    assert_eq!(stamped, Some(creds.clone()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.codex_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Loosened permissions are tightened back to 0700 / 0600 on save
        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(store.codex_path(), fs::Permissions::from_mode(0o644)).unwrap();
        store.save_codex(&creds).expect("resave tightens");
        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.codex_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // Clear removes codex.json idempotently
    store.clear_codex().expect("clear codex");
    assert!(!store.codex_path().exists());
    assert_eq!(store.load_codex().expect("after clear"), None);
    store.clear_codex().expect("second clear");

    // Oversized (> 64 KiB) codex.json rejected
    fs::write(
        store.codex_path(),
        vec![b' '; (MAX_AUTH_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    assert!(matches!(
        store.load_codex(),
        Err(CoreError::Fs(FsError::SizeLimitExceeded {
            max_bytes: MAX_AUTH_FILE_BYTES,
            ..
        }))
    ));
    fs::remove_file(store.codex_path()).unwrap();

    // Directory at codex.json rejected
    fs::create_dir(store.codex_path()).unwrap();
    assert_eq!(
        store.inspect_codex_stamp(),
        FileStamp::Rejected(RejectedReason::NotRegularFile)
    );
    assert!(matches!(
        store.load_codex(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        store.save_codex(&creds),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        store.clear_codex(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    fs::remove_dir(store.codex_path()).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Symlinked codex.json rejected without touching victim
        let victim = tmp.path().join("victim-codex.json");
        fs::write(&victim, "keep-victim-intact").unwrap();
        symlink(&victim, store.codex_path()).unwrap();
        assert_eq!(
            store.inspect_codex_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            store.load_codex(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.save_codex(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.clear_codex(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-victim-intact");

        // Symlinked auth/ rejected
        let sym_root = tmp.path().join("sym_codex_auth");
        fs::create_dir_all(&sym_root).unwrap();
        let real_dir = tmp.path().join("real_codex_auth");
        fs::create_dir_all(&real_dir).unwrap();
        symlink(&real_dir, sym_root.join(AUTH_DIR_NAME)).unwrap();
        let sym_store = FileAuthStore::for_config_path(&sym_root.join("config.json")).unwrap();
        assert_eq!(
            sym_store.inspect_codex_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            sym_store.load_codex(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_store.save_codex(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));

        // FIFO at codex.json rejected without hanging
        let fifo_store =
            FileAuthStore::for_config_path(&tmp.path().join("codex_fifo").join("config.json"))
                .unwrap();
        fs::create_dir_all(fifo_store.auth_dir().unwrap()).unwrap();
        let fifo_path = fifo_store.codex_path();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo_path)
                .status()
                .expect("mkfifo")
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let cloned = fifo_store.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(cloned.load_codex());
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("load_codex must not hang on FIFO");
        handle.join().expect("join");
        assert!(matches!(
            res,
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
    }
}

#[test]
fn memory_auth_store_codex_roundtrip_and_validation() {
    let store = MemoryAuthStore::new();
    assert_eq!(store.load_codex().unwrap(), None);

    let creds = sample_codex_credentials();
    store.save_codex(&creds).unwrap();
    assert_eq!(store.load_codex().unwrap(), Some(creds.clone()));

    let mut bad = creds.clone();
    bad.access_token = SecretString::new("bad\ntoken");
    assert!(matches!(
        store.save_codex(&bad),
        Err(CoreError::InvalidAuthCredentials { .. })
    ));
    assert_eq!(store.load_codex().unwrap(), Some(creds.clone()));

    store.clear_codex().unwrap();
    assert_eq!(store.load_codex().unwrap(), None);

    let seeded = MemoryAuthStore::with_codex_credentials(creds.clone());
    assert_eq!(seeded.load_codex().unwrap(), Some(creds));
}

#[test]
fn codex_refresh_lock_serializes_retains_lockfile_and_rejects_symlinks() {
    let tmp = TempDir::new().expect("temp dir");
    let auth_dir = tmp.path().join("auth");

    let lock = CodexRefreshLock::acquire(&auth_dir).expect("acquire lock");
    assert_eq!(lock.path(), auth_dir.join(CODEX_REFRESH_LOCK_FILENAME));
    assert!(lock.path().exists());

    // Second non-blocking acquisition contends while first is held
    assert!(
        CodexRefreshLock::try_acquire(&auth_dir)
            .expect("try_acquire")
            .is_none()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(lock.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let lock_path = lock.path().to_path_buf();
    drop(lock);
    // Lockfile is intentionally retained on Drop (no flock-unlink race)
    assert!(lock_path.exists());

    // Re-acquisition succeeds immediately after Drop
    let reacquired = CodexRefreshLock::try_acquire(&auth_dir)
        .expect("reacquire")
        .expect("lock must be free after drop");
    drop(reacquired);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Symlinked auth_dir rejected
        let victim_dir = tmp.path().join("victim_dir");
        fs::create_dir_all(&victim_dir).unwrap();
        let sym_auth = tmp.path().join("sym_auth_lock");
        symlink(&victim_dir, &sym_auth).unwrap();
        assert!(matches!(
            CodexRefreshLock::acquire(&sym_auth),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));

        // Symlinked .codex-refresh.lock rejected without touching victim
        let victim_file = tmp.path().join("victim_lock_target");
        fs::write(&victim_file, "keep-lock-victim").unwrap();
        let sym_lock_dir = tmp.path().join("sym_lock_file_dir");
        fs::create_dir_all(&sym_lock_dir).unwrap();
        symlink(&victim_file, sym_lock_dir.join(CODEX_REFRESH_LOCK_FILENAME)).unwrap();
        assert!(matches!(
            CodexRefreshLock::acquire(&sym_lock_dir),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(
            fs::read_to_string(&victim_file).unwrap(),
            "keep-lock-victim"
        );
    }
}

#[test]
fn ollama_credentials_parse_validation_disk_load_and_placeholder_quarantine() {
    let path = Path::new(OLLAMA_AUTH_FILENAME);

    let parsed = OllamaCredentials::parse("  ol_test_key_12345678  ").expect("parse");
    assert_eq!(parsed.schema_version, AUTH_SCHEMA_VERSION);
    assert_eq!(parsed.api_key.expose(), "ol_test_key_12345678");
    assert_eq!(parsed.api_key_hint().as_deref(), Some("ol_t...5678"));
    assert!(!format!("{parsed:?}").contains("ol_test_key_12345678"));
    assert!(parsed.validate().is_ok());

    // parse rejects empty, control chars, non-ASCII, internal spaces, and placeholder
    for bad_raw in [
        "",
        "   ",
        "ol_secret\r\n",
        "ol_secret\tkey",
        "ol_secret key",
        "ol_secret\u{00A0}key",
        PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
    ] {
        let err = OllamaCredentials::parse(bad_raw).expect_err("invalid raw key");
        let msg = err.to_string();
        assert!(
            matches!(err, CoreError::InvalidAuthCredentials { .. }),
            "expected InvalidAuthCredentials for {bad_raw:?}, got {err:?}"
        );
        assert!(
            msg.to_ascii_lowercase().contains("ollama"),
            "error should name ollama: {msg}"
        );
        assert!(
            !msg.contains("gemini.api_key") && !msg.contains("Gemini"),
            "error must never mention gemini: {msg}"
        );
        assert!(!msg.contains("ol_secret"));
        assert!(!format!("{err:?}").contains("ol_secret"));
    }

    let mut bad_ver = parsed.clone();
    bad_ver.schema_version = 99;
    assert!(matches!(
        bad_ver.validate(),
        Err(CoreError::UnsupportedAuthSchemaVersion {
            found: 99,
            supported: 1
        })
    ));

    // from_json_str valid
    let loaded = OllamaCredentials::from_json_str(
        r#"{"schema_version": 1, "api_key": "  ol_disk_key_98765432  "}"#,
        path,
    )
    .expect("valid json")
    .expect("some creds");
    assert_eq!(loaded.api_key.expose(), "ol_disk_key_98765432");

    // Missing/null/blank/clean-placeholder normalize to Ok(None)
    for none_json in [
        r#"{}"#,
        r#"{"schema_version": 1}"#,
        r#"{"schema_version": 1, "api_key": null}"#,
        r#"{"schema_version": 1, "api_key": ""}"#,
        r#"{"schema_version": 1, "api_key": "   "}"#,
        &format!(r#"{{"schema_version": 1, "api_key": "{PROXY_PLACEHOLDER_API_KEY}"}}"#),
        &format!(r#"{{"schema_version": 1, "api_key": "  {PROXY_PLACEHOLDER_API_KEY}  "}}"#),
    ] {
        assert_eq!(
            OllamaCredentials::from_json_str(none_json, path).unwrap(),
            None,
            "expected None for {none_json}"
        );
    }

    // Unsupported schema_version fails even with unknown future fields
    for bad_version in [0u32, 2, 99] {
        let json = format!(r#"{{"schema_version": {bad_version}, "future_field": true}}"#);
        assert!(matches!(
            OllamaCredentials::from_json_str(&json, path),
            Err(CoreError::UnsupportedAuthSchemaVersion {
                found,
                supported: 1
            }) if found == bad_version
        ));
    }

    // Control chars / non-ASCII / internal spaces / tainted placeholder fail with InvalidAuthCredentials
    for bad_key in [
        r"ol_bad_secret\r\n",
        r"ol_bad_secret\t",
        "ol_bad_secret space",
        "ol_bad_secret\u{00A0}nb",
        r"\tagy-companion-local\n",
    ] {
        let json = format!(r#"{{"schema_version": 1, "api_key": "{bad_key}"}}"#);
        let err = OllamaCredentials::from_json_str(&json, path).expect_err("must fail");
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        assert!(!err.to_string().contains("ol_bad_secret"));
        assert!(!format!("{err:?}").contains("ol_bad_secret"));
    }

    // Corrupt JSON -> ParseAuth without secret echo
    let corrupt = r#"{"schema_version": 1, "api_key": "ol_never_leak_corrupt", broken"#;
    let err = OllamaCredentials::from_json_str(corrupt, path).expect_err("corrupt json");
    assert!(matches!(err, CoreError::ParseAuth { .. }));
    assert!(!err.to_string().contains("ol_never_leak_corrupt"));
    assert!(!format!("{err:?}").contains("ol_never_leak_corrupt"));

    // Invalid UTF-8 bytes -> InvalidUtf8
    assert!(matches!(
        OllamaCredentials::from_json_bytes(&[0xff, 0xfe], path),
        Err(CoreError::Fs(FsError::InvalidUtf8 { .. }))
    ));
}

#[test]
fn file_auth_store_ollama_roundtrip_permissions_and_fail_closed_guards() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_path = tmp.path().join("agy-companion").join("config.json");
    let store = FileAuthStore::for_config_path(&cfg_path).expect("store");
    let auth_dir = store.auth_dir().expect("auth_dir").to_path_buf();

    // Day-0 missing auth/ returns Ok(None) / Missing without creating auth/
    assert_eq!(store.load_ollama().expect("day-0 load"), None);
    assert_eq!(store.inspect_ollama_stamp(), FileStamp::Missing);
    assert_eq!(
        store.load_ollama_with_stamp().expect("day-0 stamp"),
        (FileStamp::Missing, None)
    );
    assert!(!auth_dir.exists());
    store.clear_ollama().expect("idempotent clear");
    assert!(!auth_dir.exists());

    // Save creates auth/ (0700) and ollama.json (0600) with zero leftover temp files
    let creds = OllamaCredentials::parse("ol_store_roundtrip_01").unwrap();
    store.save_ollama(&creds).expect("save ollama");
    assert_eq!(store.load_ollama().expect("reload"), Some(creds.clone()));
    let (stamp, stamped) = store.load_ollama_with_stamp().expect("load_with_stamp");
    assert!(matches!(stamp, FileStamp::Present { .. }));
    assert_eq!(stamped, Some(creds.clone()));

    let leftover_temps: Vec<_> = fs::read_dir(&auth_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftover_temps.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.ollama_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(store.ollama_path(), fs::Permissions::from_mode(0o644)).unwrap();
        let rotated = OllamaCredentials::parse("ol_store_roundtrip_02").unwrap();
        store.save_ollama(&rotated).expect("resave tightens");
        assert_eq!(
            fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.ollama_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(store.load_ollama().unwrap(), Some(rotated.clone()));

        // Invalid credentials fail without mutating disk
        let mut bad_creds = rotated.clone();
        bad_creds.schema_version = 99;
        assert!(matches!(
            store.save_ollama(&bad_creds),
            Err(CoreError::UnsupportedAuthSchemaVersion { .. })
        ));
        assert_eq!(store.load_ollama().unwrap(), Some(rotated));
    }

    // Clear removes ollama.json idempotently
    store.clear_ollama().expect("clear ollama");
    assert!(!store.ollama_path().exists());
    assert_eq!(store.load_ollama().expect("after clear"), None);
    store.clear_ollama().expect("second clear");

    // Oversized (> 64 KiB) rejected
    fs::write(
        store.ollama_path(),
        vec![b' '; (MAX_AUTH_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    assert!(matches!(
        store.load_ollama(),
        Err(CoreError::Fs(FsError::SizeLimitExceeded {
            max_bytes: MAX_AUTH_FILE_BYTES,
            ..
        }))
    ));
    fs::remove_file(store.ollama_path()).unwrap();

    // Directory at ollama.json rejected
    fs::create_dir(store.ollama_path()).unwrap();
    assert_eq!(
        store.inspect_ollama_stamp(),
        FileStamp::Rejected(RejectedReason::NotRegularFile)
    );
    assert!(matches!(
        store.load_ollama(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        store.save_ollama(&creds),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        store.clear_ollama(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    fs::remove_dir(store.ollama_path()).unwrap();

    // Regular file at auth/ rejected
    let file_as_dir_root = tmp.path().join("file_as_dir_ollama");
    fs::create_dir_all(&file_as_dir_root).unwrap();
    fs::write(file_as_dir_root.join(AUTH_DIR_NAME), "not-a-dir").unwrap();
    let file_as_dir_store =
        FileAuthStore::for_config_path(&file_as_dir_root.join("config.json")).unwrap();
    assert_eq!(
        file_as_dir_store.inspect_ollama_stamp(),
        FileStamp::Rejected(RejectedReason::NotRegularFile)
    );
    assert!(matches!(
        file_as_dir_store.load_ollama(),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));
    assert!(matches!(
        file_as_dir_store.save_ollama(&creds),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));
    assert!(matches!(
        file_as_dir_store.clear_ollama(),
        Err(CoreError::Fs(FsError::NotDirectory { .. }))
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // Symlinked ollama.json rejected without touching victim
        let victim = tmp.path().join("victim-ollama.json");
        fs::write(&victim, "keep-victim-intact").unwrap();
        symlink(&victim, store.ollama_path()).unwrap();
        assert_eq!(
            store.inspect_ollama_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            store.load_ollama(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.save_ollama(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.clear_ollama(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep-victim-intact");
        fs::remove_file(store.ollama_path()).unwrap();

        // Dangling symlink rejected
        symlink(tmp.path().join("nonexistent-ollama"), store.ollama_path()).unwrap();
        assert_eq!(
            store.inspect_ollama_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            store.load_ollama(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.save_ollama(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.clear_ollama(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        fs::remove_file(store.ollama_path()).unwrap();

        // Symlinked auth/ rejected
        let sym_root = tmp.path().join("sym_ollama_auth");
        fs::create_dir_all(&sym_root).unwrap();
        let real_dir = tmp.path().join("real_ollama_auth");
        fs::create_dir_all(&real_dir).unwrap();
        symlink(&real_dir, sym_root.join(AUTH_DIR_NAME)).unwrap();
        let sym_store = FileAuthStore::for_config_path(&sym_root.join("config.json")).unwrap();
        assert_eq!(
            sym_store.inspect_ollama_stamp(),
            FileStamp::Rejected(RejectedReason::Symlink)
        );
        assert!(matches!(
            sym_store.load_ollama(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_store.save_ollama(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));

        // FIFO at ollama.json rejected without hanging
        let fifo_store =
            FileAuthStore::for_config_path(&tmp.path().join("ollama_fifo").join("config.json"))
                .unwrap();
        fs::create_dir_all(fifo_store.auth_dir().unwrap()).unwrap();
        let fifo_path = fifo_store.ollama_path();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo_path)
                .status()
                .expect("mkfifo")
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let cloned = fifo_store.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(cloned.load_ollama());
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("load_ollama must not hang on FIFO");
        handle.join().expect("join");
        assert!(matches!(
            res,
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
    }
}

#[test]
fn memory_auth_store_ollama_roundtrip_and_validation() {
    let store = MemoryAuthStore::new();
    assert_eq!(store.load_ollama().unwrap(), None);

    let creds = OllamaCredentials::parse("ol_mem_key_00012345").unwrap();
    store.save_ollama(&creds).unwrap();
    assert_eq!(store.load_ollama().unwrap(), Some(creds.clone()));

    let mut bad = creds.clone();
    bad.api_key = SecretString::new("bad\nkey");
    assert!(matches!(
        store.save_ollama(&bad),
        Err(CoreError::InvalidAuthCredentials { .. })
    ));
    assert_eq!(store.load_ollama().unwrap(), Some(creds));

    store.clear_ollama().unwrap();
    assert_eq!(store.load_ollama().unwrap(), None);

    let seeded = MemoryAuthStore::with_ollama_key(SecretString::new("ol_seeded_12345678"));
    assert_eq!(
        seeded.load_ollama().unwrap().unwrap().api_key.expose(),
        "ol_seeded_12345678"
    );
}

#[test]
fn opencode_go_key_errors_name_opencode_go_not_ollama() {
    let path = std::path::Path::new("/tmp/auth/opencode-go.json");
    let errors = [
        OpenCodeGoCredentials::parse("agy-companion-local").unwrap_err(),
        OpenCodeGoCredentials::parse("bad key").unwrap_err(),
        OpenCodeGoCredentials::from_json_str(r#"{"schema_version":1,"api_key":"a b"}"#, path)
            .unwrap_err(),
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(msg.contains("OpenCode Go API key"), "{msg}");
        assert!(!msg.to_lowercase().contains("ollama"), "{msg}");
    }
    let creds = OpenCodeGoCredentials::parse(" sk-ocgo-1234 ").unwrap();
    assert_eq!(creds.api_key.expose(), "sk-ocgo-1234");
    let round_trip = serde_json::to_string(&creds).unwrap();
    assert_eq!(
        OpenCodeGoCredentials::from_json_str(&round_trip, path).unwrap(),
        Some(creds)
    );
    // Ollama wording is unchanged.
    assert!(
        OllamaCredentials::parse("bad key")
            .unwrap_err()
            .to_string()
            .contains("ollama api_key")
    );
}

#[test]
fn bearer_api_key_enforces_max_length_for_opencode_go_and_ollama() {
    let path = std::path::Path::new("/tmp/auth/bearer.json");
    let exact_max = "k".repeat(MAX_BEARER_API_KEY_BYTES);
    let too_long = "k".repeat(MAX_BEARER_API_KEY_BYTES + 1);

    let ocgo_ok = OpenCodeGoCredentials::parse(&exact_max).expect("exact max ocgo key");
    assert!(ocgo_ok.validate().is_ok());
    let ollama_ok = OllamaCredentials::parse(&exact_max).expect("exact max ollama key");
    assert!(ollama_ok.validate().is_ok());

    for err in [
        OpenCodeGoCredentials::parse(&too_long).unwrap_err(),
        OpenCodeGoCredentials::new(SecretString::new(&too_long))
            .validate()
            .unwrap_err(),
        OpenCodeGoCredentials::from_json_str(
            &format!(r#"{{"schema_version":1,"api_key":"{too_long}"}}"#),
            path,
        )
        .unwrap_err(),
    ] {
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        let msg = err.to_string();
        assert!(msg.contains("OpenCode Go API key"), "{msg}");
        assert!(msg.contains("maximum length"), "{msg}");
        assert!(!msg.contains(&too_long), "must not echo key");
    }

    for err in [
        OllamaCredentials::parse(&too_long).unwrap_err(),
        OllamaCredentials::new(SecretString::new(&too_long))
            .validate()
            .unwrap_err(),
        OllamaCredentials::from_json_str(
            &format!(r#"{{"schema_version":1,"api_key":"{too_long}"}}"#),
            path,
        )
        .unwrap_err(),
    ] {
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        let msg = err.to_string();
        assert!(msg.contains("ollama api_key"), "{msg}");
        assert!(msg.contains("maximum length"), "{msg}");
        assert!(!msg.contains(&too_long), "must not echo key");
    }
}

#[test]
fn openrouter_auth_path_and_credentials_validation_redaction_and_disk_parsing() {
    assert_eq!(
        openrouter_auth_path(Path::new("/tmp/agy-companion/config.json")).unwrap(),
        PathBuf::from("/tmp/agy-companion/auth/openrouter.json")
    );
    assert!(openrouter_auth_path(Path::new("../config.json")).is_err());

    // validate_openrouter_api_key accepts valid keys, trims ASCII spaces, and rejects invalid/oversized/placeholder
    assert_eq!(
        validate_openrouter_api_key("  sk-or-v1-abc123456789xyz  ").unwrap(),
        "sk-or-v1-abc123456789xyz"
    );
    let exact_max = "k".repeat(MAX_OPENROUTER_API_KEY_BYTES);
    assert_eq!(validate_openrouter_api_key(&exact_max).unwrap(), exact_max);

    let too_long = "k".repeat(MAX_OPENROUTER_API_KEY_BYTES + 1);
    for bad in [
        "",
        "   ",
        "sk-or-v1 bad key",
        "sk-or-v1\nkey",
        "sk-or-v1\r\nkey",
        "sk-or-v1\tkey",
        "sk-or-v1\0key",
        "sk-or-v1-émoji",
        PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
        too_long.as_str(),
    ] {
        let err =
            validate_openrouter_api_key(bad).expect_err(&format!("expected rejection for {bad:?}"));
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        assert!(!err.to_string().contains("sk-or-v1"));
    }

    // Custom Debug never leaks plaintext secret
    let creds = OpenRouterCredentials::parse("sk-or-v1-super-secret-value-9999").unwrap();
    assert_eq!(creds.schema_version, OPENROUTER_CREDENTIALS_SCHEMA_VERSION);
    assert_eq!(creds.api_key_hint().as_deref(), Some("sk-o...9999"));
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("super-secret-value"));
    assert!(!dbg.contains("sk-or-v1"));

    // Disk parser handles missing/null/empty/placeholder as Ok(None), rejects future schema and control chars
    let path = Path::new("openrouter.json");
    for none_json in [
        r#"{}"#,
        r#"{"schema_version": 1}"#,
        r#"{"schema_version": 1, "api_key": null}"#,
        r#"{"schema_version": 1, "api_key": ""}"#,
        r#"{"schema_version": 1, "api_key": "   "}"#,
        &format!(r#"{{"schema_version": 1, "api_key": "{PROXY_PLACEHOLDER_API_KEY}"}}"#),
        &format!(r#"{{"schema_version": 1, "api_key": "  {PROXY_PLACEHOLDER_API_KEY}  "}}"#),
    ] {
        assert_eq!(
            OpenRouterCredentials::from_json_str(none_json, path).unwrap(),
            None
        );
    }

    let loaded = OpenRouterCredentials::from_json_str(
        r#"{"schema_version": 1, "api_key": "  sk-or-v1-diskkey1234  "}"#,
        path,
    )
    .unwrap()
    .unwrap();
    assert_eq!(loaded.api_key.expose(), "sk-or-v1-diskkey1234");

    assert!(matches!(
        OpenRouterCredentials::from_json_str(
            r#"{"schema_version": 2, "api_key": "sk-or-v1-valid"}"#,
            path
        ),
        Err(CoreError::UnsupportedAuthSchemaVersion {
            found: 2,
            supported: 1
        })
    ));
    let parse_err =
        OpenRouterCredentials::from_json_str(r#"{"api_key": "sk-or-v1-secret-bad"#, path)
            .unwrap_err();
    assert!(matches!(parse_err, CoreError::ParseAuth { .. }));
    assert!(!parse_err.to_string().contains("sk-or-v1-secret-bad"));
}

#[test]
fn file_and_memory_auth_store_openrouter_roundtrip_0600_and_symlink_guards() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let store = FileAuthStore::for_config_path(&cfg_path).unwrap();

    assert_eq!(store.load_openrouter().unwrap(), None);
    assert_eq!(store.inspect_openrouter_stamp(), FileStamp::Missing);
    let (stamp, creds_opt) = store.load_openrouter_with_stamp().unwrap();
    assert_eq!(stamp, FileStamp::Missing);
    assert_eq!(creds_opt, None);
    store.clear_openrouter().unwrap();

    let creds = OpenRouterCredentials::parse("sk-or-v1-file-roundtrip-8888").unwrap();
    store.save_openrouter(&creds).unwrap();
    assert_eq!(store.load_openrouter().unwrap(), Some(creds.clone()));
    let (present_stamp, loaded_opt) = store.load_openrouter_with_stamp().unwrap();
    assert!(matches!(present_stamp, FileStamp::Present { .. }));
    assert_eq!(loaded_opt, Some(creds.clone()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let auth_mode = fs::metadata(store.auth_dir().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(store.openrouter_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(auth_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        // Symlinked openrouter.json rejected
        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();
        fs::remove_file(store.openrouter_path()).unwrap();
        symlink(&victim, store.openrouter_path()).unwrap();
        assert!(matches!(
            store.load_openrouter(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.save_openrouter(&creds),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.clear_openrouter(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        fs::remove_file(store.openrouter_path()).unwrap();
    }

    // Re-save and clear
    store.save_openrouter(&creds).unwrap();
    store.clear_openrouter().unwrap();
    assert_eq!(store.load_openrouter().unwrap(), None);

    // MemoryAuthStore roundtrip
    let mem = MemoryAuthStore::new();
    assert_eq!(mem.load_openrouter().unwrap(), None);
    mem.save_openrouter(&creds).unwrap();
    assert_eq!(mem.load_openrouter().unwrap(), Some(creds.clone()));
    let mut bad = creds;
    bad.api_key = SecretString::new("sk-or-v1-bad\nkey");
    assert!(matches!(
        mem.save_openrouter(&bad),
        Err(CoreError::InvalidAuthCredentials { .. })
    ));
    mem.clear_openrouter().unwrap();
    assert_eq!(mem.load_openrouter().unwrap(), None);

    let seeded = MemoryAuthStore::with_openrouter_key(SecretString::new("sk-or-v1-seeded-1234"));
    assert_eq!(
        seeded.load_openrouter().unwrap().unwrap().api_key.expose(),
        "sk-or-v1-seeded-1234"
    );
}

#[test]
fn custom_endpoints_credentials_validation_redaction_and_disk_parsing() {
    use std::collections::BTreeMap;

    assert_eq!(
        custom_endpoint_auth_path(Path::new("/tmp/agy-companion/config.json"), "deepseek").unwrap(),
        PathBuf::from("/tmp/agy-companion/auth/custom-deepseek.json")
    );
    assert!(custom_endpoint_auth_path(Path::new("../config.json"), "deepseek").is_err());
    assert!(custom_endpoint_auth_path(Path::new("/tmp/cfg.json"), "bad--id").is_err());
    assert_eq!(
        parse_custom_endpoint_auth_filename("custom-deepseek.json"),
        Some("deepseek")
    );
    assert_eq!(
        parse_custom_endpoint_auth_filename("custom-bad--id.json"),
        None
    );
    assert_eq!(parse_custom_endpoint_auth_filename("openrouter.json"), None);

    assert_eq!(
        validate_custom_endpoint_api_key("  sk-ds-1234567890abcd  ").unwrap(),
        "sk-ds-1234567890abcd"
    );
    for bad in [
        "",
        "   ",
        "sk bad key",
        "sk\nkey",
        "sk\r\nkey",
        "sk\tkey",
        "sk\0key",
        "sk-émoji",
        PROXY_PLACEHOLDER_API_KEY,
        &"k".repeat(MAX_OPENROUTER_API_KEY_BYTES + 1),
    ] {
        let err = validate_custom_endpoint_api_key(bad).unwrap_err();
        assert!(matches!(err, CoreError::InvalidAuthCredentials { .. }));
        assert!(!err.to_string().contains("sk-"));
    }

    let single = CustomEndpointCredentials::new(SecretString::new("sk-deepseek-super-secret-9999"));
    assert_eq!(single.schema_version, 1);
    let single_dbg = format!("{single:?}");
    assert!(single_dbg.contains("[REDACTED]"));
    assert!(!single_dbg.contains("super-secret"));

    let mut keys = BTreeMap::new();
    keys.insert(
        "deepseek".to_string(),
        SecretString::new("sk-deepseek-super-secret-value-9999"),
    );
    let creds = CustomEndpointsCredentials::new(keys);
    assert_eq!(
        creds.api_key_hint("deepseek").as_deref(),
        Some("sk-d...9999")
    );
    assert_eq!(creds.api_key_hint("missing"), None);
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("deepseek"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("super-secret-value"));

    let path = Path::new("custom-deepseek.json");
    for none_json in [
        r#"{}"#,
        r#"{"schema_version": 1, "api_key": null}"#,
        r#"{"schema_version": 1, "api_key": "  "}"#,
        &format!(r#"{{"schema_version": 1, "api_key": "{PROXY_PLACEHOLDER_API_KEY}"}}"#),
    ] {
        assert_eq!(
            CustomEndpointCredentials::from_json_str(none_json, path).unwrap(),
            None
        );
    }

    assert!(matches!(
        CustomEndpointCredentials::from_json_str(
            r#"{"schema_version": 2, "api_key": "sk-123"}"#,
            path
        ),
        Err(CoreError::UnsupportedAuthSchemaVersion {
            found: 2,
            supported: 1
        })
    ));

    let parse_err = CustomEndpointCredentials::from_json_str(r#"{"api_key": "sk-secret-bad"#, path)
        .unwrap_err();
    assert!(matches!(parse_err, CoreError::ParseAuth { .. }));
    assert!(!parse_err.to_string().contains("sk-secret-bad"));
}

#[test]
fn file_and_memory_auth_store_custom_endpoints_roundtrip_0600_concurrency_and_symlink_guards() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let store = FileAuthStore::for_config_path(&cfg_path).unwrap();

    assert_eq!(store.load_custom_endpoints_credentials().unwrap(), None);
    assert_eq!(
        store.inspect_custom_endpoint_stamp("deepseek"),
        FileStamp::Missing
    );
    store.clear_custom_endpoints_credentials().unwrap();

    store
        .set_custom_endpoint_api_key("deepseek", SecretString::new("sk-ds-secret-1111"))
        .unwrap();
    store
        .set_custom_endpoint_api_key("my-vllm", SecretString::new("sk-vllm-secret-2222"))
        .unwrap();

    let ds_path = store.custom_endpoint_path("deepseek").unwrap();
    let vllm_path = store.custom_endpoint_path("my-vllm").unwrap();
    assert!(ds_path.is_file());
    assert!(vllm_path.is_file());

    let loaded = store
        .load_custom_endpoints_credentials()
        .unwrap()
        .expect("saved");
    assert_eq!(loaded.keys.len(), 2);
    assert_eq!(
        loaded.get("deepseek").unwrap().expose(),
        "sk-ds-secret-1111"
    );
    assert_eq!(
        store
            .load_custom_endpoint_api_key("my-vllm")
            .unwrap()
            .unwrap()
            .expose(),
        "sk-vllm-secret-2222"
    );
    assert!(matches!(
        store.inspect_custom_endpoint_stamp("deepseek"),
        FileStamp::Present { .. }
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let auth_mode = fs::metadata(store.auth_dir().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&ds_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(auth_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Removing one key deletes only its own file and leaves the sibling untouched
    store.remove_custom_endpoint_api_key("deepseek").unwrap();
    assert!(!ds_path.exists());
    assert!(vllm_path.exists());
    let after_one = store
        .load_custom_endpoints_credentials()
        .unwrap()
        .expect("one remaining");
    assert_eq!(after_one.keys.len(), 1);
    store.remove_custom_endpoint_api_key("my-vllm").unwrap();
    assert!(!vllm_path.exists());
    assert_eq!(store.load_custom_endpoints_credentials().unwrap(), None);

    // Concurrent multi-thread writes to distinct per-endpoint files preserve all keys
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let s = store.clone();
            std::thread::spawn(move || {
                s.set_custom_endpoint_api_key(
                    &format!("ep-{i}"),
                    SecretString::new(format!("sk-concurrent-{i}-0000")),
                )
                .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let concurrent = store
        .load_custom_endpoints_credentials()
        .unwrap()
        .expect("concurrent keys");
    assert_eq!(concurrent.keys.len(), 8);
    for i in 0..8 {
        assert_eq!(
            concurrent.get(&format!("ep-{i}")).unwrap().expose(),
            format!("sk-concurrent-{i}-0000")
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let victim = tmp.path().join("victim-custom.json");
        fs::write(&victim, b"untouched").unwrap();
        let sym_path = store.custom_endpoint_path("deepseek").unwrap();
        symlink(&victim, &sym_path).unwrap();
        assert!(matches!(
            store.load_custom_endpoint_api_key("deepseek"),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.set_custom_endpoint_api_key("deepseek", SecretString::new("sk-fail")),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.remove_custom_endpoint_api_key("deepseek"),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        fs::remove_file(&sym_path).unwrap();
    }

    // MemoryAuthStore roundtrip
    let mem = MemoryAuthStore::new();
    assert_eq!(mem.load_custom_endpoints_credentials().unwrap(), None);
    mem.set_custom_endpoint_api_key("deepseek", SecretString::new("sk-mem-1234"))
        .unwrap();
    assert_eq!(
        mem.load_custom_endpoint_api_key("deepseek")
            .unwrap()
            .unwrap()
            .expose(),
        "sk-mem-1234"
    );
    mem.remove_custom_endpoint_api_key("deepseek").unwrap();
    assert_eq!(mem.load_custom_endpoints_credentials().unwrap(), None);
}
