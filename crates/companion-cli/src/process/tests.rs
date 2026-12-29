use std::collections::HashMap;

use super::*;

#[test]
fn parse_linux_proc_stat_handles_spaces_parens_and_zombies() {
    // Real-world Linux /proc/pid/stat where comm contains spaces and parentheses.
    let line = "4242 (Antigravity (Main) App) S 1000 4242 4242 0 -1 4194304 100 0 0 0 10 20 0 0 20 0 1 0 987654321 12345 100";
    assert_eq!(
        parse_linux_proc_stat_state_ppid_starttime(line),
        Some(('S', 1000, "987654321"))
    );
    assert_eq!(
        parse_linux_proc_stat_comm(line),
        Some("Antigravity (Main) App")
    );

    let zombie =
        "4243 (agy-companion) Z 1000 4243 4243 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 55555 0 0";
    assert_eq!(
        parse_linux_proc_stat_state_ppid_starttime(zombie),
        Some(('Z', 1000, "55555"))
    );

    assert_eq!(
        parse_linux_proc_stat_state_ppid_starttime("malformed"),
        None
    );
}

#[test]
fn parse_unix_ps_helpers_parse_state_lstart_and_ppid_comm() {
    assert_eq!(
        parse_unix_ps_state_lstart("  Ss   Thu Nov 26 21:00:01 2026  "),
        Some(("Ss", "Thu Nov 26 21:00:01 2026"))
    );
    assert_eq!(
        parse_unix_ps_state_lstart("Z+   Thu Nov 26 21:00:01 2026"),
        Some(("Z+", "Thu Nov 26 21:00:01 2026"))
    );
    assert_eq!(parse_unix_ps_state_lstart("   "), None);
    assert_eq!(parse_unix_ps_state_lstart("Ss"), None);

    // Zombie / exiting ps states (e.g. macOS `(agy-companion)` during exit) must be treated as dead.
    let (zombie_state, zombie_cmd) =
        parse_unix_ps_state_lstart("  Z+   (agy-companion)  ").expect("parse zombie state/cmd");
    assert!(is_unix_ps_zombie_or_exiting_state(zombie_state));
    assert_eq!(zombie_cmd, "(agy-companion)");
    assert!(is_unix_ps_zombie_or_exiting_state("Z"));
    assert!(is_unix_ps_zombie_or_exiting_state("ZN"));
    assert!(is_unix_ps_zombie_or_exiting_state("X"));
    assert!(is_unix_ps_zombie_or_exiting_state("X+"));
    assert!(!is_unix_ps_zombie_or_exiting_state("Ss"));
    assert!(!is_unix_ps_zombie_or_exiting_state("R+"));
    assert!(!is_unix_ps_zombie_or_exiting_state(""));

    assert_eq!(
        parse_unix_ps_ppid_comm(
            "  1234 /Applications/Antigravity.app/Contents/MacOS/Antigravity Helper "
        ),
        Some((
            1234,
            "/Applications/Antigravity.app/Contents/MacOS/Antigravity Helper".to_string()
        ))
    );
    assert_eq!(parse_unix_ps_ppid_comm("notapid /bin/zsh"), None);
    assert_eq!(parse_unix_ps_ppid_comm("1234   "), None);
}

#[test]
fn parse_windows_tasklist_csv_matches_exact_pid() {
    let csv = "\"Antigravity.exe\",\"4321\",\"Console\",\"1\",\"120,000 K\"\r\n";
    assert!(parse_windows_tasklist_csv_matches_pid(csv, 4321));
    assert!(!parse_windows_tasklist_csv_matches_pid(csv, 432));
    assert!(!parse_windows_tasklist_csv_matches_pid(
        "INFO: No tasks are running which match the specified criteria.\r\n",
        4321
    ));
}

#[test]
fn find_matching_host_ancestor_walks_hops_skips_helpers_and_guards_cycles() {
    assert_eq!(
        classify_host_ancestor_basename("/Applications/Antigravity.app/Contents/MacOS/Antigravity"),
        Some(HostKind::Desktop)
    );
    assert_eq!(
        classify_host_ancestor_basename("antigravity"),
        Some(HostKind::Desktop)
    );
    assert_eq!(
        classify_host_ancestor_basename(r"C:\Program Files\Antigravity\Antigravity.exe"),
        Some(HostKind::Desktop)
    );
    assert_eq!(
        classify_host_ancestor_basename("/usr/local/bin/agy"),
        Some(HostKind::Hub)
    );
    assert_eq!(
        classify_host_ancestor_basename("agy.exe"),
        Some(HostKind::Hub)
    );
    assert_eq!(
        classify_host_ancestor_basename(
            "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper"
        ),
        None
    );
    assert_eq!(
        classify_host_ancestor_basename("/usr/local/bin/agy-companion"),
        None
    );
    assert_eq!(classify_host_ancestor_basename("agy-companion.exe"), None);

    // 3-hop chain: hook-env (500) -> zsh (400) -> Antigravity Helper (300) -> Antigravity (200) -> launchd (1)
    let tree: HashMap<u32, (u32, &str)> = HashMap::from([
        (500, (400, "/usr/local/bin/agy-companion")),
        (400, (300, "/bin/zsh")),
        (
            300,
            (
                200,
                "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
            ),
        ),
        (
            200,
            (
                1,
                "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
            ),
        ),
    ]);
    let found = find_matching_host_ancestor_with(500, MAX_ANCESTOR_HOPS, |pid| {
        tree.get(&pid).map(|(p, n)| (*p, (*n).to_string()))
    });
    assert_eq!(
        found,
        Some(HostAncestor {
            pid: 200,
            kind: HostKind::Desktop
        })
    );

    // Hub chain: sidecar (600) -> agy-companion (500) -> agy (250) -> init (1)
    let hub_tree: HashMap<u32, (u32, &str)> = HashMap::from([
        (600, (500, "/usr/local/bin/agy-companion")),
        (500, (250, "/usr/local/bin/agy-companion")),
        (250, (1, "/usr/local/bin/agy")),
    ]);
    let hub_found = find_matching_host_ancestor_with(600, MAX_ANCESTOR_HOPS, |pid| {
        hub_tree.get(&pid).map(|(p, n)| (*p, (*n).to_string()))
    });
    assert_eq!(
        hub_found,
        Some(HostAncestor {
            pid: 250,
            kind: HostKind::Hub
        })
    );

    // Respects max_hops bound (2 hops stops at Antigravity Helper, never reaches 200).
    let bounded = find_matching_host_ancestor_with(500, 2, |pid| {
        tree.get(&pid).map(|(p, n)| (*p, (*n).to_string()))
    });
    assert_eq!(bounded, None);

    // Guards against cycles in parent pointers.
    let cycle: HashMap<u32, (u32, &str)> = HashMap::from([
        (10, (20, "agy-companion")),
        (20, (30, "zsh")),
        (30, (20, "sh")),
    ]);
    let cycle_res = find_matching_host_ancestor_with(10, MAX_ANCESTOR_HOPS, |pid| {
        cycle.get(&pid).map(|(p, n)| (*p, (*n).to_string()))
    });
    assert_eq!(cycle_res, None);
}

#[test]
fn watched_process_identity_detects_live_self_and_rejects_pid_reuse_token_mismatch() {
    let self_pid = std::process::id();
    let id = snapshot_watched_process(self_pid).expect("snapshot self");
    assert_eq!(id.pid, self_pid);
    assert!(
        id.start_token.is_some(),
        "self snapshot must capture a start_token on Unix and Windows"
    );
    assert!(is_watched_process_alive(&id));

    // Simulated PID reuse with a different start token must report not alive.
    let reused = WatchedProcessIdentity {
        pid: self_pid,
        start_token: Some("0000-wrong-start-token".to_string()),
    };
    assert!(!is_watched_process_alive(&reused));
}

#[test]
fn watched_process_identity_matches_handles_token_presence_fail_closed() {
    let expected_with_token = WatchedProcessIdentity {
        pid: 4242,
        start_token: Some("133800000000000000".to_string()),
    };
    assert!(watched_process_identity_matches(
        &expected_with_token,
        &expected_with_token
    ));
    assert!(!watched_process_identity_matches(
        &expected_with_token,
        &WatchedProcessIdentity {
            pid: 4242,
            start_token: Some("133800000000000001".to_string()),
        }
    ));
    // Expected token present, current snapshot lacks token (e.g. Windows ACCESS_DENIED on reused PID) -> fail closed.
    assert!(!watched_process_identity_matches(
        &expected_with_token,
        &WatchedProcessIdentity {
            pid: 4242,
            start_token: None,
        }
    ));
    // Different PID -> false even without tokens.
    assert!(!watched_process_identity_matches(
        &WatchedProcessIdentity {
            pid: 4242,
            start_token: None,
        },
        &WatchedProcessIdentity {
            pid: 4243,
            start_token: None,
        }
    ));
    // Legacy caller with start_token: None matches same PID.
    assert!(watched_process_identity_matches(
        &WatchedProcessIdentity {
            pid: 4242,
            start_token: None,
        },
        &expected_with_token
    ));
}

#[test]
fn remove_pid_file_if_matches_locked_skips_unlink_on_timeout_and_preserves_symlink() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let pid_path = temp.path().join(crate::daemon::PROXY_PID_FILENAME);
    let port = 31_415;

    let info = ProxyPidInfo {
        pid: 40_001,
        port,
        version: "0.2.1-dev.0".to_string(),
        started_at_ms: 1_000,
        binary_path: "/usr/local/bin/agy-companion".to_string(),
        control_token: None,
    };
    let payload = serde_json::to_string_pretty(&info).expect("serialize pid");
    fs::write(&pid_path, &payload).expect("write proxy.pid");

    let lock_guard = crate::daemon::PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire startup lock")
        .expect("lock must be free");

    // Contended lock timeout must skip unlink completely (never fall through unlocked).
    remove_pid_file_if_matches_locked_with_timeout(
        &pid_path,
        info.pid,
        port,
        Duration::from_millis(50),
        Duration::from_millis(10),
    );
    assert!(
        pid_path.is_file(),
        "locked PID cleanup must preserve proxy.pid when lock acquisition times out"
    );
    assert_eq!(read_proxy_pid(&pid_path).expect("read"), Some(info.clone()));

    // Once lock is released, locked cleanup succeeds.
    drop(lock_guard);
    remove_pid_file_if_matches_locked_with_timeout(
        &pid_path,
        info.pid,
        port,
        Duration::from_millis(50),
        Duration::from_millis(10),
    );
    assert!(
        !pid_path.exists(),
        "locked PID cleanup must remove matching proxy.pid once lock is free"
    );

    // Symlinked proxy.pid must short-circuit via symlink_metadata without creating proxy.<port>.lock.
    #[cfg(unix)]
    {
        let sym_dir = temp.path().join("sym_case");
        fs::create_dir(&sym_dir).expect("mkdir sym_case");
        let sym_pid_path = sym_dir.join(crate::daemon::PROXY_PID_FILENAME);
        let target_path = temp.path().join("real_target.pid");
        fs::write(&target_path, &payload).expect("write target");
        std::os::unix::fs::symlink(&target_path, &sym_pid_path).expect("symlink pid");

        remove_pid_file_if_matches_locked_with_timeout(
            &sym_pid_path,
            info.pid,
            port,
            Duration::from_millis(50),
            Duration::from_millis(10),
        );
        assert!(
            fs::symlink_metadata(&sym_pid_path)
                .expect("symlink metadata")
                .file_type()
                .is_symlink(),
            "symlinked proxy.pid must remain untouched"
        );
        assert!(
            target_path.is_file(),
            "symlink target must remain untouched"
        );
        assert!(
            !crate::daemon::port_startup_lock_path(&sym_dir, port).exists(),
            "symlink check must return before creating proxy.<port>.lock"
        );
    }
}

#[tokio::test]
async fn remove_pid_file_if_matches_locked_async_skips_unlink_on_timeout_and_removes_when_unlocked()
{
    let temp = tempfile::TempDir::new().expect("tempdir");
    let pid_path = temp.path().join(crate::daemon::PROXY_PID_FILENAME);
    let port = 31_416;

    let info = ProxyPidInfo {
        pid: 40_002,
        port,
        version: "0.2.1-dev.0".to_string(),
        started_at_ms: 1_000,
        binary_path: "/usr/local/bin/agy-companion".to_string(),
        control_token: None,
    };
    let payload = serde_json::to_string_pretty(&info).expect("serialize pid");
    fs::write(&pid_path, &payload).expect("write proxy.pid");

    let lock_guard = crate::daemon::PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire startup lock")
        .expect("lock must be free");

    remove_pid_file_if_matches_locked_async_with_timeout(
        &pid_path,
        info.pid,
        port,
        Duration::from_millis(50),
        Duration::from_millis(10),
    )
    .await;
    assert!(
        pid_path.is_file(),
        "async locked PID cleanup must preserve proxy.pid on timeout"
    );

    drop(lock_guard);
    remove_pid_file_if_matches_locked_async_with_timeout(
        &pid_path,
        info.pid,
        port,
        Duration::from_millis(50),
        Duration::from_millis(10),
    )
    .await;
    assert!(
        !pid_path.exists(),
        "async locked PID cleanup must remove matching proxy.pid once lock is free"
    );
}

#[test]
fn mcp_process_identity_and_pid_filename_verification_behave_fail_closed() {
    assert_eq!(parse_mcp_pid_filename("mcp-1234.pid"), Some(1234));
    assert_eq!(parse_mcp_pid_filename("mcp-0.pid"), None);
    assert_eq!(parse_mcp_pid_filename("mcp-abc.pid"), None);
    assert_eq!(parse_mcp_pid_filename("mcp-.pid"), None);
    assert_eq!(parse_mcp_pid_filename("proxy.pid"), None);

    assert!(is_companion_mcp_process(
        "/Users/alice/.local/share/agy-companion/bin/agy-companion",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion mcp",
        ""
    ));
    assert!(is_companion_mcp_process(
        r"C:\Users\alice\AppData\Local\agy-companion\bin\0.5.7-dev.0\agy-companion.exe",
        r#""C:\Users\alice\AppData\Local\agy-companion\bin\0.5.7-dev.0\agy-companion.exe" mcp"#,
        ""
    ));
    assert!(!is_companion_mcp_process(
        "/Users/alice/.local/share/agy-companion/bin/agy-companion",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion serve",
        ""
    ));
    assert!(!is_companion_mcp_process(
        "/usr/bin/python3",
        "/usr/bin/python3 -c 'agy-companion mcp'",
        ""
    ));

    for bad_pid in [0u32, 1u32, std::process::id(), (i32::MAX as u32) + 1] {
        let info = McpPidInfo {
            pid: bad_pid,
            started_at_ms: 0,
            version: "0.5.7-dev.0".to_string(),
        };
        assert!(
            matches!(
                verify_mcp_pid_process(&info).expect("verify mcp pid"),
                PidVerifyResult::UnrelatedProcess { .. }
            ),
            "bad MCP PID {bad_pid} must be rejected as UnrelatedProcess"
        );
    }
}

#[tokio::test]
async fn stop_mcp_from_pid_dirs_rejects_mismatched_filename_pid_and_preserves_symlink() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let bad_pid_path = temp.path().join("mcp-1001.pid");
    let mismatched = McpPidInfo {
        pid: 1002,
        started_at_ms: 1_000,
        version: "0.5.7-dev.0".to_string(),
    };
    fs::write(
        &bad_pid_path,
        serde_json::to_string_pretty(&mismatched).expect("json"),
    )
    .expect("write mismatched pid");

    let mut warnings = Vec::new();
    let (stopped, pids) =
        stop_mcp_from_pid_dirs(&[temp.path().to_path_buf()], false, &mut warnings).await;
    assert_eq!(stopped, 0);
    assert!(pids.is_empty());
    assert!(bad_pid_path.exists());
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("filename PID 1001 does not match JSON PID 1002")),
        "expected filename mismatch warning, got: {warnings:?}"
    );

    #[cfg(unix)]
    {
        let sym_path = temp.path().join("mcp-2002.pid");
        let target = temp.path().join("real_mcp.pid");
        let valid = McpPidInfo {
            pid: 2002,
            started_at_ms: 1_000,
            version: "0.5.7-dev.0".to_string(),
        };
        fs::write(&target, serde_json::to_string_pretty(&valid).expect("json"))
            .expect("write target");
        std::os::unix::fs::symlink(&target, &sym_path).expect("symlink mcp pid");

        let mut sym_warnings = Vec::new();
        let _ =
            stop_mcp_from_pid_dirs(&[temp.path().to_path_buf()], false, &mut sym_warnings).await;
        assert!(
            fs::symlink_metadata(&sym_path)
                .expect("symlink metadata")
                .file_type()
                .is_symlink(),
            "symlinked mcp-*.pid must remain untouched"
        );
        assert!(target.is_file(), "symlink target must remain untouched");
    }
}

#[test]
fn os_process_liveness_checker_snapshots_live_self_and_rejects_mismatch_or_dead() {
    use companion_proxy::ProcessLivenessChecker;

    let checker = OsProcessLivenessChecker;
    let self_pid = std::process::id();
    let id = checker.snapshot(self_pid).expect("snapshot self");
    assert_eq!(id.pid, self_pid);
    assert!(id.start_token.is_some());
    assert!(checker.is_alive(&id));

    let wrong_token = companion_proxy::WatchedProcessIdentity {
        pid: self_pid,
        start_token: Some("wrong-start-token".to_string()),
    };
    assert!(!checker.is_alive(&wrong_token));

    assert_eq!(checker.snapshot(0), None);
    assert_eq!(checker.snapshot(1), None);
}
