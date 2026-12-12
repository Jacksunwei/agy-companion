use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpListener;

#[cfg(unix)]
use crate::common::{
    CapturedChild, loopback_http_client, spawn_serve_and_wait_healthy, spawn_with_captured_files,
};
use crate::common::{
    ChildGuard, DetachedPidFileGuard, config_with_port, free_loopback_port, isolated_cli_command,
    run_with_captured_files,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hook_env_cold_starts_detached_daemon_and_fails_open_when_plugin_missing_or_port_occupied()
{
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    // 1. Missing plugin -> fail-open 0 stdout, exit 0
    let empty_plugins = temp.path().join("empty-plugins");
    fs::create_dir_all(&empty_plugins).expect("mkdir");
    let mut missing_cmd = isolated_cli_command(&home);
    missing_cmd
        .args([
            "hook-env",
            "--ensure-running",
            "--print-port",
            "--plugins-dir",
        ])
        .arg(&empty_plugins);
    let missing_out = tokio::task::spawn_blocking(move || missing_cmd.output())
        .await
        .expect("join missing hook-env")
        .expect("run hook-env missing plugin");
    assert_eq!(missing_out.status.code(), Some(0));
    assert!(missing_out.stdout.is_empty());

    // 2. Cold-start detached proxy daemon + warm hit reuses same PID
    let plugins_dir = temp.path().join("plugins");
    let plugin_root = plugins_dir.join("agy-companion");
    fs::create_dir_all(&plugin_root).expect("mkdir plugin");
    fs::write(
        plugin_root.join("plugin.json"),
        r#"{"name":"agy-companion"}"#,
    )
    .expect("plugin.json");

    let port = free_loopback_port();
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("runtime").join("usage");
    let mut cfg = config_with_port(port);
    cfg.usage_dir = Some(usage_dir);
    cfg.save_secure(&cfg_path).expect("save config");

    let pid_path = temp.path().join("runtime").join("proxy.pid");
    let log_path = temp.path().join("runtime").join("proxy.log");
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());

    let mut cold_cmd = isolated_cli_command(&home);
    cold_cmd
        .args([
            "hook-env",
            "--ensure-running",
            "--print-port",
            "--port",
            &port.to_string(),
            "--config",
        ])
        .arg(&cfg_path)
        .arg("--plugins-dir")
        .arg(&plugins_dir);
    let capture_dir = temp.path().to_path_buf();
    let cold = tokio::task::spawn_blocking(move || {
        run_with_captured_files(&mut cold_cmd, &capture_dir, "hook-env-cold")
    })
    .await
    .expect("join cold hook-env")
    .expect("run cold hook-env");
    assert_eq!(cold.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(cold.stdout).expect("utf8"),
        format!("{port}\n"),
        "stderr={}",
        String::from_utf8_lossy(&cold.stderr)
    );

    let pid_info = companion_cli::daemon::read_proxy_pid(&pid_path)
        .expect("read pid")
        .expect("pid file present");
    assert_eq!(pid_info.port, port);
    assert!(log_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&pid_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&log_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Warm re-run prints same port and keeps the exact same daemon PID
    let mut warm_cmd = isolated_cli_command(&home);
    warm_cmd
        .args([
            "hook-env",
            "--ensure-running",
            "--print-port",
            "--port",
            &port.to_string(),
            "--config",
        ])
        .arg(&cfg_path)
        .arg("--plugins-dir")
        .arg(&plugins_dir);
    let warm = tokio::task::spawn_blocking(move || warm_cmd.output())
        .await
        .expect("join warm hook-env")
        .expect("run warm hook-env");
    assert_eq!(warm.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(warm.stdout).expect("utf8"),
        format!("{port}\n")
    );
    let pid_info_after = companion_cli::daemon::read_proxy_pid(&pid_path)
        .expect("read pid")
        .expect("pid still present");
    assert_eq!(pid_info_after.pid, pid_info.pid);

    // 3. Non-companion occupant on another port -> fail-open 0 stdout, exit 0
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let foreign_port = listener.local_addr().expect("addr").port();
    let foreign_handle = tokio::spawn(async move {
        let router = Router::new().route(
            "/health",
            get(|| async { axum::http::StatusCode::NOT_FOUND }),
        );
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    let mut occupied_cmd = isolated_cli_command(&home);
    occupied_cmd
        .args([
            "hook-env",
            "--ensure-running",
            "--print-port",
            "--port",
            &foreign_port.to_string(),
            "--config",
        ])
        .arg(&cfg_path)
        .arg("--plugins-dir")
        .arg(&plugins_dir);
    let occupied = tokio::task::spawn_blocking(move || occupied_cmd.output())
        .await
        .expect("join occupied hook-env")
        .expect("run occupied hook-env");
    foreign_handle.abort();
    assert_eq!(occupied.status.code(), Some(0));
    assert!(occupied.stdout.is_empty());
}

#[test]
fn integration_cli_lifecycle_handles_shells_symlinks_and_corrupted_markers() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    // 1. Zsh enable -> status -> disable
    let en = isolated_cli_command(&home)
        .args(["integration", "enable", "--shell", "zsh", "--json"])
        .output()
        .expect("enable zsh");
    assert_eq!(en.status.code(), Some(0));
    let en_json: Value = serde_json::from_slice(&en.stdout).expect("json");
    if cfg!(windows) {
        assert_eq!(en_json["state"], "unsupported");
        return;
    }
    assert_eq!(en_json["state"], "enabled");
    assert_eq!(en_json["enabled"], true);
    assert!(en_json.get("supported").is_none());
    assert!(en_json.get("manual_required").is_none());
    assert!(home.join(".zlogin").is_file());
    let env_sh = home.join("xdg-data/agy-companion/env.sh");
    assert!(env_sh.is_file());

    let st = isolated_cli_command(&home)
        .args(["integration", "status", "--shell", "zsh", "--json"])
        .output()
        .expect("status zsh");
    assert_eq!(st.status.code(), Some(0));
    let st_json: Value = serde_json::from_slice(&st.stdout).expect("json");
    assert_eq!(st_json["state"], "enabled");
    assert_eq!(st_json["enabled"], true);

    let dis = isolated_cli_command(&home)
        .args(["integration", "disable", "--shell", "zsh", "--json"])
        .output()
        .expect("disable zsh");
    assert_eq!(dis.status.code(), Some(0));
    let dis_json: Value = serde_json::from_slice(&dis.stdout).expect("json");
    assert_eq!(dis_json["state"], "disabled");
    assert_eq!(dis_json["enabled"], false);
    assert!(!home.join(".zlogin").exists());
    assert!(!env_sh.exists());

    // 2. Bash & Fish targets
    let bash_en = isolated_cli_command(&home)
        .args(["integration", "enable", "--shell", "bash", "--json"])
        .output()
        .expect("enable bash");
    assert_eq!(bash_en.status.code(), Some(0));
    let bash_json: Value = serde_json::from_slice(&bash_en.stdout).expect("json");
    assert_eq!(
        bash_json["rc_path"],
        home.join(".profile").to_str().unwrap()
    );

    let fish_en = isolated_cli_command(&home)
        .args(["integration", "enable", "--shell", "fish", "--json"])
        .output()
        .expect("enable fish");
    assert_eq!(fish_en.status.code(), Some(0));
    let fish_json: Value = serde_json::from_slice(&fish_en.stdout).expect("json");
    assert_eq!(
        fish_json["rc_path"],
        home.join("xdg-config/fish/conf.d/agy-companion.fish")
            .to_str()
            .unwrap()
    );

    // 3. Symlinked RC without vs with --follow-rc-symlink
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = temp.path().join("managed-zlogin");
        fs::write(&target, "# stow\n").expect("write target");
        let sym = home.join(".zlogin");
        symlink(&target, &sym).expect("symlink");

        let manual = isolated_cli_command(&home)
            .args(["integration", "enable", "--shell", "zsh", "--json"])
            .output()
            .expect("enable symlink");
        assert_eq!(manual.status.code(), Some(0));
        let m_json: Value = serde_json::from_slice(&manual.stdout).expect("json");
        assert_eq!(m_json["state"], "manual_required");
        assert_eq!(m_json["enabled"], false);
        assert_eq!(fs::read_to_string(&target).unwrap(), "# stow\n");

        let follow = isolated_cli_command(&home)
            .args([
                "integration",
                "enable",
                "--shell",
                "zsh",
                "--follow-rc-symlink",
                "--json",
            ])
            .output()
            .expect("enable follow");
        assert_eq!(follow.status.code(), Some(0));
        let f_json: Value = serde_json::from_slice(&follow.stdout).expect("json");
        assert_eq!(f_json["state"], "enabled");
        assert_eq!(f_json["enabled"], true);
        assert!(
            fs::read_to_string(&target)
                .unwrap()
                .contains(companion_core::HOOK_BEGIN_MARKER)
        );
    }

    // 4. Unbalanced marker fails closed with exit 1, 0 stdout, line number on stderr
    let broken_rc = temp.path().join("broken.rc");
    fs::write(
        &broken_rc,
        format!("line1\n{}\nline3\n", companion_core::HOOK_BEGIN_MARKER),
    )
    .expect("write broken");
    let broken = isolated_cli_command(&home)
        .args(["integration", "enable", "--rc-file"])
        .arg(&broken_rc)
        .output()
        .expect("run broken");
    assert_eq!(broken.status.code(), Some(1));
    assert!(broken.stdout.is_empty());
    let stderr_str = String::from_utf8_lossy(&broken.stderr);
    assert!(stderr_str.contains("line 2"), "stderr={stderr_str}");

    // 5. Path traversal fails with exit 1, 0 stdout
    let trav = isolated_cli_command(&home)
        .args(["integration", "enable", "--rc-file", "/tmp/../escape"])
        .output()
        .expect("run traversal");
    assert_eq!(trav.status.code(), Some(1));
    assert!(trav.stdout.is_empty());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launch_subcommand_spawns_detached_daemon_and_sets_restore_env_preserving_real_keys() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    // 1. --print-env with real GEMINI_API_KEY + GOOGLE_API_KEY + custom restore prefix/vars
    let mut print_cmd = isolated_cli_command(&home);
    print_cmd
        .args([
            "launch",
            "--port",
            "4321",
            "--print-env",
            "--app",
            "/opt/agy",
        ])
        .env("GEMINI_API_KEY", "real-user-gemini-key")
        .env("GOOGLE_API_KEY", "real-user-google-key")
        .env("JETSKI_MCP_ENV_RESTORE_PREFIX", "MY_")
        .env("JETSKI_MCP_ENV_RESTORE_VARS", "EXISTING");
    let print_out = tokio::task::spawn_blocking(move || print_cmd.output())
        .await
        .expect("join launch --print-env")
        .expect("launch --print-env");
    assert_eq!(print_out.status.code(), Some(0));
    let printed = String::from_utf8(print_out.stdout).expect("utf8");
    assert!(printed.contains("JETSKI_MCP_ENV_RESTORE_PREFIX=\"MY_\""));
    assert!(printed.contains(
        "JETSKI_MCP_ENV_RESTORE_VARS=\"EXISTING,CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL\""
    ));
    assert!(!printed.contains("GEMINI_API_KEY"));
    assert!(!printed.contains("real-user-gemini-key"));
    assert!(!printed.contains("real-user-google-key"));

    // 2. Live launch with dummy app dumping env to file in TempDir
    let port = free_loopback_port();
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("runtime").join("usage");
    let mut cfg = config_with_port(port);
    cfg.usage_dir = Some(usage_dir);
    cfg.save_secure(&cfg_path).expect("save config");
    let pid_path = temp.path().join("runtime").join("proxy.pid");
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());

    let env_dump = temp.path().join("app-env.txt");
    let env_dump_tmp = temp.path().join("app-env.txt.tmp");
    let app_script = temp.path().join("fake-antigravity.sh");
    fs::write(
        &app_script,
        format!(
            "#!/bin/sh\nenv > '{}' && mv '{}' '{}'\n",
            env_dump_tmp.display(),
            env_dump_tmp.display(),
            env_dump.display()
        ),
    )
    .expect("write script");
    fs::set_permissions(&app_script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut launch_cmd = isolated_cli_command(&home);
    launch_cmd
        .args(["launch", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--app")
        .arg(&app_script)
        .env("GOOGLE_API_KEY", "keep-google-secret");
    let launched = tokio::task::spawn_blocking(move || launch_cmd.output())
        .await
        .expect("join launch")
        .expect("run launch");
    assert_eq!(
        launched.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&launched.stderr)
    );
    assert!(pid_path.is_file());

    // Wait briefly for the spawned script to finish writing app-env.txt
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !env_dump.is_file() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let dumped = fs::read_to_string(&env_dump).expect("read dumped env");
    assert!(dumped.contains(&format!("CLOUD_CODE_URL=http://127.0.0.1:{port}")));
    assert!(dumped.contains(&format!("GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:{port}")));
    assert!(dumped.contains("GEMINI_API_KEY=agy-companion-local"));
    assert!(dumped.contains("GOOGLE_API_KEY=keep-google-secret"));
    assert!(dumped.contains("JETSKI_MCP_ENV_RESTORE_PREFIX=AGY_COMPANION_ORIG_"));
    assert!(dumped.contains(
        "JETSKI_MCP_ENV_RESTORE_VARS=CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL,GEMINI_API_KEY"
    ));
}

#[cfg(target_os = "linux")]
fn count_live_serve_children_for_config(cfg_path: &std::path::Path) -> usize {
    let Some(cfg_str) = cfg_path.to_str() else {
        return 0;
    };
    let self_pid = std::process::id();
    let Ok(entries) = fs::read_dir("/proc") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(rparen) = stat.rfind(')')
        {
            let state = stat[rparen + 1..].trim_start().chars().next();
            if matches!(state, Some('Z' | 'X' | 'x')) {
                continue;
            }
        }
        let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let parts: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if parts.first().is_some_and(|b| b.contains("agy-companion"))
            && parts.get(1).is_some_and(|sub| sub == "serve")
            && parts
                .windows(2)
                .any(|w| w[0] == "--config" && w[1] == cfg_str)
        {
            count += 1;
        }
    }
    count
}

#[cfg(all(unix, not(target_os = "linux")))]
fn count_live_serve_children_for_config(cfg_path: &std::path::Path) -> usize {
    let Some(cfg_str) = cfg_path.to_str() else {
        return 0;
    };
    let self_pid = std::process::id();
    let ps_args = ["-ww", "-axo", "pid=,state=,args="];
    let output = match std::process::Command::new("/bin/ps").args(ps_args).output() {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            match std::process::Command::new("ps").args(ps_args).output() {
                Ok(out) => out,
                Err(_) => return 0,
            }
        }
        Err(_) => return 0,
    };
    if !output.status.success() {
        return 0;
    }
    let needle = format!("--config {cfg_str}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut count = 0usize;
    for line in stdout.lines() {
        let trimmed = line.trim_start();
        let Some((pid_str, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let rest = rest.trim_start();
        let Some((state, args)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        if state.starts_with('Z') || state.starts_with('X') {
            continue;
        }
        let args = args.trim_start();
        let has_config = args.ends_with(&needle) || args.contains(&format!("{needle} "));
        if args.contains("agy-companion")
            && args.split_ascii_whitespace().any(|t| t == "serve")
            && has_config
        {
            count += 1;
        }
    }
    count
}

#[cfg(unix)]
async fn wait_for_at_most_one_serve_child(cfg_path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cfg_clone = cfg_path.to_path_buf();
        let count =
            tokio::task::spawn_blocking(move || count_live_serve_children_for_config(&cfg_clone))
                .await
                .expect("join serve child poll");
        if count <= 1 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected bind-race serve losers for {} to exit within 5s, still found {count}",
            cfg_path.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_cold_start_hook_env_leaves_no_zombie_standby_after_uninstall_purge() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    let plugin_root = plugins_dir.join("agy-companion");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&plugin_root).expect("mkdir plugin");
    fs::write(
        plugin_root.join("plugin.json"),
        r#"{"name":"agy-companion","version":"0.1.0"}"#,
    )
    .expect("write plugin.json");

    let port = free_loopback_port();
    let cfg_path = xdg_config.join("agy-companion").join("config.json");
    let cfg = config_with_port(port);
    cfg.save_secure(&cfg_path).expect("save config");

    let data_dir = xdg_data.join("agy-companion");
    let pid_path = data_dir.join(companion_cli::daemon::PROXY_PID_FILENAME);
    let log_path = data_dir.join(companion_cli::daemon::PROXY_LOG_FILENAME);
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());

    // Launch 3 concurrent cold-start hook-env calls simultaneously, capturing to files
    // so Windows pipe handles inherited by the detached daemon cannot block wait().
    let mut children: Vec<CapturedChild> = Vec::with_capacity(3);
    for idx in 0..3 {
        let mut cmd = isolated_cli_command(&home);
        cmd.env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home)
            .args([
                "hook-env",
                "--ensure-running",
                "--print-port",
                "--plugins-dir",
                plugins_dir.to_str().unwrap(),
            ]);
        let child = spawn_with_captured_files(&mut cmd, temp.path(), &format!("hook-env-{idx}"))
            .expect("spawn hook-env");
        children.push(child);
    }

    for (idx, guard) in children.into_iter().enumerate() {
        let out = tokio::task::spawn_blocking(move || guard.wait_with_output())
            .await
            .expect("join hook-env wait")
            .expect("wait hook-env");
        assert_eq!(
            out.status.code(),
            Some(0),
            "hook-env #{idx} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).expect("utf8"),
            format!("{port}\n"),
            "hook-env #{idx} must print validated listen port"
        );
    }

    // Wait for bind-race losers to exit cleanly on AddrInUse before uninstall --purge.
    wait_for_at_most_one_serve_child(&cfg_path).await;

    let mut uninst_cmd = isolated_cli_command(&home);
    uninst_cmd
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--purge",
            "--json",
        ]);
    let uninst = tokio::task::spawn_blocking(move || uninst_cmd.output())
        .await
        .expect("join uninstall --purge")
        .expect("run uninstall --purge");
    assert_eq!(
        uninst.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&uninst.stderr)
    );
    let rep: Value = serde_json::from_slice(&uninst.stdout).expect("parse uninstall JSON");
    assert_eq!(rep["ok"], true);
    assert_eq!(rep["proxy_stopped"], true);

    // Observe across > ADOPT_RUNNING_POLL_INTERVAL (500ms) in 20ms ticks so any
    // wrongly parked standby fails fast if it rebinds or recreates pid/log files.
    let observe_deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < observe_deadline {
        assert!(
            std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err(),
            "port {port} must not accept connections after uninstall --purge"
        );
        assert!(
            !pid_path.exists(),
            "proxy.pid must NOT resurrect in purged data dir"
        );
        assert!(
            !log_path.exists(),
            "proxy.log must NOT resurrect in purged data dir"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(
        companion_cli::launch::probe_running_companion_proxy_with_timeout(
            port,
            Duration::from_millis(50),
        )
        .await
        .is_none(),
        "GET /health must fail (connection refused) after uninstall --purge"
    );
}

#[cfg(unix)]
#[test]
fn cli_integration_enable_disable_persist_launcher_auto_start_and_validate_config_flag() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_data = temp.path().join("xdg_data");
    fs::create_dir_all(&home).expect("mkdir home");
    let cfg_path = temp.path().join("custom/config.json");

    // 1. Invalid --config traversal fails closed on enable, disable, and status without mutating RC.
    for subcmd in ["enable", "disable", "status"] {
        let out = isolated_cli_command(&home)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home)
            .env("SHELL", "/bin/zsh")
            .args([
                "integration",
                subcmd,
                "--config",
                "/tmp/../escape.json",
                "--json",
            ])
            .output()
            .expect("run invalid --config");
        assert_ne!(
            out.status.code(),
            Some(0),
            "integration {subcmd} must reject traversal --config"
        );
    }
    assert!(!home.join(".zlogin").exists());

    // 2. Symlinked --config fails closed before mutating RC.
    let target_cfg = temp.path().join("target_cfg.json");
    let sym_cfg = temp.path().join("sym_cfg.json");
    fs::write(&target_cfg, "{}").expect("write target");
    symlink(&target_cfg, &sym_cfg).expect("symlink cfg");
    let sym_out = isolated_cli_command(&home)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "integration",
            "enable",
            "--config",
            sym_cfg.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run symlink --config");
    assert_ne!(sym_out.status.code(), Some(0));
    assert!(!home.join(".zlogin").exists());

    // 3. `integration enable --config` persists launcher_auto_start = true.
    let en_out = isolated_cli_command(&home)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "integration",
            "enable",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run integration enable");
    assert_eq!(
        en_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&en_out.stderr)
    );
    assert!(home.join(".zlogin").is_file());
    assert_eq!(
        companion_core::Config::load_or_default(&cfg_path)
            .unwrap()
            .launcher_auto_start,
        Some(true)
    );

    // 4. `integration disable --config` persists launcher_auto_start = false.
    let dis_out = isolated_cli_command(&home)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "integration",
            "disable",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run integration disable");
    assert_eq!(
        dis_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&dis_out.stderr)
    );
    assert_eq!(
        companion_core::Config::load_or_default(&cfg_path)
            .unwrap()
            .launcher_auto_start,
        Some(false)
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_serve_auto_enable_launcher_runs_once_and_standalone_serve_never_mutates_rc() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_data = temp.path().join("xdg_data");
    fs::create_dir_all(&home).expect("mkdir home");
    let cfg_path = temp.path().join("config.json");
    let mut cfg = config_with_port(free_loopback_port());
    cfg.usage_dir = Some(xdg_data.join("agy-companion").join("usage"));
    cfg.save_secure(&cfg_path).expect("save config");

    let client = loopback_http_client();

    // 1. Standalone `serve` (WITHOUT --auto-enable-launcher) NEVER mutates RC or launcher_auto_start.
    {
        let (_guard, _port, _resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(&home);
            cmd.env("XDG_DATA_HOME", &xdg_data)
                .env("ZDOTDIR", &home)
                .env("SHELL", "/bin/zsh")
                .args([
                    "serve",
                    "--port",
                    &port.to_string(),
                    "--config",
                    cfg_path.to_str().unwrap(),
                ]);
            cmd
        })
        .await;
        assert!(
            !home.join(".zlogin").exists(),
            "standalone serve must NEVER create .zlogin"
        );
        assert_eq!(
            companion_core::Config::load_or_default(&cfg_path)
                .unwrap()
                .launcher_auto_start,
            None,
            "standalone serve must leave launcher_auto_start as None"
        );
    }

    // 2. `serve --auto-enable-launcher` on None creates .zlogin + env.sh and persists Some(true).
    {
        let (_guard, _port, _resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(&home);
            cmd.env("XDG_DATA_HOME", &xdg_data)
                .env("ZDOTDIR", &home)
                .env("SHELL", "/bin/zsh")
                .args([
                    "serve",
                    "--port",
                    &port.to_string(),
                    "--config",
                    cfg_path.to_str().unwrap(),
                    "--auto-enable-launcher",
                ]);
            cmd
        })
        .await;
        assert!(
            home.join(".zlogin").is_file(),
            "serve --auto-enable-launcher must create .zlogin on first run"
        );
        assert!(
            xdg_data.join("agy-companion/env.sh").is_file(),
            "serve --auto-enable-launcher must create env.sh on first run"
        );
        assert_eq!(
            companion_core::Config::load_or_default(&cfg_path)
                .unwrap()
                .launcher_auto_start,
            Some(true)
        );
    }

    // 3. After `integration disable` sets Some(false), `serve --auto-enable-launcher` does NOT re-enable!
    let mut dis_cmd = isolated_cli_command(&home);
    dis_cmd
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "integration",
            "disable",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ]);
    let dis_out = tokio::task::spawn_blocking(move || dis_cmd.output())
        .await
        .expect("join integration disable")
        .expect("run integration disable");
    assert_eq!(dis_out.status.code(), Some(0));
    assert!(!home.join(".zlogin").exists());
    assert_eq!(
        companion_core::Config::load_or_default(&cfg_path)
            .unwrap()
            .launcher_auto_start,
        Some(false)
    );

    {
        let (_guard, _port, _resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(&home);
            cmd.env("XDG_DATA_HOME", &xdg_data)
                .env("ZDOTDIR", &home)
                .env("SHELL", "/bin/zsh")
                .args([
                    "serve",
                    "--port",
                    &port.to_string(),
                    "--config",
                    cfg_path.to_str().unwrap(),
                    "--auto-enable-launcher",
                ]);
            cmd
        })
        .await;
        assert!(
            !home.join(".zlogin").exists(),
            "serve --auto-enable-launcher must NOT re-enable after explicit opt-out"
        );
        assert_eq!(
            companion_core::Config::load_or_default(&cfg_path)
                .unwrap()
                .launcher_auto_start,
            Some(false)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launch_after_exit_waits_for_dummy_pid_releases_owned_lock_and_launches_fake_app_with_clean_env()
 {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    let port = free_loopback_port();
    let cfg_path = temp.path().join("config.json");
    let runtime_dir = temp.path().join("runtime");
    let mut cfg = config_with_port(port);
    cfg.usage_dir = Some(runtime_dir.join("usage"));
    cfg.save_secure(&cfg_path).expect("save config");

    let pid_path = runtime_dir.join(companion_cli::daemon::PROXY_PID_FILENAME);
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());
    let lock_path = runtime_dir.join(companion_cli::reopen::REOPEN_LOCK_FILENAME);

    let marker_tmp = temp.path().join("reopen-marker.txt.tmp");
    let marker_path = temp.path().join("reopen-marker.txt");

    #[cfg(windows)]
    let fake_app = {
        let script = temp.path().join("fake-antigravity.cmd");
        let body = format!(
            "@echo off\r\n(\r\n  echo CLOUD_CODE_URL=%CLOUD_CODE_URL%\r\n  echo GOOGLE_GEMINI_BASE_URL=%GOOGLE_GEMINI_BASE_URL%\r\n  echo AGY_COMPANION_PARENT_HYBRID_ACTIVE=%AGY_COMPANION_PARENT_HYBRID_ACTIVE%\r\n  echo ANTIGRAVITY_SIDECAR_WEB_PORT=%ANTIGRAVITY_SIDECAR_WEB_PORT%\r\n  echo ANTIGRAVITY_SIDECAR_UI_TOKEN=%ANTIGRAVITY_SIDECAR_UI_TOKEN%\r\n) > \"{}\"\r\nmove /Y \"{}\" \"{}\" >nul\r\n",
            marker_tmp.display(),
            marker_tmp.display(),
            marker_path.display()
        );
        fs::write(&script, body).expect("write fake .cmd app");
        script
    };
    #[cfg(unix)]
    let fake_app = {
        use std::os::unix::fs::PermissionsExt;
        let script = temp.path().join("fake-antigravity.sh");
        let body = format!(
            "#!/bin/sh\n{{\n  printf 'CLOUD_CODE_URL=%s\\n' \"${{CLOUD_CODE_URL:-}}\"\n  printf 'GOOGLE_GEMINI_BASE_URL=%s\\n' \"${{GOOGLE_GEMINI_BASE_URL:-}}\"\n  printf 'AGY_COMPANION_PARENT_HYBRID_ACTIVE=%s\\n' \"${{AGY_COMPANION_PARENT_HYBRID_ACTIVE:-}}\"\n  printf 'ANTIGRAVITY_SIDECAR_WEB_PORT=%s\\n' \"${{ANTIGRAVITY_SIDECAR_WEB_PORT:-}}\"\n  printf 'ANTIGRAVITY_SIDECAR_UI_TOKEN=%s\\n' \"${{ANTIGRAVITY_SIDECAR_UI_TOKEN:-}}\"\n}} > '{}' && mv '{}' '{}'\n",
            marker_tmp.display(),
            marker_tmp.display(),
            marker_path.display()
        );
        fs::write(&script, body).expect("write fake .sh app");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod fake app");
        script
    };

    // Host safety: NEVER touch or query the real Antigravity process; watch a sacrificial dummy child.
    #[cfg(windows)]
    let dummy_child = Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy ping child");
    #[cfg(unix)]
    let dummy_child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy sleep child");
    let dummy_guard = ChildGuard::new(dummy_child);
    let dummy_pid = dummy_guard.id();

    let launch_stdout_path = temp.path().join("launch-after-exit.stdout");
    let launch_stderr_path = temp.path().join("launch-after-exit.stderr");
    let launch_stdout_file = fs::File::create(&launch_stdout_path).expect("create launch stdout");
    let launch_stderr_file = fs::File::create(&launch_stderr_path).expect("create launch stderr");

    let mut launch_cmd = isolated_cli_command(&home);
    launch_cmd
        .args(["launch", "--after-exit", &dummy_pid.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--app")
        .arg(&fake_app)
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", "55555")
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", "test-sidecar-secret")
        .stdin(Stdio::null())
        .stdout(Stdio::from(launch_stdout_file))
        .stderr(Stdio::from(launch_stderr_file));
    #[cfg(windows)]
    launch_cmd.env("RUST_LOG", "companion_cli::reopen=debug");
    let mut launch_guard = ChildGuard::new(launch_cmd.spawn().expect("spawn launch --after-exit"));
    let launch_pid = launch_guard.id();

    let lock_payload = serde_json::json!({
        "pid": launch_pid,
        "start_token": "test-helper-token",
        "antigravity_pid": dummy_pid,
    });
    companion_core::write_atomic_secure(&lock_path, format!("{lock_payload}\n").as_bytes())
        .expect("write pre-populated reopen.lock");

    // While the dummy child is alive, launch --after-exit must keep waiting and not spawn fake_app.
    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let stderr = fs::read_to_string(&launch_stderr_path).unwrap_or_default();
            if stderr.contains("attached to watched process") {
                break;
            }
            assert!(
                launch_guard.try_wait().expect("poll helper").is_none()
                    && Instant::now() < deadline,
                "helper did not attach to dummy process: {stderr}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    #[cfg(not(windows))]
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !marker_path.exists(),
        "fake app marker must not exist while watched dummy PID {dummy_pid} is alive"
    );
    assert!(
        launch_guard.try_wait().expect("try_wait launch").is_none(),
        "launch --after-exit must still be waiting while dummy PID {dummy_pid} is alive"
    );
    assert!(
        lock_path.is_file(),
        "owned reopen.lock must remain present while waiting"
    );

    // Kill and reap the sacrificial dummy child; launch --after-exit should settle, release reopen.lock, and launch.
    let _dummy_status = dummy_guard.kill_and_wait().expect("kill dummy child");

    let exit_deadline = Instant::now() + Duration::from_secs(45);
    let exit_status = loop {
        if let Some(status) = launch_guard.try_wait().expect("poll launch --after-exit") {
            break status;
        }
        assert!(
            Instant::now() < exit_deadline,
            "timed out waiting for launch --after-exit to exit; stdout={}, stderr={}",
            fs::read_to_string(&launch_stdout_path).unwrap_or_default(),
            fs::read_to_string(&launch_stderr_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let _ = launch_guard.wait();

    let launch_stdout = fs::read_to_string(&launch_stdout_path).unwrap_or_default();
    let launch_stderr = fs::read_to_string(&launch_stderr_path).unwrap_or_default();
    assert_eq!(
        exit_status.code(),
        Some(0),
        "launch --after-exit failed: stdout={launch_stdout:?}, stderr={launch_stderr:?}"
    );
    assert!(
        !lock_path.exists(),
        "launch --after-exit must release owned reopen.lock before launching"
    );
    assert!(
        pid_path.is_file(),
        "isolated serve daemon must write proxy.pid"
    );

    let marker_deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < marker_deadline && !marker_path.is_file() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let marker_contents = fs::read_to_string(&marker_path).expect("read fake app marker file");
    let marker_lines: Vec<&str> = marker_contents.lines().map(str::trim).collect();
    assert!(
        marker_lines.contains(&format!("CLOUD_CODE_URL=http://127.0.0.1:{port}").as_str()),
        "missing CLOUD_CODE_URL in marker: {marker_contents:?}"
    );
    assert!(
        marker_lines.contains(&format!("GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:{port}").as_str()),
        "missing GOOGLE_GEMINI_BASE_URL in marker: {marker_contents:?}"
    );
    assert!(
        marker_lines.contains(&"AGY_COMPANION_PARENT_HYBRID_ACTIVE=1"),
        "missing AGY_COMPANION_PARENT_HYBRID_ACTIVE=1 in marker: {marker_contents:?}"
    );
    assert!(
        marker_lines.contains(&"ANTIGRAVITY_SIDECAR_WEB_PORT="),
        "ANTIGRAVITY_SIDECAR_WEB_PORT must be scrubbed/empty: {marker_contents:?}"
    );
    assert!(
        marker_lines.contains(&"ANTIGRAVITY_SIDECAR_UI_TOKEN="),
        "ANTIGRAVITY_SIDECAR_UI_TOKEN must be scrubbed/empty: {marker_contents:?}"
    );
    assert!(
        !marker_contents.contains("test-sidecar-secret"),
        "sidecar secret leaked into fake app env: {marker_contents:?}"
    );
}
