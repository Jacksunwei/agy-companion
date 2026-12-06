use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;

fn row(pid: u32, parent_pid: u32, name: &str, exe: &str, cmd: &str) -> ProcessRow {
    ProcessRow {
        pid,
        parent_pid,
        name: Some(name.to_string()),
        exe: Some(exe.to_string()),
        command_line: Some(cmd.to_string()),
    }
}

const AG_EXE: &str = r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe";

#[test]
fn find_antigravity_main_walks_past_language_server_and_electron_children() {
    let rows = vec![
        row(
            100,
            1,
            "explorer.exe",
            r"C:\Windows\explorer.exe",
            "explorer.exe",
        ),
        row(
            200,
            100,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\""),
        ),
        row(
            300,
            200,
            "language_server.exe",
            r"C:\ag\language_server.exe",
            "language_server.exe --standalone",
        ),
        row(
            400,
            300,
            "agy-companion.exe",
            r"C:\bin\agy-companion.exe",
            "serve",
        ),
        // A renderer between the sidecar and main must be skipped, not returned.
        row(
            500,
            200,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" --type=renderer --lang=en-US"),
        ),
        row(
            600,
            500,
            "agy-companion.exe",
            r"C:\bin\agy-companion.exe",
            "serve",
        ),
    ];
    let expected = Some(AntigravityMain {
        pid: 200,
        exe: PathBuf::from(AG_EXE),
    });
    assert_eq!(find_antigravity_main_in(&rows, 400), expected);
    assert_eq!(find_antigravity_main_in(&rows, 600), expected);

    // No Antigravity ancestor (CLI run from a terminal), unknown self, and parent cycles.
    assert_eq!(find_antigravity_main_in(&rows, 100), None);
    assert_eq!(find_antigravity_main_in(&rows, 999), None);
    let cyclic = vec![
        row(10, 11, "a.exe", r"C:\a.exe", "a"),
        row(11, 10, "b.exe", r"C:\b.exe", "b"),
    ];
    assert_eq!(find_antigravity_main_in(&cyclic, 10), None);

    // A main row without an absolute executable path cannot be relaunched.
    let no_exe = vec![
        row(200, 100, "Antigravity.exe", "", "Antigravity.exe"),
        row(
            400,
            200,
            "agy-companion.exe",
            r"C:\bin\agy-companion.exe",
            "serve",
        ),
    ];
    assert_eq!(find_antigravity_main_in(&no_exe, 400), None);
}

#[test]
fn find_antigravity_main_excludes_electron_script_runners_and_preserves_reuse_window_r() {
    let rows = vec![
        row(
            200,
            100,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" -r"),
        ),
        row(
            300,
            200,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" \"--import=file:///plugin/loader.mjs\" main.mjs"),
        ),
        row(
            301,
            300,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" --ms-enable-electron-run-as-node script.js"),
        ),
        row(
            302,
            301,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" --require ./preload.js app.js"),
        ),
        row(
            303,
            302,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" \"--eval=console.log(1)\""),
        ),
        row(
            304,
            303,
            "Antigravity.exe",
            AG_EXE,
            &format!("\"{AG_EXE}\" -e \"1+1\""),
        ),
        row(
            400,
            304,
            "agy-companion.exe",
            r"C:\bin\agy-companion.exe",
            "serve",
        ),
    ];
    assert_eq!(
        find_antigravity_main_in(&rows, 400),
        Some(AntigravityMain {
            pid: 200,
            exe: PathBuf::from(AG_EXE),
        })
    );
}

#[test]
fn helper_command_line_quotes_validated_absolute_paths_only() {
    let ag = AntigravityMain {
        pid: 4242,
        exe: PathBuf::from(r"C:\Program Files\Antigravity\Antigravity.exe"),
    };
    let exe = Path::new(r"C:\Users\O'Brien\AppData\Local\agy-companion\bin\agy-companion.exe");
    let config = Path::new(r"C:\Users\O'Brien\AppData\Roaming\agy-companion\config.json");
    assert_eq!(
        build_helper_command_line(exe, &ag, config).expect("valid paths"),
        "\"C:\\Users\\O'Brien\\AppData\\Local\\agy-companion\\bin\\agy-companion.exe\" launch --after-exit 4242 --config \"C:\\Users\\O'Brien\\AppData\\Roaming\\agy-companion\\config.json\" --app \"C:\\Program Files\\Antigravity\\Antigravity.exe\""
    );
    for bad in [
        "relative\\agy-companion.exe",
        "C:relative\\a.exe",
        "\\relative",
        "C:\\dir\\",
        "C:\\dir\\a\"b.exe",
        "C:\\dir\\a\nb.exe",
        "",
    ] {
        assert!(
            build_helper_command_line(Path::new(bad), &ag, config).is_err(),
            "{bad:?} must be rejected"
        );
    }
}

#[derive(Default)]
struct FakeState {
    /// Live processes: pid -> start token.
    live: std::collections::HashMap<u32, String>,
    spawned: Vec<(String, PathBuf)>,
    killed: Vec<(u32, String)>,
    token_queries: Vec<u32>,
    next_pid: u32,
    main: Option<AntigravityMain>,
    /// Next spawn returns `start_token: None` (simulating an immediate exit).
    immediate_exit_next: bool,
}

#[derive(Clone, Default)]
struct FakePlatform(Arc<Mutex<FakeState>>);

impl FakePlatform {
    fn with_main() -> Self {
        let fake = Self::default();
        {
            let mut s = fake.0.lock().unwrap();
            s.next_pid = 7000;
            let main_pid = 4242;
            s.live.insert(main_pid, "main-token-4242".to_string());
            s.main = Some(AntigravityMain {
                pid: main_pid,
                exe: std::env::temp_dir().join("Antigravity.exe"),
            });
        }
        fake
    }
    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.0.lock().unwrap()
    }
}

impl ReopenPlatform for FakePlatform {
    fn find_antigravity_main(&self) -> Result<AntigravityMain, String> {
        self.state()
            .main
            .clone()
            .ok_or_else(|| REOPEN_UNSUPPORTED_MESSAGE.to_string())
    }
    fn spawn_helper(&self, command_line: &str, cwd: &Path) -> Result<SpawnedHelper, String> {
        let mut s = self.state();
        s.next_pid += 1;
        let pid = s.next_pid;
        s.spawned
            .push((command_line.to_string(), cwd.to_path_buf()));
        if s.immediate_exit_next {
            s.immediate_exit_next = false;
            return Ok(SpawnedHelper {
                pid,
                start_token: None,
            });
        }
        let start_token = format!("token-{pid}");
        s.live.insert(pid, start_token.clone());
        Ok(SpawnedHelper {
            pid,
            start_token: Some(start_token),
        })
    }
    fn process_start_token(&self, pid: u32) -> Option<String> {
        let mut s = self.state();
        s.token_queries.push(pid);
        s.live.get(&pid).cloned()
    }
    fn kill_process(&self, pid: u32, start_token: &str) {
        let mut s = self.state();
        s.killed.push((pid, start_token.to_string()));
        if s.live.get(&pid).map(String::as_str) == Some(start_token) {
            s.live.remove(&pid);
        }
    }
}

fn manager(tmp: &TempDir, fake: &FakePlatform) -> ReopenManager {
    ReopenManager::with_platform(
        tmp.path(),
        tmp.path().join("config.json"),
        std::env::temp_dir().join("agy-companion.exe"),
        Arc::new(fake.clone()),
    )
}

#[test]
fn start_spawns_one_helper_records_lock_and_is_idempotent_while_live() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::with_main();
    let mgr = manager(&tmp, &fake);

    assert!(!mgr.is_pending());
    mgr.start().expect("start");
    assert!(mgr.is_pending());
    mgr.start().expect("second start is a no-op");
    {
        let s = fake.state();
        assert_eq!(s.spawned.len(), 1, "a live helper must not be duplicated");
        let (cmd, cwd) = &s.spawned[0];
        assert!(cmd.contains(" launch --after-exit 4242 --config "), "{cmd}");
        assert_eq!(cwd, tmp.path(), "helper cwd is the live config dir");
    }
    let lock = read_reopen_lock(&tmp.path().join(REOPEN_LOCK_FILENAME)).expect("lock");
    assert_eq!(
        lock,
        ReopenLockInfo {
            pid: 7001,
            start_token: "token-7001".to_string(),
            antigravity_pid: 4242,
        }
    );
}

#[test]
fn stale_lock_from_dead_or_recycled_helper_clears_pending_and_allows_respawn() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::with_main();
    let mgr = manager(&tmp, &fake);
    let lock_path = tmp.path().join(REOPEN_LOCK_FILENAME);

    // Helper died (reboot / crash): pid no longer running.
    mgr.start().unwrap();
    fake.state().live.clear();
    assert!(!mgr.is_pending());
    assert!(!lock_path.exists(), "stale lock is removed");

    // Pid recycled by an unrelated process: same pid, different start token.
    mgr.start().unwrap();
    fake.state().live.insert(7002, "someone-else".to_string());
    assert!(!mgr.is_pending());
    assert!(fake.state().killed.is_empty(), "never kill a recycled pid");
    mgr.start().unwrap();
    assert_eq!(fake.state().spawned.len(), 3);
    assert!(mgr.is_pending());

    // Corrupt lock contents read as not pending.
    std::fs::write(&lock_path, b"{not json").unwrap();
    assert!(!mgr.is_pending());
}

#[test]
fn cancel_kills_only_the_verified_helper_and_clears_pending() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::with_main();
    let mgr = manager(&tmp, &fake);

    mgr.cancel().expect("cancel without a helper is a no-op");
    assert!(fake.state().killed.is_empty());

    mgr.start().unwrap();
    mgr.cancel().expect("cancel");
    assert_eq!(
        fake.state().killed,
        vec![(7001, "token-7001".to_string())],
        "Antigravity (4242) is never killed"
    );
    assert!(!mgr.is_pending());
    assert!(!tmp.path().join(REOPEN_LOCK_FILENAME).exists());
}

#[test]
fn start_handles_immediate_helper_exit_by_checking_antigravity_liveness() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::with_main();
    let mgr = manager(&tmp, &fake);

    // 1. Helper exited immediately while Antigravity is still running -> error, no lock.
    fake.state().immediate_exit_next = true;
    let err = mgr.start().expect_err("must surface helper exit error");
    assert!(err.contains("exited immediately"), "{err}");
    assert!(!mgr.is_pending());
    assert!(!tmp.path().join(REOPEN_LOCK_FILENAME).exists());

    // 2. Helper exited immediately because Antigravity already exited -> Ok(()) without stuck lock.
    fake.state().live.remove(&4242);
    fake.state().immediate_exit_next = true;
    mgr.start()
        .expect("immediate helper exit after Antigravity quit is ok");
    assert!(!mgr.is_pending());
    assert!(!tmp.path().join(REOPEN_LOCK_FILENAME).exists());
}

#[test]
fn for_current_process_absolutizes_relative_config_path_without_verbatim_prefix() {
    let tmp = TempDir::new().unwrap();
    let mgr = ReopenManager::for_current_process(tmp.path(), PathBuf::from("rel-cfg.json"))
        .expect("for_current_process");
    assert!(mgr.config_path.is_absolute());
    let rendered = mgr.config_path.to_string_lossy();
    assert!(
        !rendered.starts_with(r"\\?\"),
        "config_path must not have verbatim prefix: {rendered}"
    );
    assert!(rendered.ends_with("rel-cfg.json"), "{rendered}");
}

#[test]
fn cancel_pending_reopen_in_dir_skips_missing_and_kills_only_matching_token() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::with_main();

    // Missing lockfile: zero platform queries or kills.
    cancel_pending_reopen_in_dir_with_platform(tmp.path(), &fake);
    assert!(fake.state().token_queries.is_empty());
    assert!(fake.state().killed.is_empty());

    // Live matching helper: kills verified helper and removes lockfile.
    let lock_path = tmp.path().join(REOPEN_LOCK_FILENAME);
    fake.state().live.insert(7001, "tok-7001".to_string());
    write_reopen_lock(
        &lock_path,
        &ReopenLockInfo {
            pid: 7001,
            start_token: "tok-7001".to_string(),
            antigravity_pid: 4242,
        },
    )
    .unwrap();
    cancel_pending_reopen_in_dir_with_platform(tmp.path(), &fake);
    assert_eq!(fake.state().killed, vec![(7001, "tok-7001".to_string())]);
    assert!(!lock_path.exists());

    // Recycled PID (token mismatch): never kills, still removes stale lockfile.
    fake.state().killed.clear();
    fake.state().live.insert(7002, "other-process".to_string());
    write_reopen_lock(
        &lock_path,
        &ReopenLockInfo {
            pid: 7002,
            start_token: "tok-7002".to_string(),
            antigravity_pid: 4242,
        },
    )
    .unwrap();
    cancel_pending_reopen_in_dir_with_platform(tmp.path(), &fake);
    assert!(fake.state().killed.is_empty());
    assert!(!lock_path.exists());
}

#[test]
fn start_surfaces_platform_errors_without_writing_a_lock() {
    let tmp = TempDir::new().unwrap();
    let fake = FakePlatform::default(); // no Antigravity main found
    let mgr = manager(&tmp, &fake);
    assert_eq!(mgr.start(), Err(REOPEN_UNSUPPORTED_MESSAGE.to_string()));
    assert!(fake.state().spawned.is_empty());
    assert!(!mgr.is_pending());
}

#[test]
fn release_reopen_lock_only_removes_the_callers_own_lock() {
    let tmp = TempDir::new().unwrap();
    let lock_path = tmp.path().join(REOPEN_LOCK_FILENAME);
    let info = ReopenLockInfo {
        pid: 7001,
        start_token: "t".to_string(),
        antigravity_pid: 4242,
    };
    write_reopen_lock(&lock_path, &info).unwrap();
    release_reopen_lock_if_owned(&lock_path, 7002);
    assert!(lock_path.exists(), "a newer helper's lock must survive");
    release_reopen_lock_if_owned(&lock_path, 7001);
    assert!(!lock_path.exists());
}

/// Exercises the helper's real wait against a dummy child process (never Antigravity).
#[tokio::test]
async fn wait_for_process_exit_returns_once_a_real_child_exits() {
    #[cfg(windows)]
    let mut child = std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn dummy child");
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn dummy child");
    let pid = child.id();

    #[cfg(windows)]
    let waiter = {
        let platform = default_platform();
        let initial_token = {
            let platform = Arc::clone(&platform);
            tokio::task::spawn_blocking(move || platform.process_start_token(pid))
                .await
                .expect("spawn_blocking")
                .expect("dummy child start token")
        };
        tokio::spawn(wait_for_process_exit(
            pid,
            Duration::from_millis(20),
            move |p| {
                let platform = Arc::clone(&platform);
                let expected = initial_token.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        platform.process_start_token(p).as_deref() == Some(expected.as_str())
                    })
                    .await
                    .unwrap_or(false)
                }
            },
        ))
    };
    #[cfg(not(windows))]
    let waiter = {
        let initial_identity =
            tokio::task::spawn_blocking(move || crate::process::snapshot_watched_process(pid))
                .await
                .expect("spawn_blocking")
                .expect("dummy child identity");
        tokio::spawn(wait_for_process_exit(
            pid,
            Duration::from_millis(20),
            move |_| {
                let expected = initial_identity.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        crate::process::is_watched_process_alive(&expected)
                    })
                    .await
                    .unwrap_or(false)
                }
            },
        ))
    };

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiter.is_finished(),
        "must keep waiting while the child runs"
    );

    let started = Instant::now();
    child.kill().expect("kill dummy child");
    child.wait().expect("reap dummy child");
    tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("waiter returns after the child exits")
        .expect("waiter task");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn wait_for_process_exit_stops_when_pid_is_recycled_with_new_token() {
    let polls = Arc::new(Mutex::new(0usize));
    let polls_ref = Arc::clone(&polls);
    tokio::time::timeout(
        Duration::from_secs(2),
        wait_for_process_exit(4242, Duration::from_millis(5), move |_| {
            let mut count = polls_ref.lock().unwrap();
            *count += 1;
            let token = if *count < 3 { "orig" } else { "recycled" };
            async move { token == "orig" }
        }),
    )
    .await
    .expect("must exit as soon as start token changes");
    assert_eq!(*polls.lock().unwrap(), 3);
}

#[cfg(windows)]
#[test]
fn windows_kill_process_terminates_only_when_start_token_matches() {
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut child = KillOnDrop(
        std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn dummy child"),
    );
    let pid = child.0.id();
    let platform = default_platform();
    let token = platform
        .process_start_token(pid)
        .expect("dummy child start token");

    // Wrong start token must leave the child running.
    platform.kill_process(pid, "000000000000000000");
    assert!(
        child.0.try_wait().expect("try_wait").is_none(),
        "mismatched start token must not terminate process"
    );

    // Matching start token terminates the dummy child cleanly.
    platform.kill_process(pid, &token);
    let status = child.0.wait().expect("wait terminated child");
    assert!(!status.success() || status.code().is_some());
}

#[cfg(windows)]
#[test]
fn windows_run_powershell_round_trips_non_ascii_paths_through_convert_to_json() {
    let non_ascii_exe = r"C:\Users\O'Brien\Jöhn\测试\Antigravity.exe";
    let script = r#"$ErrorActionPreference = 'Stop'
@(
  [pscustomobject]@{ ProcessId = 200; ParentProcessId = 100; Name = 'Antigravity.exe'; ExecutablePath = $env:AGY_COMPANION_TEST_EXE; CommandLine = ('"' + $env:AGY_COMPANION_TEST_EXE + '"') },
  [pscustomobject]@{ ProcessId = 400; ParentProcessId = 200; Name = 'agy-companion.exe'; ExecutablePath = 'C:\bin\agy-companion.exe'; CommandLine = 'serve' }
) | ConvertTo-Json -Compress"#;

    let raw = windows::run_powershell(
        script,
        &[(
            "AGY_COMPANION_TEST_EXE",
            std::ffi::OsStr::new(non_ascii_exe),
        )],
    )
    .expect("run_powershell");
    let rows: Vec<ProcessRow> = serde_json::from_str(&raw).expect("parse process rows json");
    assert_eq!(
        find_antigravity_main_in(&rows, 400),
        Some(AntigravityMain {
            pid: 200,
            exe: PathBuf::from(non_ascii_exe),
        })
    );
}
