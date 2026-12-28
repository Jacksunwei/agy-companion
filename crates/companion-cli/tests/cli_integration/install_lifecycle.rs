use std::fs;
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
use companion_core::AuthStore;
use serde_json::Value;
use tempfile::TempDir;

#[cfg(unix)]
use crate::common::{DetachedPidFileGuard, loopback_http_client, run_with_captured_files};
use crate::common::{config_with_port, free_loopback_port, isolated_cli_command};

#[cfg(unix)]
#[test]
fn install_and_uninstall_full_isolated_lifecycle_respects_symlink_guard_dry_run_and_purge() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

    // Pre-write an isolated config with an ephemeral free port so we never touch default 24141.
    let cfg_path = xdg_config.join("agy-companion").join("config.json");
    let usage_dir = xdg_data.join("agy-companion").join("usage");
    fs::create_dir_all(&usage_dir).expect("mkdir usage");
    fs::write(usage_dir.join("usage.db"), b"SQLite format 3\0").expect("write usage db");
    fs::write(usage_dir.join("usage.db-wal"), b"wal-canary").expect("write usage wal");
    fs::write(usage_dir.join("2026-11.jsonl"), "{}\n").expect("write legacy usage jsonl");
    let cfg = config_with_port(free_loopback_port());
    cfg.save_secure(&cfg_path).expect("save config");
    let auth_store = companion_core::FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    companion_core::AuthStore::save_gemini(
        &auth_store,
        &companion_core::GeminiCredentials::new(
            companion_core::ApiKey::parse_strict("AIzaSyLifecycleKey0001").unwrap(),
        ),
    )
    .expect("save gemini auth");
    let auth_dir = auth_store.auth_dir().unwrap().to_path_buf();
    let auth_file = auth_store.gemini_path();

    // Protect user's ~/.gemini/config/config.json — must NEVER be modified even with --purge.
    let agy_cfg = home.join(".gemini").join("config").join("config.json");
    fs::create_dir_all(agy_cfg.parent().unwrap()).expect("mkdir agy cfg");
    fs::write(&agy_cfg, "{\"keep\":true}\n").expect("write agy cfg");

    // 1. Dev-symlink guard blocks install without --force and succeeds with --force without touching target.
    let dev_target = temp.path().join("dev_plugin");
    fs::create_dir_all(&dev_target).expect("mkdir dev target");
    fs::write(dev_target.join("sentinel.txt"), "DEV_TARGET\n").expect("write sentinel");
    let plugin_link = plugins_dir.join("agy-companion");
    symlink(&dev_target, &plugin_link).expect("symlink");

    let blocked = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("SHELL", "/bin/zsh")
        .env("ZDOTDIR", &home)
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run blocked install");
    assert_ne!(
        blocked.status.code(),
        Some(0),
        "install must fail on dev symlink without --force"
    );
    assert!(
        fs::symlink_metadata(&plugin_link)
            .expect("link meta")
            .file_type()
            .is_symlink()
    );

    let forced = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("SHELL", "/bin/zsh")
        .env("ZDOTDIR", &home)
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-start-proxy",
            "--force",
            "--json",
        ])
        .output()
        .expect("run forced install");
    assert_eq!(
        forced.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let install_json: Value =
        serde_json::from_slice(&forced.stdout).expect("parse install JSON report");
    assert_eq!(install_json["ok"], true);
    assert!(dev_target.join("sentinel.txt").is_file());
    assert!(plugin_link.join("plugin.json").is_file());
    assert!(xdg_data.join("agy-companion/bin/agy-companion").is_file());
    assert!(xdg_data.join("agy-companion/env.sh").is_file());
    assert!(home.join(".zlogin").is_file());

    // 2. --dry-run uninstall mutates nothing.
    let dry = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .expect("run dry uninstall");
    assert_eq!(dry.status.code(), Some(0));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).expect("parse dry JSON");
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert!(plugin_link.join("plugin.json").is_file());
    assert!(home.join(".zlogin").is_file());
    assert!(
        auth_file.is_file(),
        "auth/gemini.json preserved on --dry-run"
    );

    // 3. Standard uninstall removes plugin, binary, env.sh, empty .zlogin, and preserves config + auth + usage.
    let uninst = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run uninstall");
    assert_eq!(uninst.status.code(), Some(0));
    let uninst_json: Value = serde_json::from_slice(&uninst.stdout).expect("parse uninst JSON");
    let preserved = uninst_json["preserved_paths"].as_array().unwrap();
    assert!(
        preserved
            .iter()
            .any(|p| p.as_str() == Some(auth_dir.to_str().unwrap())),
        "auth/ must be listed in preserved_paths: {preserved:?}"
    );
    assert!(!plugin_link.exists());
    assert!(!xdg_data.join("agy-companion/bin/agy-companion").exists());
    assert!(!xdg_data.join("agy-companion/env.sh").exists());
    assert!(!home.join(".zlogin").exists());
    assert!(cfg_path.is_file(), "config.json preserved without --purge");
    assert!(
        auth_file.is_file(),
        "auth/gemini.json preserved without --purge"
    );
    assert!(usage_dir.is_dir(), "usage/ preserved without --purge");
    assert_eq!(fs::read_to_string(&agy_cfg).unwrap(), "{\"keep\":true}\n");

    // 4. --purge removes config.json, auth/, empty agy-companion config dir, and usage/, leaving ~/.gemini/config/config.json untouched.
    let purged = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--purge",
            "--json",
        ])
        .output()
        .expect("run purge uninstall");
    assert_eq!(purged.status.code(), Some(0));
    let purged_json: Value = serde_json::from_slice(&purged.stdout).expect("parse purge JSON");
    let purged_paths = purged_json["purged_paths"].as_array().unwrap();
    assert!(
        purged_paths
            .iter()
            .any(|p| p.as_str() == Some(auth_dir.to_str().unwrap())),
        "auth/ must be listed in purged_paths: {purged_paths:?}"
    );
    assert!(!cfg_path.exists());
    assert!(!auth_file.exists());
    assert!(!auth_dir.exists());
    assert!(!xdg_config.join("agy-companion").exists());
    assert!(!usage_dir.exists());
    assert_eq!(fs::read_to_string(&agy_cfg).unwrap(), "{\"keep\":true}\n");
}

#[cfg(unix)]
#[test]
fn install_step1_failure_does_not_create_default_gemini_plugins_dir() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let victim_cfg_dir = temp.path().join("victim_cfg_dir");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&xdg_config).expect("mkdir xdg_config");
    fs::create_dir_all(&victim_cfg_dir).expect("mkdir victim_cfg_dir");
    symlink(&victim_cfg_dir, xdg_config.join("agy-companion")).expect("symlink config dir");

    assert!(
        !home.join(".gemini").exists(),
        "precondition: ~/.gemini must not exist before install"
    );

    let out = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "install",
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run install");
    assert_ne!(
        out.status.code(),
        Some(0),
        "install must fail closed in Step 1 on symlinked XDG config dir"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to traverse symlinked/non-directory config directory"),
        "expected config directory refusal, got stderr={stderr}"
    );
    assert!(
        !home.join(".gemini").exists(),
        "Step 1 failure must NOT create ~/.gemini/config/plugins prematurely on disk"
    );
}

#[cfg(unix)]
#[test]
fn install_step1_symlinked_bin_dir_does_not_create_default_gemini_plugins_dir() {
    use std::os::unix::fs::symlink;

    for kind in ["symlink", "regular_file"] {
        let temp = TempDir::new().expect("tempdir");
        let home = temp.path().join("home");
        let xdg_config = temp.path().join("xdg_config");
        let xdg_data = temp.path().join("xdg_data");
        let data_dir = xdg_data.join("agy-companion");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&data_dir).expect("mkdir data_dir");

        let victim_bin = temp.path().join("victim_bin");
        if kind == "symlink" {
            fs::create_dir_all(&victim_bin).expect("mkdir victim_bin");
            symlink(&victim_bin, data_dir.join("bin")).expect("symlink bin dir");
        } else {
            fs::write(data_dir.join("bin"), "not a dir\n").expect("write regular bin file");
        }

        assert!(
            !home.join(".gemini").exists(),
            "{kind}: precondition ~/.gemini must not exist before install"
        );

        let out = isolated_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home)
            .args([
                "install",
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ])
            .output()
            .expect("run install");
        assert_ne!(
            out.status.code(),
            Some(0),
            "{kind}: install must fail closed in Step 1 on unsafe data_dir/bin"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("refusing to traverse symlinked/non-directory bin directory"),
            "{kind}: expected bin directory refusal in Step 1, got stderr={stderr}"
        );
        assert!(
            !home.join(".gemini").exists(),
            "{kind}: Step 1 failure on unsafe data_dir/bin must NOT create ~/.gemini/config/plugins"
        );
        if kind == "symlink" {
            assert!(
                fs::read_dir(&victim_bin)
                    .expect("read victim_bin")
                    .next()
                    .is_none(),
                "victim_bin must remain completely untouched"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn install_step1_unsafe_leaf_env_sh_fails_before_creating_dirs_unless_fish_or_no_hook() {
    use std::os::unix::fs::symlink;

    for kind in ["symlink", "directory", "fifo"] {
        let temp = TempDir::new().expect("tempdir");
        let home = temp.path().join("home");
        let xdg_config = temp.path().join("xdg_config");
        let xdg_data = temp.path().join("xdg_data");
        let data_dir = xdg_data.join("agy-companion");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&data_dir).expect("mkdir data_dir");

        let cfg_path = xdg_config.join("agy-companion").join("config.json");
        let cfg = config_with_port(free_loopback_port());
        cfg.save_secure(&cfg_path).expect("save config");

        let env_path = data_dir.join(companion_core::integration::ENV_SCRIPT_FILENAME);
        let victim_env = temp.path().join("victim_install_env.sh");
        let sentinel = "# VICTIM_INSTALL_LEAF\n";
        match kind {
            "symlink" => {
                fs::write(&victim_env, sentinel).expect("write victim");
                symlink(&victim_env, &env_path).expect("symlink env.sh");
            }
            "directory" => {
                fs::create_dir_all(&env_path).expect("mkdir env.sh");
            }
            "fifo" => {
                assert!(
                    Command::new("mkfifo")
                        .arg(&env_path)
                        .status()
                        .expect("mkfifo")
                        .success()
                );
            }
            _ => unreachable!(),
        }

        assert!(!home.join(".gemini").exists());
        assert!(!data_dir.join("bin").exists());

        let out = isolated_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("SHELL", "/bin/zsh")
            .env("ZDOTDIR", &home)
            .args(["install", "--no-start-proxy", "--json"])
            .output()
            .expect("run install");

        assert_ne!(
            out.status.code(),
            Some(0),
            "{kind}: install must fail closed in Step 1 on unsafe data_dir/env.sh"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        let expected_err = if kind == "symlink" {
            "refusing to use symlinked env script"
        } else {
            "refusing to use non-regular env script"
        };
        assert!(
            stderr.contains(expected_err),
            "{kind}: expected Step 1 error '{expected_err}', got stderr={stderr}"
        );
        assert!(
            !home.join(".gemini").exists(),
            "{kind}: Step 1 failure on unsafe data_dir/env.sh must NOT create ~/.gemini"
        );
        assert!(
            !data_dir.join("bin").exists(),
            "{kind}: Step 1 failure on unsafe data_dir/env.sh must NOT create data_dir/bin"
        );
        if kind == "symlink" {
            assert_eq!(
                fs::read_to_string(&victim_env).expect("read victim"),
                sentinel,
                "{kind}: victim_install_env.sh must stay untouched"
            );
        }
    }

    // Verify SHELL=/usr/local/bin/fish and --no-launcher-hook are NOT erroneously blocked by env.sh.
    for mode in ["fish", "no_launcher_hook"] {
        let temp = TempDir::new().expect("tempdir");
        let home = temp.path().join("home");
        let xdg_config = temp.path().join("xdg_config");
        let xdg_data = temp.path().join("xdg_data");
        let data_dir = xdg_data.join("agy-companion");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&data_dir).expect("mkdir data_dir");

        let cfg_path = xdg_config.join("agy-companion").join("config.json");
        let cfg = config_with_port(free_loopback_port());
        cfg.save_secure(&cfg_path).expect("save config");

        let env_path = data_dir.join(companion_core::integration::ENV_SCRIPT_FILENAME);
        let victim_env = temp.path().join("victim_unblocked_env.sh");
        let sentinel = "# UNBLOCKED_VICTIM\n";
        fs::write(&victim_env, sentinel).expect("write victim");
        symlink(&victim_env, &env_path).expect("symlink env.sh");

        let mut cmd = isolated_cli_command(&home);
        cmd.env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home);
        if mode == "fish" {
            cmd.env("SHELL", "/usr/local/bin/fish")
                .args(["install", "--no-start-proxy", "--json"]);
        } else {
            cmd.env("SHELL", "/bin/zsh").args([
                "install",
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ]);
        }

        let out = cmd.output().expect("run unblocked install");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{mode}: install must NOT be blocked by symlinked env.sh; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rep: Value = serde_json::from_slice(&out.stdout).expect("parse install json");
        assert_eq!(rep["ok"], true);
        assert!(
            home.join(".gemini/config/plugins/agy-companion/plugin.json")
                .is_file()
        );
        assert!(data_dir.join("bin/agy-companion").is_file());
        assert_eq!(
            fs::read_to_string(&victim_env).expect("read victim"),
            sentinel,
            "{mode}: victim_unblocked_env.sh must remain untouched"
        );
    }
}

#[test]
fn install_and_uninstall_respect_explicit_config_flag_and_fail_closed_on_invalid_or_symlink() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    fs::create_dir_all(&home).expect("mkdir home");

    // Seed default XDG config with a different port so we prove --config overrides XDG.
    let default_cfg_path = xdg_config.join("agy-companion").join("config.json");
    config_with_port(free_loopback_port())
        .save_secure(&default_cfg_path)
        .expect("save default xdg config");

    // Custom config in a non-`agy-companion` directory with a distinct port.
    let custom_dir = temp.path().join("custom_cfg_dir");
    fs::create_dir_all(&custom_dir).expect("mkdir custom dir");
    let keep_sibling = custom_dir.join("keep.txt");
    fs::write(&keep_sibling, "keep").expect("write sibling");
    let custom_cfg = custom_dir.join("my-companion.json");
    let custom_port = free_loopback_port();
    config_with_port(custom_port)
        .save_secure(&custom_cfg)
        .expect("save custom config");

    // 1. `install --config <custom_cfg>` honors custom port and ignores XDG config.
    let install_out = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "install",
            "--config",
            custom_cfg.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run install --config");
    assert_eq!(
        install_out.status.code(),
        Some(0),
        "install --config failed: stderr={}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    let install_rep: Value =
        serde_json::from_slice(&install_out.stdout).expect("parse install json");
    assert_eq!(install_rep["ok"], true);
    assert_eq!(install_rep["listen_port"], custom_port);

    // 2. `install --config ../escape.json` fails closed before creating plugin dir.
    let traversal_plugins = temp.path().join("traversal_plugins");
    let bad_install = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "install",
            "--config",
            "../escape.json",
            "--plugins-dir",
            traversal_plugins.to_str().expect("utf8 plugins"),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run traversal install");
    assert_ne!(bad_install.status.code(), Some(0));
    assert!(
        !traversal_plugins.exists(),
        "invalid --config path must fail closed before creating directories"
    );

    // 3. `uninstall --config <custom_cfg>` (no --purge) preserves custom_cfg in preserved_paths.
    let uninstall_preserve = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--config",
            custom_cfg.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--json",
        ])
        .output()
        .expect("run uninstall preserve");
    assert_eq!(uninstall_preserve.status.code(), Some(0));
    let preserve_rep: Value =
        serde_json::from_slice(&uninstall_preserve.stdout).expect("parse preserve json");
    assert!(
        custom_cfg.is_file(),
        "non-purge uninstall must preserve config"
    );
    let preserved = preserve_rep["preserved_paths"]
        .as_array()
        .expect("preserved_paths");
    assert!(
        preserved
            .iter()
            .any(|p| p.as_str() == Some(custom_cfg.to_str().expect("utf8")))
    );

    // 4. `uninstall --config <custom_cfg> --purge` removes custom_cfg, keeps default XDG config,
    //    and NEVER removes the non-`agy-companion` custom parent directory.
    let uninstall_purge = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .args([
            "uninstall",
            "--config",
            custom_cfg.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--purge",
            "--json",
        ])
        .output()
        .expect("run uninstall purge");
    assert_eq!(uninstall_purge.status.code(), Some(0));
    let purge_rep: Value =
        serde_json::from_slice(&uninstall_purge.stdout).expect("parse purge json");
    assert!(
        !custom_cfg.exists(),
        "--purge must delete explicit --config file"
    );
    assert!(
        default_cfg_path.is_file(),
        "default XDG config must remain untouched when explicit --config is purged"
    );
    assert!(
        custom_dir.is_dir() && keep_sibling.is_file(),
        "non-agy-companion parent directory must never be deleted"
    );
    let purged = purge_rep["purged_paths"].as_array().expect("purged_paths");
    assert!(
        purged
            .iter()
            .any(|p| p.as_str() == Some(custom_cfg.to_str().expect("utf8")))
    );

    // 5. Symlinked parent directory of `--config` fails closed on install and warns/untouched on uninstall --purge.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let victim_dir = temp.path().join("victim_cfg_dir");
        fs::create_dir_all(&victim_dir).expect("mkdir victim");
        let victim_cfg = victim_dir.join("config.json");
        config_with_port(free_loopback_port())
            .save_secure(&victim_cfg)
            .expect("save victim cfg");
        let sym_parent = temp.path().join("sym_cfg_parent");
        symlink(&victim_dir, &sym_parent).expect("symlink cfg parent");
        let sym_cfg = sym_parent.join("config.json");

        let sym_install = isolated_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home)
            .args([
                "install",
                "--config",
                sym_cfg.to_str().expect("utf8 sym cfg"),
                "--plugins-dir",
                plugins_dir.to_str().expect("utf8 plugins"),
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ])
            .output()
            .expect("run symlink config install");
        assert_ne!(
            sym_install.status.code(),
            Some(0),
            "install must reject symlinked --config parent dir"
        );

        let sym_uninstall = isolated_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("ZDOTDIR", &home)
            .args([
                "uninstall",
                "--config",
                sym_cfg.to_str().expect("utf8 sym cfg"),
                "--plugins-dir",
                plugins_dir.to_str().expect("utf8 plugins"),
                "--purge",
                "--json",
            ])
            .output()
            .expect("run symlink config uninstall");
        assert_eq!(sym_uninstall.status.code(), Some(0));
        assert!(
            victim_cfg.is_file(),
            "uninstall --purge must NOT delete config through symlinked --config parent dir"
        );
        let sym_rep: Value =
            serde_json::from_slice(&sym_uninstall.stdout).expect("parse sym uninstall json");
        let warnings = sym_rep["warnings"].as_array().expect("warnings");
        assert!(
            warnings.iter().any(|w| {
                w.as_str()
                    .is_some_and(|s| s.contains("refusing to traverse symlinked/non-directory"))
            }),
            "expected symlink refusal warning, got {warnings:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn install_persists_launcher_auto_start_and_uninstall_purge_removes_integration_lock() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    fs::create_dir_all(&home).expect("mkdir home");

    // 1. `install --no-launcher-hook` persists launcher_auto_start = Some(false) and leaves RC untouched.
    // Pre-write an ephemeral-port config (launcher_auto_start = None) so install never probes default 24141.
    let cfg_opt_out = temp.path().join("opt_out/config.json");
    config_with_port(free_loopback_port())
        .save_secure(&cfg_opt_out)
        .expect("save opt_out config");
    let out_opt_out = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "install",
            "--config",
            cfg_opt_out.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run install --no-launcher-hook");
    assert_eq!(
        out_opt_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out_opt_out.stderr)
    );
    assert!(!home.join(".zlogin").exists());
    let loaded_opt_out = companion_core::Config::load_or_default(&cfg_opt_out).unwrap();
    assert_eq!(loaded_opt_out.launcher_auto_start, Some(false));
    let lock_path = xdg_data
        .join("agy-companion")
        .join(companion_core::INTEGRATION_LOCK_FILENAME);
    assert!(lock_path.is_file(), "integration.lock must exist");

    // 2. Default Unix `install` enables launcher hook and persists launcher_auto_start = Some(true).
    let cfg_default = temp.path().join("default_install/config.json");
    config_with_port(free_loopback_port())
        .save_secure(&cfg_default)
        .expect("save default_install config");
    let out_default = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "install",
            "--config",
            cfg_default.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run default install");
    assert_eq!(
        out_default.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out_default.stderr)
    );
    assert!(home.join(".zlogin").is_file());
    let loaded_default = companion_core::Config::load_or_default(&cfg_default).unwrap();
    assert_eq!(loaded_default.launcher_auto_start, Some(true));

    // 3. `uninstall --purge` deletes integration.lock and cleans up empty data_dir.
    let out_purge = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("ZDOTDIR", &home)
        .env("SHELL", "/bin/zsh")
        .args([
            "uninstall",
            "--config",
            cfg_default.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--purge",
            "--json",
        ])
        .output()
        .expect("run uninstall --purge");
    assert_eq!(
        out_purge.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out_purge.stderr)
    );
    assert!(
        !lock_path.exists(),
        "uninstall --purge must remove integration.lock"
    );
    assert!(
        !xdg_data.join("agy-companion").exists(),
        "empty data_dir must be removed cleanly after integration.lock is purged"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn install_same_version_replaces_proxy_on_binary_change_or_relocated_pid_and_keeps_up_to_date()
 {
    use std::os::unix::fs::MetadataExt;

    use companion_cli::daemon::{PROXY_PID_FILENAME, ProxyPidInfo, read_proxy_pid};

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    let capture_dir = temp.path().join("capture");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&plugins_dir).expect("mkdir plugins");
    fs::create_dir_all(&capture_dir).expect("mkdir capture");

    let port = free_loopback_port();
    let cfg_path = xdg_config.join("agy-companion").join("config.json");
    let mut cfg = config_with_port(port);
    let data_dir = xdg_data.join("agy-companion");
    cfg.usage_dir = Some(data_dir.join("usage"));
    cfg.save_secure(&cfg_path).expect("save config");

    let pid_path = data_dir.join(PROXY_PID_FILENAME);
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());
    let stable_bin = data_dir.join("bin").join("agy-companion");

    struct InstallPaths<'a> {
        home: &'a std::path::Path,
        xdg_config: &'a std::path::Path,
        xdg_data: &'a std::path::Path,
        cfg_path: &'a std::path::Path,
        plugins_dir: &'a std::path::Path,
        capture_dir: &'a std::path::Path,
    }

    async fn run_install(paths: &InstallPaths<'_>, label: &str, extra_args: &[&str]) -> Value {
        let mut cmd = isolated_cli_command(paths.home);
        cmd.env("XDG_CONFIG_HOME", paths.xdg_config)
            .env("XDG_DATA_HOME", paths.xdg_data)
            .env("ZDOTDIR", paths.home)
            .args([
                "install",
                "--config",
                paths.cfg_path.to_str().expect("utf8 cfg"),
                "--plugins-dir",
                paths.plugins_dir.to_str().expect("utf8 plugins"),
                "--no-launcher-hook",
                "--json",
            ])
            .args(extra_args);
        let dir = paths.capture_dir.to_path_buf();
        let lbl = label.to_string();
        let out =
            tokio::task::spawn_blocking(move || run_with_captured_files(&mut cmd, &dir, &lbl))
                .await
                .expect("join install")
                .expect("run install");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{label} failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("parse install json")
    }

    let install_paths = InstallPaths {
        home: &home,
        xdg_config: &xdg_config,
        xdg_data: &xdg_data,
        cfg_path: &cfg_path,
        plugins_dir: &plugins_dir,
        capture_dir: &capture_dir,
    };

    // 1. Fresh install starts the background proxy daemon from stable_bin.
    let rep1 = run_install(&install_paths, "install_fresh", &[]).await;
    assert_eq!(rep1["ok"], true);
    assert_eq!(rep1["proxy_started"], true);
    assert_eq!(rep1["proxy_replaced"], false);
    assert_eq!(rep1["listen_port"], port);
    let pid1 = read_proxy_pid(&pid_path)
        .expect("read pid1")
        .expect("pid1 present");
    assert_eq!(pid1.port, port);
    let stable_meta_before = fs::metadata(&stable_bin).expect("stable_bin metadata");

    // 2. Identical --no-start-proxy preserves stable_bin (no mtime/inode bump) and a
    //    subsequent identical install keeps the up-to-date proxy running untouched.
    let rep_nostart = run_install(
        &install_paths,
        "install_identical_no_start",
        &["--no-start-proxy"],
    )
    .await;
    assert_eq!(rep_nostart["ok"], true);
    assert_eq!(rep_nostart["proxy_started"], false, "rep={rep_nostart}");
    assert_eq!(rep_nostart["proxy_replaced"], false, "rep={rep_nostart}");
    let stable_meta_after = fs::metadata(&stable_bin).expect("stable_bin metadata after");
    assert_eq!(
        stable_meta_after.ino(),
        stable_meta_before.ino(),
        "identical --no-start-proxy must not rewrite stable_bin"
    );
    assert_eq!(
        stable_meta_after.modified().ok(),
        stable_meta_before.modified().ok(),
        "identical --no-start-proxy must preserve stable_bin mtime"
    );

    let rep2 = run_install(&install_paths, "install_identical", &[]).await;
    assert_eq!(rep2["ok"], true);
    assert_eq!(rep2["proxy_started"], false, "rep2={rep2}");
    assert_eq!(rep2["proxy_replaced"], false, "rep2={rep2}");
    let pid2 = read_proxy_pid(&pid_path)
        .expect("read pid2")
        .expect("pid2 present");
    assert_eq!(
        pid2.pid, pid1.pid,
        "identical re-install must not restart up-to-date proxy"
    );

    // 3. Atomically mutating stable_bin bytes on disk triggers same-version proxy replacement.
    let mutated_tmp = data_dir.join("bin").join(".agy-companion.mutated");
    fs::write(&mutated_tmp, b"mutated-stale-binary-bytes").expect("write mutated tmp");
    fs::rename(&mutated_tmp, &stable_bin).expect("atomic mutate stable_bin");
    let rep3 = run_install(&install_paths, "install_bytes_changed", &[]).await;
    assert_eq!(rep3["ok"], true);
    assert_eq!(rep3["proxy_started"], true, "rep3={rep3}");
    assert_eq!(rep3["proxy_replaced"], true, "rep3={rep3}");
    let pid3 = read_proxy_pid(&pid_path)
        .expect("read pid3")
        .expect("pid3 present");
    assert_ne!(
        pid3.pid, pid1.pid,
        "changed binary bytes must replace running same-version proxy"
    );
    assert_eq!(pid3.port, port);

    let health_resp = loopback_http_client()
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .expect("probe replaced proxy health");
    assert!(health_resp.status().is_success());
    let health_json: Value = health_resp.json().await.expect("parse health json");
    assert_eq!(health_json["version"], env!("CARGO_PKG_VERSION"));

    // 4. Unchanged stable_bin bytes + relocated proxy.pid.binary_path triggers replacement.
    let legacy_bin = temp.path().join("legacy_target_bin");
    fs::write(&legacy_bin, b"legacy").expect("write legacy bin");
    let relocated_pid = ProxyPidInfo {
        binary_path: legacy_bin.display().to_string(),
        started_at_ms: u64::MAX,
        ..pid3.clone()
    };
    companion_core::write_atomic_secure(
        &pid_path,
        &serde_json::to_vec(&relocated_pid).expect("serialize relocated pid"),
    )
    .expect("rewrite relocated proxy.pid");
    let rep4 = run_install(&install_paths, "install_relocated_pid", &[]).await;
    assert_eq!(rep4["ok"], true);
    assert_eq!(rep4["proxy_started"], true, "rep4={rep4}");
    assert_eq!(rep4["proxy_replaced"], true, "rep4={rep4}");
    let pid4 = read_proxy_pid(&pid_path)
        .expect("read pid4")
        .expect("pid4 present");
    assert_ne!(
        pid4.pid, pid3.pid,
        "relocated proxy.pid.binary_path must replace running same-version proxy"
    );
    assert_eq!(
        fs::canonicalize(&pid4.binary_path).expect("canon pid4"),
        fs::canonicalize(&stable_bin).expect("canon stable_bin")
    );
}

#[test]
fn install_channel_precedence_persistence_and_output_contract() {
    use companion_core::{
        InstallChannel, LastUpgradeRecord, UpdateState, UpgradeOutcome, load_update_state,
        save_update_state, update_state_path,
    };

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let xdg_config = temp.path().join("xdg_config");
    let xdg_data = temp.path().join("xdg_data");
    let plugins_dir = temp.path().join("plugins");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

    let cfg_path = xdg_config.join("agy-companion").join("config.json");
    let cfg = config_with_port(free_loopback_port());
    cfg.save_secure(&cfg_path).expect("save config");
    let state_path = update_state_path(&xdg_data.join("agy-companion"));

    // 1. Fresh cargo-target binary defaults via runtime inference to `local` (human output prints
    //    `  Channel    local` and persists update-state.json).
    let out_default = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env_remove("AGY_COMPANION_INSTALL_CHANNEL")
        .env_remove("VIRTUAL_ENV")
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
        ])
        .output()
        .expect("run default install");
    assert_eq!(
        out_default.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out_default.stderr)
    );
    let stdout_default = String::from_utf8_lossy(&out_default.stdout);
    assert!(
        stdout_default.contains("  Channel    local"),
        "expected human channel line, got:\n{stdout_default}"
    );
    let saved_default = load_update_state(&state_path)
        .expect("load state")
        .expect("state exists");
    assert_eq!(saved_default.install_channel, InstallChannel::Local);

    // 2. Explicit --channel uvx overrides env var and persists uvx in JSON report + update-state.json.
    let out_flag = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("AGY_COMPANION_INSTALL_CHANNEL", "npx")
        .env_remove("VIRTUAL_ENV")
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--channel",
            "uvx",
            "--json",
        ])
        .output()
        .expect("run --channel uvx install");
    assert_eq!(
        out_flag.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out_flag.stderr)
    );
    let json_flag: Value = serde_json::from_slice(&out_flag.stdout).expect("parse json");
    assert_eq!(json_flag["ok"], true);
    assert_eq!(json_flag["install_channel"], "uvx");
    let saved_uvx = load_update_state(&state_path)
        .expect("load state")
        .expect("state exists");
    assert_eq!(saved_uvx.install_channel, InstallChannel::Uvx);

    // Seed cached check + etag + last_upgrade on uvx channel, then re-run without flags/env -> preserves uvx + cache.
    let seeded = UpdateState {
        checked_at_ms: Some(1_760_000_000_000),
        latest_version: Some("9.9.9".to_string()),
        etag: Some("\"pypi-e1\"".to_string()),
        etag_channel: Some(InstallChannel::Uvx),
        last_upgrade: Some(LastUpgradeRecord {
            target_version: "0.1.2".to_string(),
            started_at_ms: 1_759_000_000_000,
            finished_at_ms: Some(1_759_000_005_000),
            outcome: UpgradeOutcome::Succeeded,
            error: None,
        }),
        ..UpdateState::new(InstallChannel::Uvx)
    };
    save_update_state(&state_path, &seeded).expect("seed state");

    // 3. Re-run with invalid env value -> ignored, preserves previously persisted uvx + cached check fields.
    let out_preserve = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("AGY_COMPANION_INSTALL_CHANNEL", "invalid-channel")
        .env_remove("VIRTUAL_ENV")
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run preserve install");
    assert_eq!(out_preserve.status.code(), Some(0));
    let json_preserve: Value = serde_json::from_slice(&out_preserve.stdout).expect("parse json");
    assert_eq!(json_preserve["install_channel"], "uvx");
    let after_preserve = load_update_state(&state_path)
        .expect("load state")
        .expect("state exists");
    assert_eq!(after_preserve, seeded);

    // 4. Switching channel via AGY_COMPANION_INSTALL_CHANNEL=NPX clears checked_at_ms/latest_version/etag
    //    but keeps last_upgrade.
    let out_env_switch = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("AGY_COMPANION_INSTALL_CHANNEL", "NPX")
        .env_remove("VIRTUAL_ENV")
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run env switch install");
    assert_eq!(out_env_switch.status.code(), Some(0));
    let json_switch: Value = serde_json::from_slice(&out_env_switch.stdout).expect("parse json");
    assert_eq!(json_switch["install_channel"], "npx");
    let after_switch = load_update_state(&state_path)
        .expect("load state")
        .expect("state exists");
    assert_eq!(after_switch.install_channel, InstallChannel::Npx);
    assert_eq!(after_switch.checked_at_ms, None);
    assert_eq!(after_switch.latest_version, None);
    assert_eq!(after_switch.etag, None);
    assert_eq!(after_switch.etag_channel, None);
    assert_eq!(after_switch.last_upgrade, seeded.last_upgrade);

    // 5. Explicit --channel direct works and future-schema corrupt recovery preserves channel.
    let out_direct = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--channel",
            "direct",
            "--json",
        ])
        .output()
        .expect("run --channel direct install");
    assert_eq!(out_direct.status.code(), Some(0));
    let json_direct: Value = serde_json::from_slice(&out_direct.stdout).expect("parse json");
    assert_eq!(json_direct["install_channel"], "direct");

    // Corrupt / future schema v99 with install_channel="uvx" -> best-effort recovery preserves uvx!
    fs::write(
        &state_path,
        r#"{"schema_version":99,"install_channel":"uvx","future_only":123}"#,
    )
    .expect("write future state");
    let out_recover = isolated_cli_command(&home)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env_remove("AGY_COMPANION_INSTALL_CHANNEL")
        .env_remove("VIRTUAL_ENV")
        .args([
            "install",
            "--plugins-dir",
            plugins_dir.to_str().unwrap(),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run recovery install");
    assert_eq!(out_recover.status.code(), Some(0));
    let json_recover: Value = serde_json::from_slice(&out_recover.stdout).expect("parse json");
    assert_eq!(json_recover["install_channel"], "uvx");
    let recovered_state = load_update_state(&state_path)
        .expect("load recovered state")
        .expect("state exists");
    assert_eq!(recovered_state.install_channel, InstallChannel::Uvx);
}

#[cfg(windows)]
#[test]
fn windows_install_upgrade_ordering_and_uninstall_continuation_under_handle_locks() {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;

    struct HandleLockGuard(Option<fs::File>);
    impl Drop for HandleLockGuard {
        fn drop(&mut self) {
            drop(self.0.take());
        }
    }

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    let plugins_dir = temp.path().join("plugins");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

    let xdg_config = home.join("xdg-config");
    let xdg_data = home.join("xdg-data");
    let cfg_path = xdg_config.join("agy-companion").join("config.json");
    config_with_port(free_loopback_port())
        .save_secure(&cfg_path)
        .expect("save isolated config");

    // 1. Fresh isolated install establishes v1 plugin_target, stable_bin, and .version.
    let fresh_out = isolated_cli_command(&home)
        .args([
            "install",
            "--config",
            cfg_path.to_str().expect("utf8 cfg"),
            "--plugins-dir",
            plugins_dir.to_str().expect("utf8 plugins"),
            "--no-launcher-hook",
            "--no-start-proxy",
            "--json",
        ])
        .output()
        .expect("run fresh install");
    assert_eq!(
        fresh_out.status.code(),
        Some(0),
        "fresh install failed: stderr={}",
        String::from_utf8_lossy(&fresh_out.stderr)
    );
    let fresh_json: Value = serde_json::from_slice(&fresh_out.stdout).expect("parse fresh JSON");
    assert_eq!(fresh_json["ok"], true);

    let plugin_target = plugins_dir.join("agy-companion");
    let plugin_json_path = plugin_target.join("plugin.json");
    let bin_dir = xdg_data.join("agy-companion").join("bin");
    let stable_bin = bin_dir.join("agy-companion.exe");
    let version_file = bin_dir.join(".version");
    assert!(plugin_json_path.is_file(), "plugin.json must be installed");
    assert!(stable_bin.is_file(), "stable_bin must be installed");
    assert!(version_file.is_file(), ".version must be installed");

    // 2. Downgrade on-disk plugin.json, .version, and stable_bin to v0.0.1 sentinels,
    //    then lock plugin.json (FILE_SHARE_READ only, no FILE_SHARE_DELETE) and upgrade.
    //    Decision 5: plugin_target runs BEFORE stable_bin/.version on Windows upgrades,
    //    so failing on locked plugin.json must leave .version and stable_bin untouched.
    let mut manifest: Value = serde_json::from_str(
        &fs::read_to_string(&plugin_json_path).expect("read installed plugin.json"),
    )
    .expect("parse installed plugin.json");
    manifest["version"] = Value::String("0.0.1".to_string());
    let v1_manifest = serde_json::to_string_pretty(&manifest).expect("serialize v1 plugin.json");
    fs::write(&plugin_json_path, format!("{v1_manifest}\n")).expect("write v1 plugin.json");
    fs::write(&version_file, "0.0.1\n").expect("write v1 .version");
    let sentinel_exe = b"v0.0.1-sentinel-exe";
    fs::write(&stable_bin, sentinel_exe).expect("write sentinel stable_bin");

    {
        let _plugin_json_lock = HandleLockGuard(Some(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&plugin_json_path)
                .expect("lock plugin.json with FILE_SHARE_READ"),
        ));

        let upgrade_out = isolated_cli_command(&home)
            .args([
                "install",
                "--config",
                cfg_path.to_str().expect("utf8 cfg"),
                "--plugins-dir",
                plugins_dir.to_str().expect("utf8 plugins"),
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ])
            .output()
            .expect("run locked-plugin upgrade");
        assert_ne!(
            upgrade_out.status.code(),
            Some(0),
            "upgrade with locked plugin.json must fail: stdout={}, stderr={}",
            String::from_utf8_lossy(&upgrade_out.stdout),
            String::from_utf8_lossy(&upgrade_out.stderr)
        );

        let combined_err = format!(
            "{}\n{}",
            String::from_utf8_lossy(&upgrade_out.stdout),
            String::from_utf8_lossy(&upgrade_out.stderr)
        );
        assert!(
            combined_err.contains("Quit Antigravity"),
            "expected actionable 'Quit Antigravity' guidance, got: {combined_err}"
        );
        assert_eq!(
            fs::read_to_string(&version_file).expect("read .version after failed upgrade"),
            "0.0.1\n",
            "Decision 5: bin/.version must NOT be overwritten when plugin upgrade fails"
        );
        assert_eq!(
            fs::read(&stable_bin).expect("read stable_bin after failed upgrade"),
            sentinel_exe,
            "Decision 5: bin/agy-companion.exe must NOT be overwritten when plugin upgrade fails"
        );
    }

    // 3. Decision 2: Lock plugin_target directory handle (FILE_SHARE_READ | FILE_SHARE_WRITE,
    //    no FILE_SHARE_DELETE), then run `uninstall` (without --purge on Windows).
    //    Uninstall must delete plugin files + stable_bin/.version, warn about the locked empty
    //    directory, and succeed with plugin_dir_removed == false and binary_removed == true.
    {
        let _plugin_dir_lock = HandleLockGuard(Some(
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&plugin_target)
                .expect("lock plugin_target directory handle"),
        ));

        let uninst_out = isolated_cli_command(&home)
            .args([
                "uninstall",
                "--config",
                cfg_path.to_str().expect("utf8 cfg"),
                "--plugins-dir",
                plugins_dir.to_str().expect("utf8 plugins"),
                "--json",
            ])
            .output()
            .expect("run uninstall under locked plugin_target");
        assert_eq!(
            uninst_out.status.code(),
            Some(0),
            "uninstall under locked plugin_target must succeed: stdout={}, stderr={}",
            String::from_utf8_lossy(&uninst_out.stdout),
            String::from_utf8_lossy(&uninst_out.stderr)
        );
        let uninst_json: Value =
            serde_json::from_slice(&uninst_out.stdout).expect("parse uninstall JSON");
        assert_eq!(uninst_json["ok"], true);
        assert_eq!(uninst_json["plugin_dir_removed"], false);
        assert_eq!(uninst_json["binary_removed"], true);
        assert!(
            !plugin_json_path.exists(),
            "plugin.json must be deleted even when plugin_target dir is locked"
        );
        assert!(!stable_bin.exists(), "stable_bin must be removed");
        assert!(!version_file.exists(), ".version must be removed");

        let warnings = uninst_json["warnings"]
            .as_array()
            .expect("uninstall warnings array");
        assert!(
            warnings.iter().any(|w| {
                w.as_str().is_some_and(|s| {
                    let lower = s.to_ascii_lowercase();
                    lower.contains("quit antigravity") && lower.contains("empty directory")
                })
            }),
            "expected warning instructing user to quit Antigravity to remove empty directory, got: {warnings:?}"
        );
    }
}
