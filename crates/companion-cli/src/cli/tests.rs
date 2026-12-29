use std::ffi::OsString;
use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use companion_core::integration::ShellKind;

use super::{Cli, CliInstallChannel, CliShell, Commands, IntegrationCommands};

#[test]
fn cli_rejects_forbidden_host_zero_ports_and_invalid_arguments() {
    Cli::command().debug_assert();

    let rendered_version = Cli::command().render_version();
    assert_eq!(
        rendered_version.trim(),
        format!("agy-companion {}", env!("CARGO_PKG_VERSION"))
    );

    assert!(
        Cli::try_parse_from(["agy-companion", "serve", "--host", "0.0.0.0"]).is_err(),
        "S1: non-loopback --host flag must not exist"
    );
    assert!(
        Cli::try_parse_from(["agy-companion"]).is_err(),
        "missing subcommand must fail"
    );
    assert!(
        Cli::try_parse_from(["agy-companion", "integration"]).is_err(),
        "integration without action must fail"
    );

    // Custom parse_nonzero_port rejects 0, non-numeric, and >65535 across all port-taking subcommands.
    for subcmd in ["serve", "doctor", "models", "launch", "hook-env", "ui"] {
        for bad_port in ["0", "abc", "65536"] {
            assert!(
                Cli::try_parse_from(["agy-companion", subcmd, "--port", bad_port]).is_err(),
                "{subcmd} --port {bad_port} must fail during CLI parsing"
            );
        }
    }

    assert!(
        Cli::try_parse_from(["agy-companion", "ui", "--host", "0.0.0.0"]).is_err(),
        "S1: non-loopback --host flag must not exist on ui"
    );

    for bad_idle in ["abc", "-1"] {
        assert!(
            Cli::try_parse_from(["agy-companion", "serve", "--idle-shutdown-secs", bad_idle])
                .is_err(),
            "invalid --idle-shutdown-secs '{bad_idle}' must fail"
        );
        assert!(
            Cli::try_parse_from(["agy-companion", "ui", "--idle-shutdown-secs", bad_idle]).is_err(),
            "invalid ui --idle-shutdown-secs '{bad_idle}' must fail"
        );
    }
    for bad_pid in ["0", "1", "abc", "-5", "2147483648"] {
        assert!(
            Cli::try_parse_from(["agy-companion", "serve", "--watch-pid", bad_pid]).is_err(),
            "invalid --watch-pid '{bad_pid}' must fail"
        );
        assert!(
            Cli::try_parse_from(["agy-companion", "launch", "--after-exit", bad_pid]).is_err(),
            "invalid --after-exit '{bad_pid}' must fail"
        );
    }
    assert!(
        Cli::try_parse_from([
            "agy-companion",
            "launch",
            "--print-env",
            "--after-exit",
            "4242"
        ])
        .is_err(),
        "--print-env and --after-exit must conflict"
    );
    assert!(
        Cli::try_parse_from([
            "agy-companion",
            "serve",
            "--adopt-running",
            "--replace-stale"
        ])
        .is_err(),
        "--adopt-running and --replace-stale must conflict"
    );
    assert!(
        Cli::try_parse_from(["agy-companion", "integration", "enable", "--shell", "tcsh"]).is_err(),
        "unsupported --shell must fail"
    );
    assert!(
        Cli::try_parse_from(["agy-companion", "install", "--channel", "brew"]).is_err(),
        "unsupported --channel must fail"
    );
    assert!(
        Cli::try_parse_from(["agy-companion", "mcp", "--resume-initialized"]).is_err(),
        "removed --resume-initialized flag must fail"
    );
}

#[test]
fn cli_supports_equals_form_and_key_flag_contracts() {
    assert_eq!(
        Cli::try_parse_from(["agy-companion", "mcp", "--config=/tmp/c.json"])
            .expect("mcp equals form")
            .command,
        Commands::Mcp {
            config: Some(PathBuf::from("/tmp/c.json")),
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "serve",
            "--port=5151",
            "--config=/tmp/c.json",
            "--adopt-running",
            "--auto-enable-launcher",
            "--idle-shutdown-secs=0",
        ])
        .expect("serve equals form")
        .command,
        Commands::Serve {
            port: Some(5151),
            config: Some(PathBuf::from("/tmp/c.json")),
            adopt_running: true,
            auto_enable_launcher: true,
            idle_shutdown_secs: Some(0),
            watch_pid: None,
            replace_stale: false,
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "serve",
            "--watch-pid=4242",
            "--replace-stale",
            "--idle-shutdown-secs=1800",
        ])
        .expect("serve bootstrap lifecycle flags")
        .command,
        Commands::Serve {
            port: None,
            config: None,
            adopt_running: false,
            auto_enable_launcher: false,
            idle_shutdown_secs: Some(1800),
            watch_pid: Some(4242),
            replace_stale: true,
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "launch",
            "--port=4321",
            "--config=/tmp/c.json",
            "--app=/opt/Antigravity",
            "--after-exit=4242",
        ])
        .expect("launch after-exit equals form")
        .command,
        Commands::Launch {
            port: Some(4321),
            config: Some(PathBuf::from("/tmp/c.json")),
            app: Some(PathBuf::from("/opt/Antigravity")),
            print_env: false,
            after_exit: Some(4242),
            cli: false,
            args: Vec::new(),
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "hook-env",
            "--ensure-running",
            "--print-port",
            "--port=4242",
            "--config=/tmp/c.json",
            "--plugins-dir=/tmp/p",
        ])
        .expect("hook-env equals form")
        .command,
        Commands::HookEnv {
            ensure_running: true,
            print_port: true,
            port: Some(4242),
            config: Some(PathBuf::from("/tmp/c.json")),
            plugins_dir: Some(PathBuf::from("/tmp/p")),
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "integration",
            "disable",
            "--shell",
            "bash",
            "--follow-rc-symlink",
            "--config=/tmp/d.json",
            "--json",
        ])
        .expect("integration disable equals form")
        .command,
        Commands::Integration {
            action: IntegrationCommands::Disable {
                shell: Some(CliShell::Bash),
                rc_file: None,
                follow_rc_symlink: true,
                config: Some(PathBuf::from("/tmp/d.json")),
                json: true,
            },
        }
    );
    assert_eq!(ShellKind::from(CliShell::Zsh), ShellKind::Zsh);
    assert_eq!(ShellKind::from(CliShell::Bash), ShellKind::Bash);
    assert_eq!(ShellKind::from(CliShell::Fish), ShellKind::Fish);

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "install",
            "--config=/tmp/c.json",
            "--plugins-dir=/tmp/p",
            "--no-launcher-hook",
            "--no-start-proxy",
            "--force",
            "--channel=uvx",
            "--json",
        ])
        .expect("install equals form")
        .command,
        Commands::Install {
            config: Some(PathBuf::from("/tmp/c.json")),
            plugins_dir: Some(PathBuf::from("/tmp/p")),
            no_launcher_hook: true,
            no_start_proxy: true,
            force: true,
            channel: Some(CliInstallChannel::Uvx),
            json: true,
        }
    );
    assert_eq!(
        companion_core::InstallChannel::from(CliInstallChannel::Npx),
        companion_core::InstallChannel::Npx
    );
    assert_eq!(
        companion_core::InstallChannel::from(CliInstallChannel::Uvx),
        companion_core::InstallChannel::Uvx
    );
    assert_eq!(
        companion_core::InstallChannel::from(CliInstallChannel::Direct),
        companion_core::InstallChannel::Direct
    );
    assert_eq!(
        companion_core::InstallChannel::from(CliInstallChannel::Local),
        companion_core::InstallChannel::Local
    );
    for (raw, expected) in [
        ("direct", CliInstallChannel::Direct),
        ("local", CliInstallChannel::Local),
    ] {
        let parsed = Cli::try_parse_from(["agy-companion", "install", "--channel", raw])
            .expect("install channel variant");
        assert!(matches!(
            parsed.command,
            Commands::Install { channel: Some(ch), .. } if ch == expected
        ));
    }

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "uninstall",
            "--config=/tmp/c.json",
            "--plugins-dir=/tmp/p",
            "--purge",
            "--dry-run",
            "--json",
        ])
        .expect("uninstall equals form")
        .command,
        Commands::Uninstall {
            config: Some(PathBuf::from("/tmp/c.json")),
            plugins_dir: Some(PathBuf::from("/tmp/p")),
            purge: true,
            dry_run: true,
            json: true,
        }
    );
}

#[test]
fn rejects_nonexistent_auth_codex_cli_subcommand() {
    assert!(Cli::try_parse_from(["agy-companion", "auth", "codex"]).is_err());
    assert!(Cli::try_parse_from(["agy-companion", "auth"]).is_err());
}

#[test]
fn launch_cli_forwards_trailing_args_and_rejects_conflicts() {
    assert_eq!(
        Cli::try_parse_from(["agy-companion", "launch", "--cli"])
            .expect("bare launch --cli")
            .command,
        Commands::Launch {
            port: None,
            config: None,
            app: None,
            print_env: false,
            after_exit: None,
            cli: true,
            args: Vec::new(),
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "launch",
            "--cli",
            "--port=4321",
            "--config=/tmp/c.json",
            "--app=/tmp/agy",
            "--print-env",
            "--",
            "--hub",
            "-p",
            "--help",
        ])
        .expect("launch --cli with flags and trailing args")
        .command,
        Commands::Launch {
            port: Some(4321),
            config: Some(PathBuf::from("/tmp/c.json")),
            app: Some(PathBuf::from("/tmp/agy")),
            print_env: true,
            after_exit: None,
            cli: true,
            args: vec![
                OsString::from("--hub"),
                OsString::from("-p"),
                OsString::from("--help"),
            ],
        }
    );

    assert!(
        Cli::try_parse_from(["agy-companion", "launch", "--cli", "--after-exit=4242"]).is_err(),
        "--cli and --after-exit must conflict"
    );
    assert!(
        Cli::try_parse_from(["agy-companion", "launch", "--", "--help"]).is_err(),
        "trailing args without --cli must be rejected"
    );
}

#[test]
fn ui_command_parses_flags_and_equals_forms() {
    assert_eq!(
        Cli::try_parse_from(["agy-companion", "ui"])
            .expect("bare ui")
            .command,
        Commands::Ui {
            port: None,
            config: None,
            no_open: false,
            no_start_proxy: false,
            detach: false,
            idle_shutdown_secs: None,
            internal_detach_child: false,
        }
    );

    assert_eq!(
        Cli::try_parse_from([
            "agy-companion",
            "ui",
            "--port=4567",
            "--config=/tmp/ui.json",
            "--no-open",
            "--no-start-proxy",
            "--detach",
            "--idle-shutdown-secs=900",
        ])
        .expect("ui full flags")
        .command,
        Commands::Ui {
            port: Some(4567),
            config: Some(PathBuf::from("/tmp/ui.json")),
            no_open: true,
            no_start_proxy: true,
            detach: true,
            idle_shutdown_secs: Some(900),
            internal_detach_child: false,
        }
    );

    assert!(
        Cli::try_parse_from(["agy-companion", "ui", "--detach", "--internal-detach-child"])
            .is_err(),
        "--detach and --internal-detach-child must conflict"
    );
}
