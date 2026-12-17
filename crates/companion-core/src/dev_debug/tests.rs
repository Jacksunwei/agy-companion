use std::fs::{self, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::config::{Config, CoreError};
use crate::fs_safe::FsError;

#[test]
fn debug_config_defaults_and_missing_file_returns_disabled_default() {
    let tmp = TempDir::new().expect("temp dir");
    let path = tmp.path().join(DEBUG_CONFIG_FILENAME);

    let cfg = DebugConfig::load_or_default(&path).expect("missing file returns default");
    assert_eq!(cfg.schema_version, DEBUG_CONFIG_SCHEMA_VERSION);
    assert!(!cfg.enabled);
    assert_eq!(cfg.ttl_secs, DEFAULT_DEBUG_TTL_SECS);
    assert_eq!(cfg.ttl_secs, 86_400);
    assert!(!path.exists(), "load_or_default must not create debug.json");
}

#[test]
fn debug_config_validation_and_parsing_fail_closed() {
    let tmp = TempDir::new().expect("temp dir");
    let path = tmp.path().join(DEBUG_CONFIG_FILENAME);

    // Partial JSON fills defaults cleanly.
    let partial = DebugConfig::from_json_str(r#"{"enabled": true}"#, &path).expect("partial");
    assert!(partial.enabled);
    assert_eq!(partial.schema_version, 1);
    assert_eq!(partial.ttl_secs, DEFAULT_DEBUG_TTL_SECS);

    // Wrong schema version fails closed with UnsupportedSchemaVersion.
    let err = DebugConfig::from_json_str(r#"{"schema_version": 99, "enabled": true}"#, &path)
        .expect_err("wrong schema_version must fail");
    assert!(matches!(
        err,
        CoreError::UnsupportedSchemaVersion {
            found: 99,
            supported: 1
        }
    ));

    // Unknown fields rejected by deny_unknown_fields.
    let err = DebugConfig::from_json_str(r#"{"enabled": true, "extra_field": 1}"#, &path)
        .expect_err("unknown field must fail");
    assert!(matches!(err, CoreError::ParseConfig { .. }));

    // ttl_secs bounds: 0 and > MAX_DEBUG_TTL_SECS fail closed.
    let err_zero =
        DebugConfig::from_json_str(r#"{"ttl_secs": 0}"#, &path).expect_err("ttl_secs=0 must fail");
    assert!(matches!(err_zero, CoreError::InvalidField { .. }));

    let too_big = MAX_DEBUG_TTL_SECS + 1;
    let err_max = DebugConfig::from_json_str(&format!(r#"{{"ttl_secs": {too_big}}}"#), &path)
        .expect_err("ttl_secs > max must fail");
    assert!(matches!(err_max, CoreError::InvalidField { .. }));

    // Boundary ttl_secs values succeed.
    assert!(DebugConfig::from_json_str(r#"{"ttl_secs": 1}"#, &path).is_ok());
    assert!(
        DebugConfig::from_json_str(&format!(r#"{{"ttl_secs": {MAX_DEBUG_TTL_SECS}}}"#), &path)
            .is_ok()
    );

    // Invalid UTF-8 rejected.
    let bad_bytes_path = tmp.path().join("bad.json");
    fs::write(&bad_bytes_path, [0xff, 0xfe]).expect("write invalid utf8");
    assert!(matches!(
        DebugConfig::load_or_default(&bad_bytes_path),
        Err(CoreError::Fs(FsError::InvalidUtf8 { .. }))
    ));

    // Traversal rejected.
    assert!(matches!(
        DebugConfig::load_or_default(Path::new("../escape/debug.json")),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
}

#[test]
fn debug_config_save_secure_roundtrip_and_rejects_symlinks_and_fifos() {
    let tmp = TempDir::new().expect("temp dir");
    let nested_dir = tmp.path().join("cfg");
    let cfg_path = nested_dir.join(DEBUG_CONFIG_FILENAME);

    let cfg = DebugConfig {
        schema_version: DEBUG_CONFIG_SCHEMA_VERSION,
        enabled: true,
        ttl_secs: 3600,
    };
    cfg.save_secure(&cfg_path).expect("save_secure");

    let loaded = DebugConfig::load_or_default(&cfg_path).expect("load back");
    assert_eq!(loaded, cfg);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let file_mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(&nested_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);

        let link_path = tmp.path().join("link-debug.json");
        symlink(&cfg_path, &link_path).expect("symlink");
        assert!(matches!(
            DebugConfig::load_or_default(&link_path),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            cfg.save_secure(&link_path),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));

        let fifo_path = tmp.path().join("fifo-debug.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert!(matches!(
            DebugConfig::load_or_default(&fifo_path),
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
        assert!(matches!(
            cfg.save_secure(&fifo_path),
            Err(CoreError::Fs(FsError::NotRegularFile { .. }))
        ));
    }
}

#[test]
fn path_resolution_mirrors_config_and_runtime_data_dir_rules() {
    assert_eq!(
        debug_config_path_for_config(Path::new("/tmp/agy/config.json")).unwrap(),
        PathBuf::from("/tmp/agy/debug.json")
    );
    assert_eq!(
        debug_config_path_for_config(Path::new("config.json")).unwrap(),
        PathBuf::from("./debug.json")
    );
    assert!(matches!(
        debug_config_path_for_config(Path::new("../config.json")),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
    assert!(matches!(
        debug_config_path_for_config(Path::new("")),
        Err(CoreError::Fs(FsError::EmptyPath))
    ));

    let tmp = TempDir::new().expect("tempdir");

    let mut cfg = Config {
        usage_dir: Some(tmp.path().join("usage")),
        ..Default::default()
    };
    assert_eq!(
        debug_cache_dir_for_config_with_default(&cfg, || unreachable!()).unwrap(),
        tmp.path().join("debug")
    );

    let custom = tmp.path().join("explicit_usage");
    cfg.usage_dir = Some(custom.clone());
    assert_eq!(
        debug_cache_dir_for_config_with_default(&cfg, || unreachable!()).unwrap(),
        custom.join("debug")
    );

    cfg.usage_dir = Some(PathBuf::from("usage"));
    assert_eq!(
        debug_cache_dir_for_config_with_default(&cfg, || unreachable!()).unwrap(),
        PathBuf::from("usage/debug")
    );

    #[cfg(unix)]
    {
        cfg.usage_dir = Some(PathBuf::from("/usage"));
        assert_eq!(
            debug_cache_dir_for_config_with_default(&cfg, || unreachable!()).unwrap(),
            PathBuf::from("/usage/debug")
        );
    }

    cfg.usage_dir = Some(PathBuf::from("../escape/usage"));
    assert!(matches!(
        debug_cache_dir_for_config_with_default(&cfg, || unreachable!()),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));

    cfg.usage_dir = None;
    let fake_default = tmp.path().join("xdg-data");
    assert_eq!(
        debug_cache_dir_for_config_with_default(&cfg, || Ok(fake_default.clone())).unwrap(),
        fake_default.join("debug")
    );
}

#[test]
fn redact_headers_masks_all_sensitive_headers_and_preserves_bearer_prefix() {
    let aiza = concat!("AIza", "SyExampleKey12345678901234567890123");
    let custom_trace = format!("key={aiza}");
    let headers = [
        ("Authorization", "Bearer super-secret-oauth-token-123456"),
        ("Proxy-Authorization", "Basic dXNlcjpwYXNz"),
        ("X-Goog-Api-Key", aiza),
        ("x-api-key", "sk-secret-key"),
        ("Api-Key", "ocgo-secret"),
        ("X-Sidecar-Token", "sidecar-secret"),
        ("X-Codeium-Csrf-Token", "csrf-1"),
        ("X-Antigravity-Csrf-Token", "csrf-2"),
        ("Cookie", "session=abc"),
        ("Set-Cookie", "session=xyz; HttpOnly"),
        ("X-Goog-AuthUser", "0"),
        ("X-Goog-User-Project", "billing-project-id"),
        ("Content-Type", "application/json"),
        ("X-Custom-Trace", custom_trace.as_str()),
    ];

    let redacted = redact_headers(headers);
    assert_eq!(
        redacted.get("authorization").map(String::as_str),
        Some("Bearer <redacted>")
    );
    assert_eq!(
        redacted.get("proxy-authorization").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-goog-api-key").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-api-key").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("api-key").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-sidecar-token").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-codeium-csrf-token").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-antigravity-csrf-token").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("cookie").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("set-cookie").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-goog-authuser").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("x-goog-user-project").map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        redacted.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        redacted.get("x-custom-trace").map(String::as_str),
        Some("key=AIza<redacted>")
    );
}

#[test]
fn redact_url_or_path_and_secret_patterns_scrub_credentials_preserving_non_secrets() {
    let aiza = concat!("AIza", "SyExampleKey12345678901234567890123");
    let url = format!(
        "https://user:pass@generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?key={aiza}&alt=sse&API_KEY=other&token=t1&access_token=a1&refresh_token=r1&auth=au&secret=s1&code=c1&client_secret=cs&apikey=ak"
    );
    let redacted = redact_url_or_path(&url);
    assert_eq!(
        redacted,
        "https://<redacted>:<redacted>@generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?key=<redacted>&alt=sse&API_KEY=<redacted>&token=<redacted>&access_token=<redacted>&refresh_token=<redacted>&auth=<redacted>&secret=<redacted>&code=<redacted>&client_secret=<redacted>&apikey=<redacted>"
    );

    let rel = "/v1beta/models/gemini-2.5-flash:generateContent?alt=sse&key=secret123#frag";
    assert_eq!(
        redact_url_or_path(rel),
        "/v1beta/models/gemini-2.5-flash:generateContent?alt=sse&key=<redacted>#frag"
    );

    let bearer = "Bearer abcdefghijklmnop123456";
    let msg = format!(
        r#"{{"err":"auth failed with {aiza} and \"{bearer}\" and short Bearer abc and AIzaShort"}}"#
    );
    let scrubbed = redact_secret_patterns(&msg);
    assert!(!scrubbed.contains(aiza));
    assert!(!scrubbed.contains("abcdefghijklmnop123456"));
    assert!(scrubbed.contains("AIza<redacted>"));
    assert!(scrubbed.contains(r#"\"Bearer <redacted>\""#));
    assert!(scrubbed.contains("Bearer abc"));
    assert!(scrubbed.contains("AIzaShort"));
    // Idempotent on already-redacted text.
    assert_eq!(redact_secret_patterns(&scrubbed), scrubbed);
}

#[test]
fn redact_bearer_multi_space_and_tab_in_text_and_json_body() {
    let multi_space = "auth=Bearer  secret_token_123456";
    assert_eq!(
        redact_secret_patterns(multi_space),
        "auth=Bearer <redacted>"
    );

    let tabbed = "auth=bearer\t\tsecret_token_abcdef";
    assert_eq!(redact_secret_patterns(tabbed), "auth=Bearer <redacted>");

    let json_payload =
        br#"{"multi":"Bearer  secret_token_123456","tab":"Bearer\tsecret_token_abcdef"}"#;
    let body = CapturedHttpBody::from_json_bytes(json_payload, json_payload.len() as u64, false);
    assert_eq!(body.format, CapturedBodyFormat::Json);
    assert_eq!(
        body.json,
        Some(json!({
            "multi": "Bearer <redacted>",
            "tab": "Bearer <redacted>"
        }))
    );

    let hdrs = redact_headers([("Authorization", "Bearer\tsecret_token_123456")]);
    assert_eq!(
        hdrs.get("authorization").map(String::as_str),
        Some("Bearer <redacted>")
    );
}

#[test]
fn captured_http_body_formats_json_sse_ndjson_text_binary_omitted_and_truncates() {
    let aiza = concat!("AIza", "SyExampleKey12345678901234567890123");

    // JSON
    let json_bytes = format!(r#"{{"msg":"hello {aiza}","ok":true}}"#).into_bytes();
    let json_body = CapturedHttpBody::from_bytes(
        &json_bytes,
        Some("application/json; charset=utf-8"),
        json_bytes.len() as u64,
        false,
    );
    assert_eq!(json_body.format, CapturedBodyFormat::Json);
    assert!(!json_body.truncated);
    assert_eq!(
        json_body.json,
        Some(json!({"msg": "hello AIza<redacted>", "ok": true}))
    );

    // SSE
    let sse_bytes =
        b"event: message\r\ndata: {\"text\":\"Bearer supersecretbearer12345\"}\r\n\r\ndata: [DONE]\r\n\r\n";
    let sse_body = CapturedHttpBody::from_bytes(
        sse_bytes,
        Some("text/event-stream"),
        sse_bytes.len() as u64,
        false,
    );
    assert_eq!(sse_body.format, CapturedBodyFormat::Sse);
    assert_eq!(
        sse_body.events,
        Some(vec![json!({"text": "Bearer <redacted>"}), json!("[DONE]"),])
    );

    // NDJSON
    let ndjson_bytes = b"{\"a\":1}\n\n{\"b\":\"hello\"}\n".to_vec();
    let ndjson_body = CapturedHttpBody::from_bytes(
        &ndjson_bytes,
        Some("application/x-ndjson"),
        ndjson_bytes.len() as u64,
        false,
    );
    assert_eq!(ndjson_body.format, CapturedBodyFormat::Ndjson);
    assert_eq!(
        ndjson_body.events,
        Some(vec![json!({"a": 1}), json!({"b": "hello"})])
    );

    // Binary base64
    let bin = [0xff_u8, 0x00, 0xfe, 0x01];
    let bin_body = CapturedHttpBody::from_bytes(&bin, None, bin.len() as u64, false);
    assert_eq!(bin_body.format, CapturedBodyFormat::BinaryBase64);
    assert_eq!(bin_body.base64.as_deref(), Some("/wD+AQ=="));

    // Omitted
    let omitted = CapturedHttpBody::omitted("compressed response body", 512);
    assert_eq!(omitted.format, CapturedBodyFormat::Omitted);
    assert_eq!(
        omitted.omitted_reason.as_deref(),
        Some("compressed response body")
    );
    assert_eq!(omitted.total_bytes, 512);

    // Truncated JSON omits parsed `json` and falls back to `text` with `truncated: true`.
    let trunc = CapturedHttpBody::from_bytes(
        br#"{"hello":"world"}"#,
        Some("application/json"),
        10_000,
        true,
    );
    assert_eq!(trunc.format, CapturedBodyFormat::Text);
    assert!(trunc.truncated);
    assert_eq!(trunc.total_bytes, 10_000);
    assert!(trunc.json.is_none());
    assert!(trunc.events.is_none());
    assert_eq!(trunc.text.as_deref(), Some(r#"{"hello":"world"}"#));

    // Payloads larger than 4 MiB are preserved in full without truncation.
    let large_len = 5 * 1024 * 1024;
    let large = vec![b'a'; large_len];
    let preserved =
        CapturedHttpBody::from_bytes(&large, Some("text/plain"), large.len() as u64, false);
    assert!(!preserved.truncated);
    assert_eq!(preserved.total_bytes, large_len as u64);
    assert_eq!(preserved.text.as_ref().map(String::len), Some(large_len));
}

#[test]
fn debug_cache_store_writes_atomic_0600_files_in_0700_dir_and_redacts_secrets() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_dir = tmp.path().join("debug");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir(&cache_dir).expect("mkdir");
        fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    }

    let store = DebugCacheStore::new(cache_dir.clone()).expect("store");
    let aiza = concat!("AIza", "SyExampleKey12345678901234567890123");
    let record = DebugCaptureRecord {
        schema_version: DEBUG_CAPTURE_SCHEMA_VERSION,
        captured_at: "2026-12-13T20:27:06.123-08:00".to_string(),
        conversation_id: Some("93d2ed93-d1e5-48eb-8f67-fc2cf09ef2c4".to_string()),
        provider: "OpenCode/Go".to_string(),
        model: Some("anthropic/claude:sonnet-4".to_string()),
        duration_ms: Some(42),
        server: DebugServerMetadata {
            version: "0.4.4-dev.6".to_string(),
            pid: 4242,
            started_at: "2026-12-13T20:00:00.000-08:00".to_string(),
            listen_addr: "127.0.0.1:24141".to_string(),
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            debug_ttl_secs: 86_400,
        },
        inbound_request: CapturedHttpRequest::new(
            "POST",
            &format!("/v1beta/models/gpt-5:generateContent?key={aiza}&alt=sse"),
            [
                ("X-Goog-Api-Key", aiza),
                ("Content-Type", "application/json"),
            ],
            Some(CapturedHttpBody::from_bytes(
                br#"{"contents":[]}"#,
                Some("application/json"),
                15,
                false,
            )),
        ),
        upstream_attempts: vec![],
        client_response: Some(CapturedHttpResponse::new(
            200,
            [("Content-Type", "application/json")],
            Some(CapturedHttpBody::from_bytes(
                br#"{"candidates":[]}"#,
                Some("application/json"),
                17,
                false,
            )),
            None,
        )),
        error: None,
    };

    let path = store.write_capture(&record).expect("write capture");
    assert_eq!(
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
        Some("93d2ed93-d1e5-48eb-8f67-fc2cf09ef2c4")
    );
    let fname = path.file_name().unwrap().to_str().unwrap();
    assert!(is_capture_filename(fname), "unexpected filename: {fname}");
    assert!(fname.ends_with("_p4242_opencode-go_anthropic-claude-sonnet-4.json"));

    let raw = fs::read_to_string(&path).expect("read written capture");
    assert!(!raw.contains(aiza));
    assert!(raw.contains("key=<redacted>&alt=sse"));
    assert!(!raw.contains("\"truncated\""));
    assert!(raw.contains("\"listen_addr\": \"127.0.0.1:24141\""));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&cache_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Second write with identical timestamp/pid/provider/model appends _2 collision suffix.
    let path2 = store.write_capture(&record).expect("second write");
    let fname2 = path2.file_name().unwrap().to_str().unwrap();
    assert!(fname2.ends_with("_p4242_opencode-go_anthropic-claude-sonnet-4_2.json"));

    // Unattributed captures with unset model fall back to _unattributed/ and _unknown.json.
    let mut unattributed = record;
    unattributed.conversation_id = None;
    unattributed.model = None;
    let path3 = store
        .write_capture(&unattributed)
        .expect("unattributed write");
    assert_eq!(
        path3
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
        Some(DEBUG_UNATTRIBUTED_SESSION_DIR)
    );
    assert!(
        path3
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with("_p4242_opencode-go_unknown.json")
    );
}

#[test]
fn metadata_capture_writes_hourly_jsonl_0600_and_cleans_up_by_ttl() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_dir = tmp.path().join("debug");
    let store = DebugCacheStore::new(cache_dir.clone()).expect("store");
    let record = DebugCaptureRecord {
        schema_version: DEBUG_CAPTURE_SCHEMA_VERSION,
        captured_at: "2026-12-16T21:30:00.000-08:00".to_string(),
        conversation_id: None,
        provider: "antigravity".to_string(),
        model: Some("loadCodeAssist".to_string()),
        duration_ms: Some(5),
        server: DebugServerMetadata {
            version: "0.5.1-dev.0".to_string(),
            pid: 4242,
            started_at: "2026-12-16T20:00:00.000-08:00".to_string(),
            listen_addr: "127.0.0.1:24141".to_string(),
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            debug_ttl_secs: 86_400,
        },
        inbound_request: CapturedHttpRequest::new(
            "POST",
            "/v1internal:loadCodeAssist",
            [
                ("Authorization", "Bearer metadata-secret-token"),
                ("X-Goog-User-Project", "billing-project-id"),
            ],
            Some(CapturedHttpBody::omitted(
                DEBUG_METADATA_BODY_OMITTED_REASON,
                2,
            )),
        ),
        upstream_attempts: vec![],
        client_response: None,
        error: None,
    };

    let path = store
        .write_metadata_capture(&record)
        .expect("write metadata capture");
    assert_eq!(
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
        Some(DEBUG_METADATA_DIR_NAME)
    );
    let local_stem = |captured_at: &str| {
        chrono::DateTime::parse_from_rfc3339(captured_at)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d_%H")
            .to_string()
    };
    let fname = path.file_name().unwrap().to_str().unwrap();
    assert_eq!(fname, format!("{}.jsonl", local_stem(&record.captured_at)));
    assert!(is_metadata_capture_filename(fname));
    assert!(!is_capture_filename(fname));
    assert!(is_metadata_capture_filename("2026-12-16_21.jsonl"));
    assert!(!is_metadata_capture_filename("2026-12-16.jsonl"));

    store
        .write_metadata_capture(&record)
        .expect("append metadata capture");
    let raw = fs::read_to_string(&path).expect("read metadata jsonl");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "metadata captures must append one JSON line per record"
    );
    assert!(!raw.contains("metadata-secret-token"));
    let parsed: DebugCaptureRecord = serde_json::from_str(lines[0]).expect("parse line");
    assert_eq!(
        parsed
            .inbound_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer <redacted>")
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata_dir = cache_dir.join(DEBUG_METADATA_DIR_NAME);
        assert_eq!(
            fs::metadata(&metadata_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Previous-hour bucket expires by mtime; current-hour bucket is kept during the same sweep.
    let mut prev = record.clone();
    prev.captured_at = "2026-12-16T20:30:00.000-08:00".to_string();
    let prev_path = store
        .write_metadata_capture(&prev)
        .expect("write previous-hour metadata capture");
    assert_ne!(prev_path, path);
    assert!(prev_path.exists());

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let ttl_secs = 600_u64;
    let set_mtime = |p: &Path, mtime: SystemTime| {
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
    };
    set_mtime(&prev_path, now - Duration::from_secs(ttl_secs));
    set_mtime(&path, now);
    let stats = cleanup_expired(&cache_dir, ttl_secs, now).expect("cleanup");
    assert_eq!(stats.deleted, 1);
    assert!(!prev_path.exists());
    assert!(path.exists(), "current hourly bucket must be kept");
    assert!(cache_dir.join(DEBUG_METADATA_DIR_NAME).exists());

    set_mtime(&path, now - Duration::from_secs(ttl_secs));
    let stats = cleanup_expired(&cache_dir, ttl_secs, now).expect("cleanup current");
    assert_eq!(stats.deleted, 1);
    assert!(!path.exists());
    assert!(!cache_dir.join(DEBUG_METADATA_DIR_NAME).exists());
}

#[test]
fn session_subfolder_slug_and_1_level_cleanup_and_purge() {
    assert_eq!(
        sanitize_session_dir_slug(None),
        DEBUG_UNATTRIBUTED_SESSION_DIR
    );
    assert_eq!(
        sanitize_session_dir_slug(Some("  ")),
        DEBUG_UNATTRIBUTED_SESSION_DIR
    );
    assert_eq!(
        sanitize_session_dir_slug(Some("../etc/passwd")),
        "etc-passwd"
    );
    assert_eq!(
        sanitize_session_dir_slug(Some("93d2ed93-d1e5-48eb-8f67-fc2cf09ef2c4")),
        "93d2ed93-d1e5-48eb-8f67-fc2cf09ef2c4"
    );

    let tmp = TempDir::new().expect("tempdir");
    let cache_dir = tmp.path().join("debug");
    let sess_a = cache_dir.join("sess-a");
    let sess_b = cache_dir.join("sess-b");
    fs::create_dir_all(&sess_a).unwrap();
    fs::create_dir_all(&sess_b).unwrap();

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_010_000);
    let ttl_secs = 600_u64;
    let set_mtime = |path: &Path, mtime: SystemTime| {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
    };

    let a_expired = sess_a.join("2026-12-13_20-27-06.123_p1_gemini_gemini-2.5-pro.json");
    fs::write(&a_expired, b"{}").unwrap();
    set_mtime(&a_expired, now - Duration::from_secs(ttl_secs));

    let b_expired = sess_b.join("2026-12-13_20-27-07.123_p1_gemini_gemini-2.5-pro.json");
    fs::write(&b_expired, b"{}").unwrap();
    set_mtime(&b_expired, now - Duration::from_secs(ttl_secs));

    let b_fresh = sess_b.join("2026-12-13_20-27-08.123_p1_gemini_gemini-2.5-pro.json");
    fs::write(&b_fresh, b"{}").unwrap();
    set_mtime(&b_fresh, now - Duration::from_secs(ttl_secs - 1));

    let stats = cleanup_expired(&cache_dir, ttl_secs, now).expect("cleanup");
    assert_eq!(stats.deleted, 2);
    assert_eq!(stats.skipped_not_expired, 1);
    assert!(!sess_a.exists(), "empty expired session dir must be pruned");
    assert!(sess_b.exists(), "session dir with fresh file must remain");
    assert!(b_fresh.exists());

    let purged = purge_all(&cache_dir).expect("purge_all");
    assert_eq!(purged, 1);
    assert!(!cache_dir.exists());
}

#[test]
fn cleanup_expired_handles_ttl_boundaries_clock_skew_temp_files_symlinks_and_purge() {
    let tmp = TempDir::new().expect("tempdir");
    let missing_dir = tmp.path().join("missing-debug");

    // Missing dir returns zero stats and does not create the dir.
    let missing_stats = cleanup_expired_now(&missing_dir, 60).expect("missing ok");
    assert_eq!(missing_stats, CleanupStats::default());
    assert!(!missing_dir.exists());

    let cache_dir = tmp.path().join("debug");
    fs::create_dir(&cache_dir).expect("mkdir");

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_010_000);
    let ttl_secs = 600_u64;

    let set_mtime = |path: &Path, mtime: SystemTime| {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
    };

    // Expired at exact TTL boundary (age == ttl_secs) -> deleted.
    let expired_exact = cache_dir.join("llm-debug-1-p1-000000-gemini.json");
    fs::write(&expired_exact, b"{}").unwrap();
    set_mtime(&expired_exact, now - Duration::from_secs(ttl_secs));

    // Fresh (age == ttl_secs - 1) -> kept.
    let fresh = cache_dir.join("llm-debug-2-p1-000001-gemini.json");
    fs::write(&fresh, b"{}").unwrap();
    set_mtime(&fresh, now - Duration::from_secs(ttl_secs - 1));

    // Clock skew (modified in future) -> skipped.
    let future = cache_dir.join("llm-debug-3-p1-000002-gemini.json");
    fs::write(&future, b"{}").unwrap();
    set_mtime(&future, now + Duration::from_secs(120));

    // Temp file younger than 3600s (even though > ttl_secs=600) -> kept; >= 3600s -> deleted.
    let young_tmp = cache_dir.join(".llm-debug-4-p1-000003-gemini.json.tmp.abc");
    fs::write(&young_tmp, b"{}").unwrap();
    set_mtime(&young_tmp, now - Duration::from_secs(1200));

    let stale_tmp = cache_dir.join(".llm-debug-5-p1-000004-gemini.json.tmp.def");
    fs::write(&stale_tmp, b"{}").unwrap();
    set_mtime(&stale_tmp, now - Duration::from_secs(3600));

    // Unrelated file & subdir -> untouched.
    let unrelated = cache_dir.join("notes.txt");
    fs::write(&unrelated, b"keep").unwrap();
    set_mtime(&unrelated, now - Duration::from_secs(99_999));

    let subdir = cache_dir.join("llm-debug-subdir.json");
    fs::create_dir(&subdir).unwrap();

    #[cfg(unix)]
    let outside_target = {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("outside.json");
        fs::write(&outside, b"secret").unwrap();
        let sym = cache_dir.join("llm-debug-sym.json");
        symlink(&outside, &sym).unwrap();
        outside
    };

    let stats = cleanup_expired(&cache_dir, ttl_secs, now).expect("cleanup");
    assert!(!expired_exact.exists());
    assert!(fresh.exists());
    assert!(future.exists());
    assert!(young_tmp.exists());
    assert!(!stale_tmp.exists());
    assert!(unrelated.exists());
    assert!(subdir.exists());
    assert_eq!(stats.deleted, 2);
    assert_eq!(stats.skipped_not_expired, 2);
    assert_eq!(stats.skipped_clock_skew, 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        assert!(outside_target.exists());
        assert!(cache_dir.join("llm-debug-sym.json").exists());

        // Symlinked cache dir must fail closed.
        let sym_dir = tmp.path().join("sym-debug-dir");
        symlink(&cache_dir, &sym_dir).unwrap();
        assert!(matches!(
            cleanup_expired(&sym_dir, ttl_secs, now),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
    }

    // purge_all deletes remaining owned files (fresh, future, young_tmp) and leaves unrelated/subdir.
    let purged = purge_all(&cache_dir).expect("purge_all");
    assert_eq!(purged, 3);
    assert!(!fresh.exists());
    assert!(!future.exists());
    assert!(!young_tmp.exists());
    assert!(unrelated.exists());
    assert!(subdir.exists());
}
