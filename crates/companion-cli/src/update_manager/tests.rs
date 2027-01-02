use std::ffi::{OsStr, OsString};
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
#[cfg(unix)]
use companion_core::SystemClock;
use companion_core::{
    CONFIG_PATH_ENV_VAR, CheckBackoffKind, CheckErrorKind, CheckTrigger, Config, FakeClock,
    InstallChannel, JitterMode, LastUpgradeRecord, UpdateCheckLock, UpdateState, UpgradeOutcome,
    load_update_state, save_update_state, update_state_path,
};
use companion_ui::UpdateLifecycleState;
use tempfile::TempDir;
use tokio::net::TcpListener;

use super::fetcher::{GITHUB_API_ACCEPT_HEADER, PYPI_SIMPLE_ACCEPT_HEADER};
#[cfg(unix)]
use super::runner::resolve_upgrade_executable_with_roots;
use super::runner::{missing_upgrade_runners_label, resolve_upgrade_plan_with_roots};
#[cfg(unix)]
use super::upgrade::read_upgrade_lock;
use super::upgrade::{is_upgrade_lock_active, write_upgrade_lock};
use super::*;

const T0: u64 = 1_760_000_000_000;

async fn spawn_mock_registry(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    (format!("http://{addr}"), handle)
}

struct MockFetcher {
    calls: AtomicUsize,
    responses: Mutex<Vec<Result<FetchVersionOutcome, FetchVersionError>>>,
    last_etag: Mutex<Option<String>>,
    recorded: Mutex<Vec<(InstallChannel, Option<String>)>>,
}

impl MockFetcher {
    fn new(responses: Vec<Result<FetchVersionOutcome, FetchVersionError>>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            responses: Mutex::new(responses),
            last_etag: Mutex::new(None),
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn recorded_calls(&self) -> Vec<(InstallChannel, Option<String>)> {
        self.recorded.lock().unwrap().clone()
    }
}

impl VersionFetcher for MockFetcher {
    fn fetch_latest<'a>(
        &'a self,
        channel: InstallChannel,
        if_none_match: Option<&'a str>,
        _wall_now_ms: u64,
    ) -> FetchVersionFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_etag.lock().unwrap() = if_none_match.map(str::to_string);
        self.recorded
            .lock()
            .unwrap()
            .push((channel, if_none_match.map(str::to_string)));
        let resp = {
            let mut queue = self.responses.lock().unwrap();
            if queue.is_empty() {
                Ok(FetchVersionOutcome::Modified {
                    latest_version: "0.2.0".to_string(),
                    etag: Some("\"mock-etag\"".to_string()),
                })
            } else {
                queue.remove(0)
            }
        };
        Box::pin(async move { resp })
    }
}

fn paused_manager(
    tmp: &TempDir,
    clock: Arc<FakeClock>,
    fetcher: Arc<MockFetcher>,
    initial_state: Option<UpdateState>,
) -> Arc<UpdateManager> {
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    if let Some(st) = initial_state {
        save_update_state(&update_state_path(&data_dir), &st).unwrap();
    }
    let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
    opts.current_version = "0.1.0".to_string();
    opts.disabled_by_env = Some(false);
    opts.default_channel_override = Some(InstallChannel::Npx);
    opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
    opts.jitter_mode = JitterMode::FixedPermyriad(0);
    opts.clock = Some(clock);
    opts.fetcher = Some(fetcher);
    Arc::new(UpdateManager::new(opts).expect("manager"))
}

// -------------------------------------------------------------------------
// Pure unit tests (< 1ms)
// -------------------------------------------------------------------------

#[test]
fn env_truthy_and_sanitize_error_behave_strictly() {
    for falsy in ["", "   ", "0", "false", "FALSE", " False "] {
        assert!(!is_env_truthy(falsy), "expected falsy for '{falsy}'");
    }
    for truthy in ["1", "true", "yes"] {
        assert!(is_env_truthy(truthy), "expected truthy for '{truthy}'");
    }

    let noisy = format!("line1\n\t\x1b[31merror\x00detail {}", "x".repeat(300));
    let sanitized = sanitize_error_message(&noisy);
    assert!(sanitized.chars().count() <= MAX_SANITIZED_ERROR_CHARS);
    assert!(!sanitized.chars().any(|c| c.is_control()));
    assert!(sanitized.starts_with("line1"));
}

#[test]
fn dev_build_semver_comparison_is_not_suppressed() {
    assert!(version_is_newer("0.1.3", "0.1.3-dev.2"));
    assert!(!version_is_newer("0.1.2", "0.1.3-dev.2"));
    assert!(!version_is_newer("0.1.3", "0.1.3"));
    assert!(version_is_newer("0.1.4", "0.1.3"));
}

#[test]
fn s3_host_allowlist_and_github_redirect_prefix_strictness() {
    assert!(validate_update_endpoint_url(NPM_REGISTRY_LATEST_URL, &["registry.npmjs.org"]).is_ok());
    assert!(validate_update_endpoint_url(PYPI_SIMPLE_JSON_URL, &["pypi.org"]).is_ok());
    assert!(
        validate_update_endpoint_url(GITHUB_RELEASES_LATEST_API_URL, &["api.github.com"]).is_ok()
    );
    assert!(validate_update_endpoint_url(GITHUB_RELEASES_LATEST_WEB_URL, &["github.com"]).is_ok());
    // Wrong host rejected even over HTTPS.
    assert!(
        validate_update_endpoint_url("https://evil.example/latest", &["registry.npmjs.org"])
            .is_err()
    );
    assert!(
        validate_update_endpoint_url("https://api.github.com/repos/x/y", &["pypi.org"]).is_err()
    );
    // Plaintext HTTP rejected for remote hosts.
    assert!(
        validate_update_endpoint_url(
            "http://registry.npmjs.org/agy-companion/latest",
            &["registry.npmjs.org"]
        )
        .is_err()
    );

    // GitHub 302 Location strict prefix validation.
    assert_eq!(
        parse_github_redirect_location(
            "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.5"
        )
        .unwrap(),
        "0.2.5"
    );
    assert!(
        parse_github_redirect_location(
            "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.5-dev.1"
        )
        .is_err()
    );
    assert!(
        parse_github_redirect_location(
            "https://evil.example/Jacksunwei/agy-companion/releases/tag/v0.2.5"
        )
        .is_err()
    );
    assert!(
        parse_github_redirect_location(
            "https://github.com/Jacksunwei/agy-companion/releases/tag/0.2.5"
        )
        .is_err()
    );
}

#[test]
fn upgrade_lock_start_token_defeats_pid_recycling_regardless_of_clock() {
    let lock = UpgradeLockInfo {
        pid: 4242,
        started_at_ms: T0,
        start_token: Some("orig-start-token".to_string()),
    };

    // Matching PID + start_token within 30m wall window -> active.
    assert!(is_upgrade_lock_active(
        &lock,
        T0 + 4 * 60 * 1_000, // 4m sleep mid-upgrade stays active under 30m wall ceiling
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |pid| Some(crate::process::WatchedProcessIdentity {
            pid,
            start_token: Some("orig-start-token".to_string()),
        })
    ));

    // Recycled PID (different start_token) -> immediately inactive even 1ms later!
    assert!(!is_upgrade_lock_active(
        &lock,
        T0 + 1,
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |pid| Some(crate::process::WatchedProcessIdentity {
            pid,
            start_token: Some("recycled-new-token".to_string()),
        })
    ));

    // Dead PID -> inactive.
    assert!(!is_upgrade_lock_active(
        &lock,
        T0 + 1,
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |_| None
    ));

    // Backward NTP jump (-10m) keeps a start_token-verified live installer active!
    assert!(is_upgrade_lock_active(
        &lock,
        T0 - 10 * 60 * 1_000,
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |pid| Some(crate::process::WatchedProcessIdentity {
            pid,
            start_token: Some("orig-start-token".to_string()),
        })
    ));

    // Backward NTP jump (-10m) WITHOUT start_token verification still rejects as skewed.
    let unverified_lock = UpgradeLockInfo {
        pid: 4242,
        started_at_ms: T0,
        start_token: None,
    };
    assert!(!is_upgrade_lock_active(
        &unverified_lock,
        T0 - 10 * 60 * 1_000,
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |pid| Some(crate::process::WatchedProcessIdentity {
            pid,
            start_token: None,
        })
    ));

    // Exceeded 30m hard wall ceiling -> inactive even if PID still alive.
    assert!(!is_upgrade_lock_active(
        &lock,
        T0 + 31 * 60 * 1_000,
        duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
        |pid| Some(crate::process::WatchedProcessIdentity {
            pid,
            start_token: Some("orig-start-token".to_string()),
        })
    ));
}

#[cfg(unix)]
#[test]
fn gui_path_resolution_rejects_world_writable_allows_symlinks_and_prepends_parent() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().expect("tmp");
    let unsafe_dir = tmp.path().join("world-writable");
    let safe_dir = tmp.path().join("safe-bin");
    let real_bin_dir = tmp.path().join("real-bin");
    fs::create_dir_all(&unsafe_dir).unwrap();
    fs::create_dir_all(&safe_dir).unwrap();
    fs::create_dir_all(&real_bin_dir).unwrap();

    let bad_npx = unsafe_dir.join("npx");
    fs::write(&bad_npx, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&bad_npx, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&unsafe_dir, fs::Permissions::from_mode(0o777)).unwrap();

    let real_npx = real_bin_dir.join("npx-target");
    fs::write(&real_npx, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&real_npx, fs::Permissions::from_mode(0o755)).unwrap();
    let symlink_npx = safe_dir.join("npx");
    symlink(&real_npx, &symlink_npx).unwrap();
    fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = std::env::join_paths([&unsafe_dir, &safe_dir]).unwrap();
    let resolved = resolve_upgrade_executable_with_env(InstallChannel::Npx, Some(&path_env), None)
        .expect("should skip world-writable dir and resolve symlinked npx");
    assert_eq!(resolved, symlink_npx);

    // Direct and Local are not standalone runner executables, but their upgrade plan resolves npx.
    assert_eq!(
        resolve_upgrade_executable_with_env(InstallChannel::Direct, Some(&path_env), None),
        None
    );
    assert_eq!(
        resolve_upgrade_executable_with_env(InstallChannel::Local, Some(&path_env), None),
        None
    );
    assert_eq!(
        resolve_upgrade_plan_with_env(InstallChannel::Direct, Some(&path_env), None),
        Some((InstallChannel::Npx, symlink_npx.clone()))
    );
    assert_eq!(
        resolve_upgrade_plan_with_env(InstallChannel::Local, Some(&path_env), None),
        Some((InstallChannel::Npx, symlink_npx.clone()))
    );

    let child_path = build_child_path(&resolved, Some(OsStr::new("/usr/bin"))).expect("child PATH");
    let parts: Vec<PathBuf> = std::env::split_paths(&child_path).collect();
    assert_eq!(parts.first(), Some(&safe_dir));
    assert!(parts.contains(&PathBuf::from("/usr/bin")));
}

#[test]
fn resolve_upgrade_plan_respects_channel_runner_matrix() {
    let tmp = TempDir::new().expect("tmp");
    let npx_dir = tmp.path().join("npx-bin");
    let uvx_dir = tmp.path().join("uvx-bin");
    let empty_dir = tmp.path().join("empty-bin");
    fs::create_dir_all(&npx_dir).unwrap();
    fs::create_dir_all(&uvx_dir).unwrap();
    fs::create_dir_all(&empty_dir).unwrap();

    #[cfg(windows)]
    let (npx_name, uvx_name) = ("npx.cmd", "uvx.exe");
    #[cfg(not(windows))]
    let (npx_name, uvx_name) = ("npx", "uvx");

    let fake_npx = npx_dir.join(npx_name);
    let fake_uvx = uvx_dir.join(uvx_name);
    fs::write(&fake_npx, "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(&fake_uvx, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&npx_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&uvx_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&empty_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&fake_npx, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&fake_uvx, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Deliberately put uvx_dir before npx_dir on PATH to prove Direct/Local prioritize
    // preferred_upgrade_runners order (npx before uvx), not raw PATH order.
    let both_path = std::env::join_paths([&uvx_dir, &npx_dir]).unwrap();
    let npx_only = std::env::join_paths([&npx_dir]).unwrap();
    let uvx_only = std::env::join_paths([&uvx_dir]).unwrap();
    let neither = std::env::join_paths([&empty_dir]).unwrap();

    // Npx -> ONLY npx (never falls back to uvx).
    assert_eq!(
        resolve_upgrade_plan_with_roots(InstallChannel::Npx, Some(&both_path), None, &[], &[],),
        Some((InstallChannel::Npx, fake_npx.clone()))
    );
    assert_eq!(
        resolve_upgrade_plan_with_roots(InstallChannel::Npx, Some(&uvx_only), None, &[], &[],),
        None
    );

    // Uvx -> ONLY uvx (never falls back to npx).
    assert_eq!(
        resolve_upgrade_plan_with_roots(InstallChannel::Uvx, Some(&both_path), None, &[], &[],),
        Some((InstallChannel::Uvx, fake_uvx.clone()))
    );
    assert_eq!(
        resolve_upgrade_plan_with_roots(InstallChannel::Uvx, Some(&npx_only), None, &[], &[],),
        None
    );

    // Direct & Local -> npx first when both exist, uvx fallback when only uvx exists, None when neither exists.
    for ch in [InstallChannel::Direct, InstallChannel::Local] {
        assert_eq!(
            resolve_upgrade_plan_with_roots(ch, Some(&both_path), None, &[], &[]),
            Some((InstallChannel::Npx, fake_npx.clone())),
            "{ch} must prefer npx when both npx and uvx exist"
        );
        assert_eq!(
            resolve_upgrade_plan_with_roots(ch, Some(&uvx_only), None, &[], &[]),
            Some((InstallChannel::Uvx, fake_uvx.clone())),
            "{ch} must fall back to uvx when npx is absent"
        );
        assert_eq!(
            resolve_upgrade_plan_with_roots(ch, Some(&neither), None, &[], &[]),
            None,
            "{ch} must return None when neither npx nor uvx exists"
        );
        // Also verify public `resolve_upgrade_plan_with_env` when found on PATH.
        assert_eq!(
            resolve_upgrade_plan_with_env(ch, Some(&both_path), None),
            Some((InstallChannel::Npx, fake_npx.clone()))
        );
    }

    assert_eq!(missing_upgrade_runners_label(InstallChannel::Npx), "npx");
    assert_eq!(missing_upgrade_runners_label(InstallChannel::Uvx), "uvx");
    assert_eq!(
        missing_upgrade_runners_label(InstallChannel::Direct),
        "npx or uvx"
    );
    assert_eq!(
        missing_upgrade_runners_label(InstallChannel::Local),
        "npx or uvx"
    );
}

#[cfg(unix)]
#[test]
fn unix_npx_lookup_scans_fnm_homebrew_kegs_and_nvm_descending_with_world_writable_guard() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let make_npx = |dir: &Path| -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = dir.join("npx");
        fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    };

    // 1. Homebrew keg-only node@* sorted descending by numeric major version (26 > 24 > 8),
    //    including symlinked keg dirs like real Homebrew `/opt/homebrew/opt/node@26`.
    let tmp = TempDir::new().expect("tmp");
    let opt_root = tmp.path().join("homebrew-opt");
    let cellar_26 = tmp.path().join("Cellar/node@26/26.1.0");
    fs::create_dir_all(&opt_root).unwrap();
    fs::set_permissions(&opt_root, fs::Permissions::from_mode(0o755)).unwrap();
    let npx_8 = make_npx(&opt_root.join("node@8/bin"));
    let npx_24 = make_npx(&opt_root.join("node@24/bin"));
    let _cellar_npx_26 = make_npx(&cellar_26.join("bin"));
    symlink(&cellar_26, opt_root.join("node@26")).unwrap();
    // Ignored non-node or non-numeric entries.
    let _ignored = make_npx(&opt_root.join("node@beta/bin"));
    let _ignored_other = make_npx(&opt_root.join("python@3.13/bin"));
    assert!(npx_8.exists());

    let resolved_26 = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        None,
        &[],
        &[opt_root.as_path()],
    )
    .expect("should resolve node@26");
    assert_eq!(resolved_26, opt_root.join("node@26/bin/npx"));

    // Making node@26/bin world-writable must reject it and fall back to node@24/bin/npx.
    fs::set_permissions(cellar_26.join("bin"), fs::Permissions::from_mode(0o777)).unwrap();
    let resolved_24 = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        None,
        &[],
        &[opt_root.as_path()],
    )
    .expect("should skip world-writable node@26/bin and fall back to node@24");
    assert_eq!(resolved_24, npx_24);

    // Uvx must NOT resolve executables placed in Homebrew node@* kegs.
    let _uvx_in_keg = {
        let p = opt_root.join("node@24/bin/uvx");
        fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    assert_eq!(
        resolve_upgrade_executable_with_roots(
            InstallChannel::Uvx,
            None,
            None,
            &[],
            &[opt_root.as_path()],
        ),
        None
    );

    // 2. ~/.nvm/versions/node/*/bin sorted descending by SemVer (v22.10.0 > v22.2.0 > v20.19.0),
    //    with world-writable rejection.
    let home_nvm = tmp.path().join("home-nvm");
    let nvm_root = home_nvm.join(".nvm/versions/node");
    fs::create_dir_all(&nvm_root).unwrap();
    fs::set_permissions(&nvm_root, fs::Permissions::from_mode(0o755)).unwrap();
    let _nvm_20 = make_npx(&nvm_root.join("v20.19.0/bin"));
    let nvm_22_2 = make_npx(&nvm_root.join("v22.2.0/bin"));
    let nvm_22_10 = make_npx(&nvm_root.join("v22.10.0/bin"));
    let _nvm_invalid = make_npx(&nvm_root.join("current/bin"));

    let resolved_nvm = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        Some(home_nvm.as_path()),
        &[],
        &[],
    )
    .expect("should resolve highest SemVer nvm version");
    assert_eq!(resolved_nvm, nvm_22_10);

    fs::set_permissions(
        nvm_root.join("v22.10.0/bin"),
        fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    let resolved_nvm_fb = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        Some(home_nvm.as_path()),
        &[],
        &[],
    )
    .expect("should skip world-writable v22.10.0/bin and fall back to v22.2.0");
    assert_eq!(resolved_nvm_fb, nvm_22_2);

    // 3. ~/.fnm/aliases/default/bin resolved ahead of ~/.nvm.
    let fnm_npx = make_npx(&home_nvm.join(".fnm/aliases/default/bin"));
    let resolved_fnm = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        Some(home_nvm.as_path()),
        &[],
        &[],
    )
    .expect("should resolve .fnm/aliases/default/bin");
    assert_eq!(resolved_fnm, fnm_npx);

    // World-writable .fnm/aliases/default/bin is rejected and falls back to nvm.
    fs::set_permissions(
        home_nvm.join(".fnm/aliases/default/bin"),
        fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    let resolved_after_fnm_ww = resolve_upgrade_executable_with_roots(
        InstallChannel::Npx,
        None,
        Some(home_nvm.as_path()),
        &[],
        &[],
    )
    .expect("should skip world-writable fnm dir and fall back to nvm");
    assert_eq!(resolved_after_fnm_ww, nvm_22_2);
}

#[test]
fn build_upgrade_command_scrubs_sensitive_env_and_uses_static_argv() {
    let tmp = TempDir::new().expect("tmp");
    let exe = tmp.path().join("bin").join("npx");
    let custom_cfg = tmp.path().join("custom-config.json");
    let custom_plugins = tmp.path().join("custom-plugins");

    let env_pairs = vec![
        (
            OsString::from("ANTIGRAVITY_SIDECAR_WEB_PORT"),
            OsString::from("12345"),
        ),
        (
            OsString::from("ANTIGRAVITY_SIDECAR_UI_TOKEN"),
            OsString::from("secret-tok"),
        ),
        (
            OsString::from("ANTIGRAVITY_LS_ADDRESS"),
            OsString::from("127.0.0.1:9999"),
        ),
        (
            OsString::from("AGY_COMPANION_NO_UPDATE_CHECK"),
            OsString::from("1"),
        ),
        (
            OsString::from("AGY_COMPANION_HOOK_ACTIVE"),
            OsString::from("1"),
        ),
        (
            OsString::from("JETSKI_MCP_ENV_RESTORE_VARS"),
            OsString::from("FOO"),
        ),
        (
            OsString::from("CLOUD_CODE_URL"),
            OsString::from("http://127.0.0.1:24141"),
        ),
        (
            OsString::from("GOOGLE_GEMINI_BASE_URL"),
            OsString::from("http://127.0.0.1:24141"),
        ),
        (
            OsString::from("GEMINI_API_KEY"),
            OsString::from("AIzaFakeTestKeyForScrubCheck123456"),
        ),
        (OsString::from("OPENAI_API_KEY"), OsString::from("sk-test")),
        (
            OsString::from("ANTHROPIC_API_KEY"),
            OsString::from("sk-ant-test"),
        ),
        (
            OsString::from("OLLAMA_API_KEY"),
            OsString::from("ollama-test"),
        ),
        (
            OsString::from("AGY_PLUGINS_DIR"),
            custom_plugins.as_os_str().to_os_string(),
        ),
    ];

    let runtime_dir = tmp.path().join("runtime-data");
    let cmd = build_upgrade_command(
        &exe,
        InstallChannel::Npx,
        &custom_cfg,
        &runtime_dir,
        Some(OsStr::new("/usr/bin")),
        env_pairs,
    );
    assert_eq!(cmd.get_current_dir(), Some(runtime_dir.as_path()));

    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![
            OsStr::new("-y"),
            OsStr::new("agy-companion@latest"),
            OsStr::new("install"),
            OsStr::new("--channel"),
            OsStr::new("npx"),
        ]
    );

    let envs: std::collections::HashMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
    for removed in [
        "ANTIGRAVITY_SIDECAR_WEB_PORT",
        "ANTIGRAVITY_SIDECAR_UI_TOKEN",
        "ANTIGRAVITY_LS_ADDRESS",
        "AGY_COMPANION_NO_UPDATE_CHECK",
        "AGY_COMPANION_HOOK_ACTIVE",
        "JETSKI_MCP_ENV_RESTORE_VARS",
        "CLOUD_CODE_URL",
        "GOOGLE_GEMINI_BASE_URL",
        "GEMINI_API_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OLLAMA_API_KEY",
    ] {
        assert_eq!(
            envs.get(OsStr::new(removed)),
            Some(&None),
            "{removed} must be scrubbed"
        );
    }
    assert_eq!(
        envs.get(OsStr::new(CONFIG_PATH_ENV_VAR)),
        Some(&Some(custom_cfg.as_os_str()))
    );
    assert_eq!(
        envs.get(OsStr::new("npm_config_prefer_online")),
        Some(&Some(OsStr::new("true"))),
        "npx upgrades must set npm_config_prefer_online=true to prevent cacache packument split-brain"
    );
    assert_eq!(
        envs.get(OsStr::new("AGY_PLUGINS_DIR")),
        Some(&Some(custom_plugins.as_os_str()))
    );
}

#[test]
fn startup_reconciliation_handles_execve_success_stale_lock_corrupt_channel_and_convergence() {
    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let state_path = update_state_path(&data_dir);
    let lock_path = data_dir.join(UPGRADE_LOCK_FILENAME);
    let clock = Arc::new(FakeClock::new(T0));

    // 1. Post-execve converged binary -> Succeeded, clears lock, surfaces Upgraded, then
    //    acknowledge_panel_loaded() clears to UpToDate (#118).
    let upgrading_state = UpdateState {
        checked_at_ms: Some(T0),
        latest_version: Some("0.2.0".to_string()),
        last_upgrade: Some(LastUpgradeRecord {
            target_version: "0.2.0".to_string(),
            started_at_ms: T0 - 5_000,
            finished_at_ms: None,
            outcome: UpgradeOutcome::Upgrading,
            error: None,
        }),
        ..UpdateState::new(InstallChannel::Npx)
    };
    save_update_state(&state_path, &upgrading_state).unwrap();
    write_upgrade_lock(
        &lock_path,
        &UpgradeLockInfo {
            pid: 999_999,
            started_at_ms: T0 - 5_000,
            start_token: None,
        },
    )
    .unwrap();

    let mut opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts.current_version = "0.2.0".to_string();
    opts.disabled_by_env = Some(false);
    opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
    opts.clock = Some(clock.clone());

    let mgr = UpdateManager::new(opts).expect("manager");
    assert_eq!(mgr.get_status().state, UpdateLifecycleState::Upgraded);
    assert!(!lock_path.exists());
    assert_eq!(
        load_update_state(&state_path)
            .unwrap()
            .unwrap()
            .last_upgrade
            .unwrap()
            .outcome,
        UpgradeOutcome::Succeeded
    );

    // Discovering an even newer release v0.3.0 transitions Upgraded -> Available.
    {
        let mut inner = mgr.inner.write().unwrap();
        inner.state.latest_version = Some("0.3.0".to_string());
    }
    assert_eq!(mgr.get_status().state, UpdateLifecycleState::Available);

    // Reset latest to 0.2.0 and verify #118 convergence auto-dismiss.
    {
        let mut inner = mgr.inner.write().unwrap();
        inner.state.latest_version = Some("0.2.0".to_string());
    }
    assert_eq!(mgr.get_status().state, UpdateLifecycleState::Upgraded);
    mgr.acknowledge_panel_loaded();
    assert_eq!(mgr.get_status().state, UpdateLifecycleState::UpToDate);

    // 2. Unconverged binary (Windows-like current < target) preserves Upgraded after acknowledge.
    {
        let mut opts_win = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts_win.current_version = "0.1.0".to_string();
        opts_win.disabled_by_env = Some(false);
        opts_win.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
        opts_win.clock = Some(clock.clone());
        let win_mgr = UpdateManager::new(opts_win).expect("win mgr");
        {
            let mut inner = win_mgr.inner.write().unwrap();
            inner.reconciled_upgraded = true;
            inner.state.latest_version = Some("0.2.0".to_string());
            inner.state.last_upgrade = Some(LastUpgradeRecord {
                target_version: "0.2.0".to_string(),
                started_at_ms: T0 - 5_000,
                finished_at_ms: Some(T0),
                outcome: UpgradeOutcome::Succeeded,
                error: None,
            });
        }
        assert_eq!(win_mgr.get_status().state, UpdateLifecycleState::Upgraded);
        win_mgr.acknowledge_panel_loaded();
        assert_eq!(win_mgr.get_status().state, UpdateLifecycleState::Upgraded);
    }

    // 3. Stale lock on old version -> Failed and removes lock.
    save_update_state(&state_path, &upgrading_state).unwrap();
    write_upgrade_lock(
        &lock_path,
        &UpgradeLockInfo {
            pid: 999_999,
            started_at_ms: T0 - 300_000,
            start_token: None,
        },
    )
    .unwrap();
    let mut opts2 = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts2.current_version = "0.1.0".to_string();
    opts2.disabled_by_env = Some(false);
    opts2.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
    opts2.clock = Some(clock.clone());

    let mgr2 = UpdateManager::new(opts2).expect("manager2");
    let snap2 = mgr2.get_status();
    assert_eq!(snap2.state, UpdateLifecycleState::Failed);
    assert!(snap2.error.is_some());
    assert!(!lock_path.exists());

    // 4. Corrupt / future schema v99 recovers install_channel via extract_install_channel_best_effort.
    fs::write(
        &state_path,
        r#"{"schema_version":99,"install_channel":"uvx","future_field":true}"#,
    )
    .unwrap();
    let mut opts3 = UpdateManagerOptions::for_paths(cfg_path, data_dir);
    opts3.current_version = "0.1.0".to_string();
    opts3.disabled_by_env = Some(false);
    opts3.default_channel_override = Some(InstallChannel::Direct);
    opts3.clock = Some(clock);
    let mgr3 = UpdateManager::new(opts3).expect("manager3");
    assert_eq!(mgr3.get_status().channel, InstallChannel::Uvx);
}

// -------------------------------------------------------------------------
// Split Layer 2c Part 1: Deterministic Scheduler & Timing Tests
// `#[tokio::test(start_paused = true)]` (`current_thread`, zero sockets, <5ms)
// -------------------------------------------------------------------------

const PAUSED_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

async fn wait_paused_until(mut pred: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + PAUSED_WAIT_TIMEOUT;
    loop {
        tokio::task::yield_now().await;
        if pred() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wait_paused_until timed out after {PAUSED_WAIT_TIMEOUT:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

async fn settle_paused_blocking() {
    for _ in 0..15 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    tokio::task::yield_now().await;
}

#[tokio::test(start_paused = true)]
async fn wake_grace_never_holds_check_mutex_and_manual_check_preempts_immediately() {
    let tmp = TempDir::new().expect("tmp");
    let clock = Arc::new(FakeClock::new(T0));
    let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.2.5".to_string(),
        etag: Some("\"e-preempt\"".to_string()),
    })]));
    let fresh_state = UpdateState {
        checked_at_ms: Some(T0),
        next_due_at_ms: Some(T0 + 3_600 * 1_000),
        latest_version: Some("0.1.0".to_string()),
        ..UpdateState::new(InstallChannel::Npx)
    };
    let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let bg = mgr.spawn_background_loop(rx);
    tokio::task::yield_now().await;

    // Advance past 5s startup delay -> cache is fresh -> 0 fetches.
    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 0);

    // Simulate 8h Unix sleep + 60s heartbeat -> arms 5s wake-grace (check_mutex NOT held).
    clock.sleep_unix(Duration::from_secs(8 * 3_600));
    clock.advance_awake(Duration::from_secs(60));
    tokio::time::advance(Duration::from_secs(60)).await;
    wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
    assert_eq!(
        fetcher.call_count(),
        0,
        "wake-grace must hold back background fetch for 5s"
    );
    assert!(
        mgr.next_scheduled_mono().is_some(),
        "wake-grace timer must be armed"
    );

    // Immediately run manual check while wake-grace is pending -> MUST preempt with 0 wait!
    let snap = mgr.check_update_manual().await;
    assert_eq!(snap.state, UpdateLifecycleState::Available);
    assert_eq!(snap.latest_version.as_deref(), Some("0.2.5"));
    assert_eq!(fetcher.call_count(), 1);
    assert!(
        mgr.next_scheduled_mono().is_none(),
        "manual check must cancel pending wake-grace"
    );

    // Advancing 10s past the old wake-grace deadline must NOT fire a duplicate fetch.
    clock.advance_awake(Duration::from_secs(10));
    tokio::time::advance(Duration::from_secs(10)).await;
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 1);

    let _ = tx.send(true);
    let _ = bg.await;
}

#[tokio::test(start_paused = true)]
async fn missed_tick_delay_collapses_8h_s0ix_jump_and_short_10m_lid_close_makes_zero_fetches() {
    let tmp = TempDir::new().expect("tmp");
    let clock = Arc::new(FakeClock::new(T0));
    let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.3.0".to_string(),
        etag: Some("\"e-s0ix\"".to_string()),
    })]));
    let fresh_state = UpdateState {
        checked_at_ms: Some(T0),
        next_due_at_ms: Some(T0 + 3_600 * 1_000),
        latest_version: Some("0.1.0".to_string()),
        ..UpdateState::new(InstallChannel::Npx)
    };
    let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let bg = mgr.spawn_background_loop(rx);
    tokio::task::yield_now().await;

    // Startup delay (5s): fresh cache -> 0 fetches.
    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 0);

    // Short 10m lid close with fresh 1h cache -> is_due gate makes 0 fetches!
    clock.sleep_unix(Duration::from_secs(10 * 60));
    clock.advance_awake(Duration::from_secs(60));
    tokio::time::advance(Duration::from_secs(60)).await;
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 0);
    assert!(
        mgr.next_scheduled_mono().is_none(),
        "short 10m lid close with fresh cache must not even arm wake-grace"
    );

    // Windows S0ix 8h jump: MissedTickBehavior::Delay collapses 480 ticks into 1 single wake!
    clock.sleep_windows_s0ix(Duration::from_secs(8 * 3_600));
    tokio::time::advance(Duration::from_secs(8 * 3_600)).await;
    wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
    // Wake-grace (5s) armed, still 0 fetches until grace elapses.
    assert_eq!(fetcher.call_count(), 0);

    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    wait_paused_until(|| fetcher.call_count() >= 1).await;
    assert_eq!(
        fetcher.call_count(),
        1,
        "8h S0ix jump must collapse to exactly 1 check after wake-grace"
    );
    wait_paused_until(|| mgr.get_status().latest_version.as_deref() == Some("0.3.0")).await;
    assert_eq!(mgr.get_status().latest_version.as_deref(), Some("0.3.0"));

    let _ = tx.send(true);
    let _ = bg.await;
}

#[tokio::test(start_paused = true)]
async fn transient_retry_ladder_5_15_45_and_120s_ntp_flap_guard() {
    let tmp = TempDir::new().expect("tmp");
    let clock = Arc::new(FakeClock::new(T0));
    let transient = || {
        Err(FetchVersionError {
            kind: CheckErrorKind::TransientOffline,
            message: "dns lookup failed".to_string(),
        })
    };
    // 4 failures: initial attempt + 3 retries (5s -> 15s -> 45s) -> then persisted 15m cooldown.
    let fetcher = Arc::new(MockFetcher::new(vec![
        transient(),
        transient(),
        transient(),
        transient(),
    ]));
    let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), None);
    let (tx, rx) = tokio::sync::watch::channel(false);
    let bg = mgr.spawn_background_loop(rx);
    tokio::task::yield_now().await;

    // Initial startup attempt at t=5s -> fails transiently -> schedules 1st retry in 4s (5s - 20% at FixedPermyriad(0)).
    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    wait_paused_until(|| fetcher.call_count() >= 1 && mgr.next_scheduled_mono().is_some()).await;
    assert_eq!(fetcher.call_count(), 1);
    assert!(
        mgr.check_error().is_none(),
        "rapid in-memory retries must not persist error before episode exhausts"
    );

    // Retry 1 (5s * 0.8 = 4s):
    clock.advance_awake(Duration::from_secs(4));
    tokio::time::advance(Duration::from_secs(4)).await;
    wait_paused_until(|| fetcher.call_count() >= 2).await;
    assert_eq!(fetcher.call_count(), 2);

    // NTP forward flap (+24h) during active retry episode must NOT reset retry ladder!
    clock.jump_wall(24 * 3_600 * 1_000);
    mgr.nudge_if_due(CheckTrigger::UiWake);
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 2);

    // Retry 2 (15s * 0.8 = 12s):
    clock.advance_awake(Duration::from_secs(12));
    tokio::time::advance(Duration::from_secs(12)).await;
    wait_paused_until(|| fetcher.call_count() >= 3).await;
    assert_eq!(fetcher.call_count(), 3);

    // Retry 3 (45s * 0.8 = 36s) -> exhausts episode -> persists 15m TransientOffline cooldown.
    clock.advance_awake(Duration::from_secs(36));
    tokio::time::advance(Duration::from_secs(36)).await;
    wait_paused_until(|| fetcher.call_count() >= 4 && mgr.check_error().is_some()).await;
    assert_eq!(fetcher.call_count(), 4);
    assert!(
        mgr.check_error().is_some(),
        "exhausted episode must persist check_error"
    );
    wait_paused_until(|| {
        load_update_state(&mgr.state_path())
            .ok()
            .flatten()
            .is_some()
    })
    .await;
    let persisted = load_update_state(&mgr.state_path())
        .unwrap()
        .expect("persisted offline backoff");
    assert_eq!(
        persisted.backoff_kind,
        Some(CheckBackoffKind::TransientOffline)
    );
    assert!(persisted.backoff_until_ms.is_some());

    // Another NTP +24h flap only 30s after episode started (< 120s wake-episode cooldown)
    // must NOT clear TransientOffline backoff or storm upstream!
    clock.jump_wall(24 * 3_600 * 1_000);
    clock.advance_awake(Duration::from_secs(30));
    tokio::time::advance(Duration::from_secs(30)).await;
    settle_paused_blocking().await;
    assert_eq!(
        fetcher.call_count(),
        4,
        "120s wake-episode cooldown must block NTP-flap retry storm"
    );

    let _ = tx.send(true);
    let _ = bg.await;
}

#[tokio::test(start_paused = true)]
async fn single_flight_coalescing_deduplicates_rapid_ui_wake_nudges() {
    let tmp = TempDir::new().expect("tmp");
    let clock = Arc::new(FakeClock::new(T0));
    let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.4.0".to_string(),
        etag: Some("\"e-coal\"".to_string()),
    })]));
    let fresh_state = UpdateState {
        checked_at_ms: Some(T0),
        next_due_at_ms: Some(T0 + 3_600 * 1_000),
        latest_version: Some("0.1.0".to_string()),
        ..UpdateState::new(InstallChannel::Npx)
    };
    let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let bg = mgr.spawn_background_loop(rx);
    tokio::task::yield_now().await;

    // Pass startup delay (fresh -> 0 calls).
    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    settle_paused_blocking().await;
    assert_eq!(fetcher.call_count(), 0);

    // Advance past TTL and burst 5 UiWake nudges -> must coalesce into a single 5s wake-grace and 1 fetch.
    clock.sleep_unix(Duration::from_secs(2 * 3_600));
    for _ in 0..5 {
        mgr.nudge_if_due(CheckTrigger::UiWake);
        tokio::task::yield_now().await;
    }
    wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
    assert_eq!(fetcher.call_count(), 0);

    clock.advance_awake(Duration::from_secs(5));
    tokio::time::advance(Duration::from_secs(5)).await;
    wait_paused_until(|| fetcher.call_count() >= 1).await;
    assert_eq!(fetcher.call_count(), 1);

    let _ = tx.send(true);
    let _ = bg.await;
}

// -------------------------------------------------------------------------
// Split Layer 2c Part 2: Real-Time Loopback HTTP Wire & Multi-Process Tests
// `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`
// -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_wire_npm_etag_304_pypi_pep691_and_github_429_302_fallback() {
    let npm_hits = Arc::new(AtomicUsize::new(0));
    let npm_hits_c = Arc::clone(&npm_hits);
    let gh_api_hits = Arc::new(AtomicUsize::new(0));
    let gh_api_hits_c = Arc::clone(&gh_api_hits);

    let router = Router::new()
        .route(
            "/npm/latest",
            get(move |headers: HeaderMap| {
                let hits = Arc::clone(&npm_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if headers
                        .get(http::header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        == Some("\"npm-e1\"")
                    {
                        return (
                            StatusCode::NOT_MODIFIED,
                            [(http::header::ETAG, "\"npm-e2\"")],
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        [(http::header::ETAG, "\"npm-e1\"")],
                        r#"{"version":"0.2.0"}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/npm/prerelease",
            get(|| async { r#"{"version":"0.2.0-dev.1"}"# }),
        )
        .route(
            "/npm/huge",
            get(|| async { " ".repeat(MAX_NPM_RESPONSE_BYTES + 16) }),
        )
        .route(
            "/simple/agy-companion/",
            get(|headers: HeaderMap| async move {
                assert_eq!(
                    headers
                        .get(http::header::ACCEPT)
                        .and_then(|v| v.to_str().ok()),
                    Some(PYPI_SIMPLE_ACCEPT_HEADER)
                );
                (
                    StatusCode::OK,
                    [(http::header::ETAG, "\"pypi-e1\"")],
                    r#"{
                        "meta": {"api-version": "1.1"},
                        "name": "agy-companion",
                        "files": [
                            {"filename": "agy_companion-0.2.1-py3-none-manylinux_2_17_x86_64.whl", "yanked": false},
                            {"filename": "agy_companion-0.2.5-py3-none-any.whl", "yanked": true},
                            {"filename": "agy_companion-0.2.6-py3-none-any.whl", "yanked": "regression in parser"},
                            {"filename": "agy_companion-0.2.7-py3-none-any.whl", "yanked": ""},
                            {"filename": "agy-companion-0.2.3.tar.gz", "yanked": null},
                            {"filename": "agy_companion-0.3.0-dev.1-py3-none-any.whl", "yanked": false},
                            {"filename": "agy_companion-0.3.0.dev1-py3-none-any.whl", "yanked": false},
                            {"filename": "other_pkg-9.9.9-py3-none-any.whl", "yanked": false}
                        ]
                    }"#,
                )
                    .into_response()
            }),
        )
        .route(
            "/simple/agy-companion",
            get(|| async {
                (
                    StatusCode::MOVED_PERMANENTLY,
                    [(http::header::LOCATION, "/simple/agy-companion/")],
                )
                    .into_response()
            }),
        )
        .route(
            "/pypi/legacy",
            get(|| async { r#"{"info":{"version":"0.2.4","yanked":false}}"# }),
        )
        .route(
            "/pypi/legacy-yanked-str",
            get(|| async { r#"{"info":{"version":"0.2.4","yanked":"bad build"}}"# }),
        )
        .route(
            "/gh/api/ok",
            get(move |headers: HeaderMap| {
                let hits = Arc::clone(&gh_api_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(
                        headers
                            .get(http::header::ACCEPT)
                            .and_then(|v| v.to_str().ok()),
                        Some(GITHUB_API_ACCEPT_HEADER)
                    );
                    if headers
                        .get(http::header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        == Some("W/\"gh-e1\"")
                    {
                        return StatusCode::NOT_MODIFIED.into_response();
                    }
                    (
                        StatusCode::OK,
                        [(http::header::ETAG, "W/\"gh-e1\"")],
                        r#"{"tag_name":"v0.2.8","draft":false,"prerelease":false}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/gh/api/rate-limited",
            get(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(http::header::RETRY_AFTER, "120")],
                    r#"{"message":"API rate limit exceeded"}"#,
                )
                    .into_response()
            }),
        )
        .route(
            "/gh/web/latest",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(
                        http::header::LOCATION,
                        "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.9",
                    )],
                )
                    .into_response()
            }),
        )
        .route(
            "/gh/web/bad-redirect",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(
                        http::header::LOCATION,
                        "https://evil.example/releases/tag/v9.9.9",
                    )],
                )
                    .into_response()
            }),
        );

    let (base, server) = spawn_mock_registry(router).await;

    // 1. npm 200 + ETag -> conditional 304 Not Modified updating ETag.
    let fetcher = HttpVersionFetcher::new(
        "agy-companion/0.1.0",
        format!("{base}/npm/latest"),
        format!("{base}/simple/agy-companion/"),
        format!("{base}/gh/api/ok"),
        format!("{base}/gh/web/latest"),
    )
    .expect("fetcher");

    let first = fetcher
        .fetch_latest(InstallChannel::Npx, None, T0)
        .await
        .expect("npm 200");
    assert_eq!(
        first,
        FetchVersionOutcome::Modified {
            latest_version: "0.2.0".to_string(),
            etag: Some("\"npm-e1\"".to_string()),
        }
    );
    let second = fetcher
        .fetch_latest(InstallChannel::Npx, Some("\"npm-e1\""), T0 + 1000)
        .await
        .expect("npm 304");
    assert_eq!(
        second,
        FetchVersionOutcome::NotModified {
            etag: Some("\"npm-e2\"".to_string()),
        }
    );
    assert_eq!(npm_hits.load(Ordering::SeqCst), 2);

    // 2. PyPI PEP 691 Simple JSON: skips bool-yanked, string-yanked, prereleases, wrong pkg;
    //    picks max stable `0.2.3` (`agy-companion-0.2.3.tar.gz` > `agy_companion-0.2.1-...whl`).
    let pypi = fetcher
        .fetch_latest(InstallChannel::Uvx, None, T0)
        .await
        .expect("pypi pep691");
    assert_eq!(
        pypi,
        FetchVersionOutcome::Modified {
            latest_version: "0.2.3".to_string(),
            etag: Some("\"pypi-e1\"".to_string()),
        }
    );

    // 3. PyPI omitting trailing `/` returns 301 -> rejected under S3 Policy::none().
    let pypi_no_slash = HttpVersionFetcher::new(
        "agy-companion/0.1.0",
        format!("{base}/npm/prerelease"),
        format!("{base}/simple/agy-companion"),
        format!("{base}/gh/api/rate-limited"),
        format!("{base}/gh/web/latest"),
    )
    .expect("fetcher2");
    assert!(
        pypi_no_slash
            .fetch_latest(InstallChannel::Uvx, None, T0)
            .await
            .is_err(),
        "301 without trailing slash must be rejected"
    );
    assert!(
        pypi_no_slash
            .fetch_latest(InstallChannel::Npx, None, T0)
            .await
            .is_err(),
        "npm prerelease must be rejected"
    );

    // 4. Legacy PyPI `/json` compatibility + string-yanked rejection.
    let pypi_legacy = HttpVersionFetcher::new(
        "agy-companion/0.1.0",
        format!("{base}/npm/huge"),
        format!("{base}/pypi/legacy"),
        format!("{base}/gh/api/rate-limited"),
        format!("{base}/gh/web/bad-redirect"),
    )
    .expect("fetcher3");
    assert_eq!(
        pypi_legacy
            .fetch_latest(InstallChannel::Uvx, None, T0)
            .await
            .expect("legacy pypi"),
        FetchVersionOutcome::Modified {
            latest_version: "0.2.4".to_string(),
            etag: None,
        }
    );
    assert!(
        pypi_legacy
            .fetch_latest(InstallChannel::Npx, None, T0)
            .await
            .is_err(),
        "oversized npm response must be rejected"
    );

    let pypi_legacy_yanked = HttpVersionFetcher::new(
        "agy-companion/0.1.0",
        format!("{base}/npm/latest"),
        format!("{base}/pypi/legacy-yanked-str"),
        format!("{base}/gh/api/ok"),
        format!("{base}/gh/web/latest"),
    )
    .expect("fetcher4");
    assert!(
        pypi_legacy_yanked
            .fetch_latest(InstallChannel::Uvx, None, T0)
            .await
            .is_err()
    );

    // 5. GitHub API ETag + 304 Not Modified on Direct/Local.
    let gh_first = fetcher
        .fetch_latest(InstallChannel::Direct, None, T0)
        .await
        .expect("gh 200");
    assert_eq!(
        gh_first,
        FetchVersionOutcome::Modified {
            latest_version: "0.2.8".to_string(),
            etag: Some("W/\"gh-e1\"".to_string()),
        }
    );
    let gh_304 = fetcher
        .fetch_latest(InstallChannel::Local, Some("W/\"gh-e1\""), T0 + 1000)
        .await
        .expect("gh 304");
    assert_eq!(gh_304, FetchVersionOutcome::NotModified { etag: None });
    assert_eq!(gh_api_hits.load(Ordering::SeqCst), 2);

    // 6. GitHub API 429 -> mandatory 302 NAT fallback succeeds when Location matches prefix!
    let gh_fallback = pypi_no_slash
        .fetch_latest(InstallChannel::Direct, None, T0)
        .await
        .expect("gh 429->302 fallback");
    assert_eq!(
        gh_fallback,
        FetchVersionOutcome::Modified {
            latest_version: "0.2.9".to_string(),
            etag: None,
        }
    );

    // 7. GitHub API 429 with bad fallback Location -> preserves RateLimited { retry_after: 120s }!
    let gh_bad_fb = pypi_legacy
        .fetch_latest(InstallChannel::Direct, None, T0)
        .await
        .expect_err("bad fallback must preserve RateLimited");
    assert_eq!(
        gh_bad_fb.kind,
        CheckErrorKind::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_check_lock_deduplicates_background_checks_across_windows() {
    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let clock = Arc::new(FakeClock::new(T0));
    let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.2.0".to_string(),
        etag: Some("\"e-win\"".to_string()),
    })]));

    let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir.clone());
    opts.current_version = "0.1.0".to_string();
    opts.disabled_by_env = Some(false);
    opts.default_channel_override = Some(InstallChannel::Npx);
    opts.clock = Some(clock.clone());
    opts.fetcher = Some(fetcher.clone());
    let mgr = UpdateManager::new(opts).expect("mgr");

    // Hold UpdateCheckLock externally (simulating sibling Window A checking).
    let held_lock = UpdateCheckLock::try_acquire(&data_dir)
        .expect("try_acquire")
        .expect("lock acquired");

    // Background auto-check skips when UpdateCheckLock is held -> 0 fetches!
    mgr.check_if_due().await;
    assert_eq!(fetcher.call_count(), 0);

    // Manual check bypasses UpdateCheckLock -> succeeds immediately!
    let manual = mgr.check_update_manual().await;
    assert_eq!(manual.state, UpdateLifecycleState::Available);
    assert_eq!(manual.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(fetcher.call_count(), 1);

    drop(held_lock);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_200_check_clears_persisted_failed_upgrade_on_disk_and_in_memory() {
    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let state_path = update_state_path(&data_dir);
    let clock = Arc::new(FakeClock::new(T0));

    // Seed a persisted Failed upgrade on disk.
    save_update_state(
        &state_path,
        &UpdateState {
            checked_at_ms: Some(T0 - 60_000),
            latest_version: Some("0.2.0".to_string()),
            last_upgrade: Some(LastUpgradeRecord {
                target_version: "0.2.0".to_string(),
                started_at_ms: T0 - 30_000,
                finished_at_ms: Some(T0 - 20_000),
                outcome: UpgradeOutcome::Failed,
                error: Some("previous upgrade failed".to_string()),
            }),
            ..UpdateState::new(InstallChannel::Npx)
        },
    )
    .unwrap();

    let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.2.0".to_string(),
        etag: Some("\"e-clear-fail\"".to_string()),
    })]));
    let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
    opts.current_version = "0.1.0".to_string();
    opts.disabled_by_env = Some(false);
    opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
    opts.clock = Some(clock);
    opts.fetcher = Some(fetcher);
    let mgr = UpdateManager::new(opts).expect("mgr");

    assert_eq!(mgr.get_status().state, UpdateLifecycleState::Failed);

    let after = mgr.check_update_manual().await;
    assert_eq!(
        after.state,
        UpdateLifecycleState::Available,
        "200 OK check must clear stale Failed upgrade in memory"
    );
    assert_eq!(after.error, None);

    let persisted = load_update_state(&state_path)
        .expect("load state")
        .expect("state exists");
    assert_eq!(
        persisted.last_upgrade, None,
        "200 OK check must clear stale Failed upgrade on disk too (not restore via merge)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_axis_config_opt_out_vs_env_kill_switch_and_error_preserves_cache() {
    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);

    let router = Router::new().route(
        "/npm/latest",
        get(move || {
            let h = Arc::clone(&hits_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    [(http::header::ETAG, "\"e-opt\"")],
                    r#"{"version":"0.2.0"}"#,
                )
            }
        }),
    );
    let (base, server) = spawn_mock_registry(router).await;

    // Axis 1: config.check_for_updates == Some(false) (env unset):
    // - auto checks disabled (0 HTTP)
    // - snapshot.state is normal (NOT Disabled)
    // - manual check_update_manual() STILL WORKS!
    let cfg = Config {
        check_for_updates: Some(false),
        ..Default::default()
    };
    cfg.save_secure(&cfg_path).unwrap();

    let mut opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts.current_version = "0.1.0".to_string();
    opts.disabled_by_env = Some(false);
    opts.default_channel_override = Some(InstallChannel::Npx);
    opts.npm_registry_url = format!("{base}/npm/latest");
    let mgr = UpdateManager::new(opts).expect("mgr");

    assert!(!mgr.auto_check_enabled_for_config(Some(&cfg)));
    assert!(!mgr.auto_check_disabled_by_env());
    assert_eq!(
        mgr.snapshot_for_config(&cfg).state,
        UpdateLifecycleState::UpToDate,
        "config opt-out must NOT force UpdateLifecycleState::Disabled"
    );

    mgr.check_if_due().await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "config opt-out must make 0 automatic background HTTP calls"
    );

    let manual = mgr.check_update_manual().await;
    assert_eq!(manual.state, UpdateLifecycleState::Available);
    assert_eq!(manual.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(mgr.manual_cooldown_remaining_secs(), None);
    assert!(mgr.last_attempt_at_ms().is_some());
    assert!(!mgr.checking());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "manual check must remain enabled when only config.check_for_updates == false"
    );

    // Immediate repeat manual check hits 60s cooldown and exposes remaining seconds for PR 3.
    let throttled = mgr.check_update_manual().await;
    assert_eq!(throttled.state, UpdateLifecycleState::Available);
    assert!(
        mgr.manual_cooldown_remaining_secs().is_some_and(|s| s > 0),
        "repeat manual check must expose manual_cooldown_remaining_secs"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // notify_config_auto_check_changed updates lock-free atomic flag immediately.
    mgr.notify_config_auto_check_changed(true);
    assert!(mgr.auto_check_enabled_for_config(None));
    mgr.notify_config_auto_check_changed(false);
    assert!(!mgr.auto_check_enabled_for_config(None));

    // Axis 2: env kill-switch -> Disabled, blocks auto + manual + upgrade, 0 HTTP!
    let mut env_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    env_opts.current_version = "0.1.0".to_string();
    env_opts.disabled_by_env = Some(true);
    env_opts.default_channel_override = Some(InstallChannel::Npx);
    env_opts.npm_registry_url = format!("{base}/npm/latest");
    let env_mgr = Arc::new(UpdateManager::new(env_opts).expect("env mgr"));

    assert!(env_mgr.auto_check_disabled_by_env());
    assert!(!env_mgr.auto_check_enabled_for_config(None));
    assert_eq!(env_mgr.get_status().state, UpdateLifecycleState::Disabled);
    env_mgr.check_if_due().await;
    assert_eq!(
        env_mgr.check_update_manual().await.state,
        UpdateLifecycleState::Disabled
    );
    assert_eq!(
        env_mgr.start_upgrade().await.state,
        UpdateLifecycleState::Disabled
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "env kill-switch must make 0 outbound HTTP calls"
    );

    // Error preserves cached latest_version and checked_at_ms.
    let enabled_cfg = Config {
        check_for_updates: Some(true),
        ..Default::default()
    };
    enabled_cfg.save_secure(&cfg_path).unwrap();
    let state_path = update_state_path(&data_dir);
    save_update_state(
        &state_path,
        &UpdateState {
            checked_at_ms: Some(1_000),
            latest_version: Some("0.2.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        },
    )
    .unwrap();
    let mut err_opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
    err_opts.current_version = "0.1.0".to_string();
    err_opts.disabled_by_env = Some(false);
    err_opts.default_channel_override = Some(InstallChannel::Npx);
    err_opts.npm_registry_url = "http://127.0.0.1:1/unreachable".to_string();
    let err_mgr = UpdateManager::new(err_opts).expect("err mgr");
    err_mgr.check_if_due().await;
    let after = err_mgr.get_status();
    assert_eq!(after.state, UpdateLifecycleState::Available);
    assert_eq!(after.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(after.checked_at_ms, Some(1_000));

    server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_upgrade_guards_idempotency_0600_log_window_b_reconcile_and_dual_clock_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let fake_npx = tmp.path().join("fake-npx");
    let marker = tmp.path().join("argv.txt");

    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nsleep 0.25\necho 'upgrade ok'\nexit 0\n",
        marker.display()
    );
    fs::write(&fake_npx, script).unwrap();
    fs::set_permissions(&fake_npx, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Refuse cleanly when latest_version == None (no bogus LastUpgradeRecord written).
    let mut opts_none = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts_none.current_version = "0.1.0".to_string();
    opts_none.disabled_by_env = Some(false);
    opts_none.default_channel_override = Some(InstallChannel::Npx);
    opts_none.executable_override = Some(Some(fake_npx.clone()));
    let mgr_none = Arc::new(UpdateManager::new(opts_none).expect("mgr_none"));
    let refused_none = mgr_none.start_upgrade().await;
    assert_eq!(refused_none.state, UpdateLifecycleState::UpToDate);
    assert!(refused_none.error.is_some());
    assert!(
        load_update_state(&update_state_path(&data_dir))
            .unwrap()
            .is_none(),
        "refusing latest_version==None must not persist bogus LastUpgradeRecord"
    );

    // 2. Direct / Local channels support one-click upgrade when a runner is available,
    //    spawning static npx argv, and fail cleanly without spawning when no runner exists.
    for channel in [InstallChannel::Direct, InstallChannel::Local] {
        let ch_dir = tmp.path().join(format!("data-{}-ok", channel.as_str()));
        let ch_marker = tmp.path().join(format!("argv-{}.txt", channel.as_str()));
        let ch_npx = tmp.path().join(format!("fake-npx-{}", channel.as_str()));
        let ch_script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            ch_marker.display()
        );
        fs::write(&ch_npx, ch_script).unwrap();
        fs::set_permissions(&ch_npx, fs::Permissions::from_mode(0o755)).unwrap();

        let mut opts_ch = UpdateManagerOptions::for_paths(cfg_path.clone(), ch_dir.clone());
        opts_ch.current_version = "0.1.0".to_string();
        opts_ch.disabled_by_env = Some(false);
        opts_ch.default_channel_override = Some(channel);
        opts_ch.executable_override = Some(Some(ch_npx));
        let mgr_ch = Arc::new(UpdateManager::new(opts_ch).expect("mgr_ch"));
        {
            let mut inner = mgr_ch.inner.write().unwrap();
            inner.state.latest_version = Some("0.2.0".to_string());
        }
        let before = mgr_ch.get_status();
        assert!(
            before.can_one_click_upgrade,
            "{channel} with resolved runner must advertise can_one_click_upgrade=true"
        );
        assert_eq!(
            before.fallback_command,
            "npx -y agy-companion@latest install"
        );

        let started = mgr_ch.start_upgrade().await;
        assert!(
            matches!(
                started.state,
                UpdateLifecycleState::Upgrading | UpdateLifecycleState::Upgraded
            ),
            "expected Upgrading or already-reaped Upgraded, got {:?}",
            started.state
        );
        assert!(
            started.error.is_none(),
            "unexpected error: {:?}",
            started.error
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if mgr_ch.get_status().state == UpdateLifecycleState::Upgraded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(mgr_ch.get_status().state, UpdateLifecycleState::Upgraded);
        assert_eq!(
            fs::read_to_string(&ch_marker).unwrap(),
            "-y\nagy-companion@latest\ninstall\n--channel\nnpx\n",
            "{channel} one-click upgrade must pass static npx runner argv"
        );

        // Without any runner on PATH: can_one_click_upgrade == false and fails cleanly without spawning.
        let miss_dir = tmp
            .path()
            .join(format!("data-{}-missing", channel.as_str()));
        let mut opts_miss = UpdateManagerOptions::for_paths(cfg_path.clone(), miss_dir);
        opts_miss.current_version = "0.1.0".to_string();
        opts_miss.disabled_by_env = Some(false);
        opts_miss.default_channel_override = Some(channel);
        opts_miss.executable_override = Some(None);
        let mgr_miss = Arc::new(UpdateManager::new(opts_miss).expect("mgr_miss"));
        {
            let mut inner = mgr_miss.inner.write().unwrap();
            inner.state.latest_version = Some("0.2.0".to_string());
        }
        assert!(
            !mgr_miss.get_status().can_one_click_upgrade,
            "{channel} with no runner must advertise can_one_click_upgrade=false"
        );
        let failed = mgr_miss.start_upgrade().await;
        assert!(!failed.can_one_click_upgrade);
        assert_eq!(failed.state, UpdateLifecycleState::Failed);
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|e| e.contains("npx or uvx not found on PATH")),
            "unexpected missing-runner error for {channel}: {:?}",
            failed.error
        );
    }

    // 3. Valid upgrade with newer latest_version: idempotent, writes 0600 log + start_token lock,
    //    and Window B fast-reconciles from Upgrading -> Upgraded!
    let now_ms = SystemClock::new().wall_now_ms();
    save_update_state(
        &update_state_path(&data_dir),
        &UpdateState {
            checked_at_ms: Some(now_ms),
            next_due_at_ms: Some(now_ms + 3_600 * 1_000),
            latest_version: Some("0.2.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        },
    )
    .unwrap();

    let hermetic_fetcher = Arc::new(MockFetcher::new(vec![]));
    let mut opts_a = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts_a.current_version = "0.1.0".to_string();
    opts_a.disabled_by_env = Some(false);
    opts_a.executable_override = Some(Some(fake_npx.clone()));
    opts_a.upgrade_timeout = Duration::from_secs(10);
    opts_a.fetcher = Some(hermetic_fetcher.clone());
    let mgr_a = Arc::new(UpdateManager::new(opts_a).expect("mgr_a"));

    let mut opts_b = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts_b.current_version = "0.1.0".to_string();
    opts_b.disabled_by_env = Some(false);
    opts_b.executable_override = Some(Some(fake_npx.clone()));
    opts_b.startup_delay = Duration::ZERO;
    opts_b.window_b_reconcile_interval = Duration::from_millis(40);
    opts_b.fetcher = Some(hermetic_fetcher.clone());
    let mgr_b = Arc::new(UpdateManager::new(opts_b).expect("mgr_b"));
    let (tx_b, rx_b) = tokio::sync::watch::channel(false);
    let bg_b = mgr_b.spawn_background_loop(rx_b);

    let first = mgr_a.start_upgrade().await;
    assert_eq!(first.state, UpdateLifecycleState::Upgrading);

    // Lock must record OS start_token on Unix.
    if let Some(lock) = read_upgrade_lock(&data_dir.join(UPGRADE_LOCK_FILENAME)) {
        assert!(
            lock.start_token.is_some(),
            "upgrade.lock must populate start_token on Unix"
        );
    }

    // Second call on Window A is idempotent.
    assert_eq!(
        mgr_a.start_upgrade().await.state,
        UpdateLifecycleState::Upgrading
    );

    // Window B clicks start_upgrade while Window A is running -> sees active lock -> Upgrading,
    // then fast-reconciles to Upgraded once Window A finishes (never wedges!).
    assert_eq!(
        mgr_b.start_upgrade().await.state,
        UpdateLifecycleState::Upgrading
    );

    // Wait for both managers to reach Upgraded AND for Window A's post-commit unlink of
    // upgrade.lock to complete (Window A intentionally commits terminal state to update-state.json
    // before removing upgrade.lock so Window B never observes a missing lock with Upgrading state).
    let lock_path = data_dir.join(UPGRADE_LOCK_FILENAME);
    for _ in 0..120 {
        if mgr_a.get_status().state == UpdateLifecycleState::Upgraded
            && mgr_b.get_status().state == UpdateLifecycleState::Upgraded
            && !lock_path.exists()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        hermetic_fetcher.call_count(),
        0,
        "fresh cache must make 0 background fetches during upgrade test"
    );
    assert_eq!(mgr_a.get_status().state, UpdateLifecycleState::Upgraded);
    assert_eq!(
        mgr_b.get_status().state,
        UpdateLifecycleState::Upgraded,
        "Window B must fast-reconcile out of Upgrading once Window A completes"
    );
    assert!(!lock_path.exists());

    let log_path = data_dir.join(UPGRADE_LOG_FILENAME);
    let log_mode = fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(log_mode, 0o600);
    assert!(
        fs::read_to_string(&log_path)
            .unwrap()
            .contains("upgrade ok")
    );
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "-y\nagy-companion@latest\ninstall\n--channel\nnpx\n"
    );

    let _ = tx_b.send(true);
    let _ = bg_b.await;

    // 4. Dual-clock upgrade waiter wall-clock ceiling (30m simulated via FakeClock):
    //    even while mono budget (180s) has not elapsed, jumping wall clock past ceiling reaps child!
    let sleep_npx = tmp.path().join("sleep-npx");
    fs::write(&sleep_npx, "#!/bin/sh\nsleep 30\n").unwrap();
    fs::set_permissions(&sleep_npx, fs::Permissions::from_mode(0o755)).unwrap();

    let data_dir2 = tmp.path().join("data-timeout");
    save_update_state(
        &update_state_path(&data_dir2),
        &UpdateState {
            checked_at_ms: Some(T0),
            latest_version: Some("0.2.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        },
    )
    .unwrap();
    let clock = Arc::new(FakeClock::new(T0));
    let mut opts_t = UpdateManagerOptions::for_paths(cfg_path, data_dir2);
    opts_t.current_version = "0.1.0".to_string();
    opts_t.disabled_by_env = Some(false);
    opts_t.executable_override = Some(Some(sleep_npx));
    opts_t.upgrade_timeout = Duration::from_secs(180);
    opts_t.upgrade_hard_wall_timeout = Duration::from_secs(30 * 60);
    opts_t.clock = Some(clock.clone());
    let mgr_t = Arc::new(UpdateManager::new(opts_t).expect("mgr_t"));

    assert_eq!(
        mgr_t.start_upgrade().await.state,
        UpdateLifecycleState::Upgrading
    );
    // Simulate overnight Unix sleep (+31m wall, 0s mono) -> dual-clock waiter reaps child!
    clock.sleep_unix(Duration::from_secs(31 * 60));

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if mgr_t.get_status().state == UpdateLifecycleState::Failed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let timed_out = mgr_t.get_status();
    assert_eq!(timed_out.state, UpdateLifecycleState::Failed);
    assert!(
        timed_out
            .error
            .as_deref()
            .is_some_and(|e| e.contains("wall-clock")),
        "expected wall-clock timeout error, got {:?}",
        timed_out.error
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_upgrade_uses_runtime_data_dir_cwd_and_surfaces_sanitized_log_hint() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let data_dir = tmp.path().join("runtime-data");
    let cwd_marker = tmp.path().join("child-cwd.txt");

    // 1. Child runs with current_dir == runtime_data_dir (verified via `pwd -P`),
    //    never inheriting the parent's cwd.
    let ok_stub = tmp.path().join("fake-npx-cwd");
    fs::write(
        &ok_stub,
        format!("#!/bin/sh\npwd -P > '{}'\nexit 0\n", cwd_marker.display()),
    )
    .unwrap();
    fs::set_permissions(&ok_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let mut opts_ok = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    opts_ok.current_version = "0.1.0".to_string();
    opts_ok.disabled_by_env = Some(false);
    opts_ok.default_channel_override = Some(InstallChannel::Local);
    opts_ok.executable_override = Some(Some(ok_stub));
    let mgr_ok = Arc::new(UpdateManager::new(opts_ok).expect("mgr_ok"));
    {
        let mut inner = mgr_ok.inner.write().unwrap();
        inner.state.latest_version = Some("0.2.0".to_string());
    }
    let _ = mgr_ok.start_upgrade().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if mgr_ok.get_status().state == UpdateLifecycleState::Upgraded {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(mgr_ok.get_status().state, UpdateLifecycleState::Upgraded);
    let observed_cwd = fs::read_to_string(&cwd_marker).unwrap();
    let expected_cwd = fs::canonicalize(&data_dir).unwrap();
    assert_eq!(
        Path::new(observed_cwd.trim()),
        expected_cwd.as_path(),
        "upgrade child must execute inside runtime_data_dir"
    );

    // 2. Non-zero exit surfaces a sanitized error line from upgrade.log (skipping
    //    stack frames and secret-bearing lines).
    let fail_dir = tmp.path().join("runtime-fail");
    let fail_stub = tmp.path().join("fake-npx-fail");
    fs::write(
        &fail_stub,
        "#!/bin/sh\necho 'Authorization: Bearer secret-tok' >&2\necho 'Error: ENOENT: simulated registry failure' >&2\necho '    at Object.<anonymous> (cli.js:1:1)' >&2\necho 'Node.js v24.16.0' >&2\nexit 7\n",
    )
    .unwrap();
    fs::set_permissions(&fail_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let mut opts_fail = UpdateManagerOptions::for_paths(cfg_path, fail_dir);
    opts_fail.current_version = "0.1.0".to_string();
    opts_fail.disabled_by_env = Some(false);
    opts_fail.default_channel_override = Some(InstallChannel::Npx);
    opts_fail.executable_override = Some(Some(fail_stub));
    let mgr_fail = Arc::new(UpdateManager::new(opts_fail).expect("mgr_fail"));
    {
        let mut inner = mgr_fail.inner.write().unwrap();
        inner.state.latest_version = Some("0.2.0".to_string());
    }
    let _ = mgr_fail.start_upgrade().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if mgr_fail.get_status().state == UpdateLifecycleState::Failed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let failed = mgr_fail.get_status();
    assert_eq!(failed.state, UpdateLifecycleState::Failed);
    let err_msg = failed.error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("status 7") && err_msg.contains("simulated registry failure"),
        "expected status + sanitized upgrade.log hint, got: {err_msg:?}"
    );
    assert!(
        !err_msg.contains("secret-tok"),
        "must never leak Bearer tokens from upgrade.log: {err_msg:?}"
    );
}

#[tokio::test]
async fn local_and_direct_checks_align_with_resolved_upgrade_runner_and_scope_etag() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let fake_npx = tmp.path().join("fake-npx");

    // 1. Local install with npx runner available checks npm (InstallChannel::Npx),
    //    scopes etag_channel = Some(Npx), and preserves install_channel = Local.
    let dir_with_runner = tmp.path().join("data-local-runner");
    let fetcher_runner = Arc::new(MockFetcher::new(vec![
        Ok(FetchVersionOutcome::Modified {
            latest_version: "0.2.0".to_string(),
            etag: Some("\"npm-etag-1\"".to_string()),
        }),
        Ok(FetchVersionOutcome::NotModified { etag: None }),
    ]));
    let mut opts_runner =
        UpdateManagerOptions::for_paths(cfg_path.clone(), dir_with_runner.clone());
    opts_runner.current_version = "0.1.0".to_string();
    opts_runner.disabled_by_env = Some(false);
    opts_runner.default_channel_override = Some(InstallChannel::Local);
    opts_runner.executable_override = Some(Some(fake_npx));
    opts_runner.clock = Some(Arc::new(FakeClock::new(1_700_000_000_000)));
    opts_runner.fetcher = Some(fetcher_runner.clone());
    let mgr_runner = UpdateManager::new(opts_runner).expect("mgr_runner");

    let snap1 = mgr_runner.check_update_manual().await;
    assert_eq!(snap1.channel, InstallChannel::Local);
    assert_eq!(snap1.latest_version.as_deref(), Some("0.2.0"));
    assert!(snap1.can_one_click_upgrade);

    let disk_state = load_update_state(&update_state_path(&dir_with_runner))
        .unwrap()
        .expect("persisted state");
    assert_eq!(disk_state.install_channel, InstallChannel::Local);
    assert_eq!(disk_state.etag_channel, Some(InstallChannel::Npx));
    assert_eq!(disk_state.etag.as_deref(), Some("\"npm-etag-1\""));

    let calls_1 = fetcher_runner.recorded_calls();
    assert_eq!(calls_1.len(), 1);
    assert_eq!(calls_1[0].0, InstallChannel::Npx);
    assert_eq!(calls_1[0].1, None);

    // 2. Local install with NO runner on PATH falls back to GitHub Releases (Local)
    //    and does NOT send an npm-scoped ETag to GitHub.
    let fetcher_no_runner = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
        latest_version: "0.2.1".to_string(),
        etag: Some("W/\"gh-etag-1\"".to_string()),
    })]));
    let mut opts_none = UpdateManagerOptions::for_paths(cfg_path, dir_with_runner.clone());
    opts_none.current_version = "0.1.0".to_string();
    opts_none.disabled_by_env = Some(false);
    opts_none.default_channel_override = Some(InstallChannel::Local);
    opts_none.executable_override = Some(None);
    opts_none.clock = Some(Arc::new(FakeClock::new(1_700_000_100_000)));
    opts_none.fetcher = Some(fetcher_no_runner.clone());
    let mgr_none = UpdateManager::new(opts_none).expect("mgr_none");

    let snap2 = mgr_none.check_update_manual().await;
    assert_eq!(snap2.channel, InstallChannel::Local);
    assert_eq!(snap2.latest_version.as_deref(), Some("0.2.1"));
    assert!(!snap2.can_one_click_upgrade);

    let calls_2 = fetcher_no_runner.recorded_calls();
    assert_eq!(calls_2.len(), 1);
    assert_eq!(calls_2[0].0, InstallChannel::Local);
    assert_eq!(
        calls_2[0].1, None,
        "npm-scoped ETag must never be sent when falling back to GitHub Releases"
    );
}
