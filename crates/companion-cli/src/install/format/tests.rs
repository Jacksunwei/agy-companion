use std::path::PathBuf;

use companion_core::InstallChannel;
use companion_core::integration::{IntegrationStatus, ShellKind};

use super::*;

fn tilde_path(parts: &[&str]) -> String {
    let sep = std::path::MAIN_SEPARATOR.to_string();
    format!("~{sep}{}", parts.join(&sep))
}

fn sample_install_report() -> InstallReport {
    InstallReport {
        ok: true,
        version: "1.1.0".to_string(),
        install_channel: InstallChannel::Npx,
        binary_path: PathBuf::from("/Users/alex/.local/share/agy-companion/bin/agy-companion"),
        local_bin_symlink: Some(PathBuf::from("/Users/alex/.local/bin/agy-companion")),
        agyc_launcher: None,
        plugin_dir: PathBuf::from("/Users/alex/.gemini/config/plugins/agy-companion"),
        listen_port: 24141,
        port_auto_selected: false,
        launcher_integration: Some(IntegrationStatus {
            state: IntegrationState::Enabled,
            enabled: true,
            hybrid_active: false,
            shell: Some(ShellKind::Zsh),
            rc_path: Some(PathBuf::from("/Users/alex/.zshrc")),
            env_script_path: None,
            binary_path: None,
            symlink_target: None,
            manual_snippet: None,
            message: None,
        }),
        windows_shortcut: None,
        proxy_started: true,
        proxy_replaced: false,
        proxy_version: Some("1.1.0".to_string()),
        antigravity_running: true,
        uninstall_command: "agy-companion uninstall".to_string(),
        warnings: Vec::new(),
    }
}

#[test]
fn detect_output_style_respects_tty_env_windows_and_locale() {
    let plain = OutputStyle::plain();
    // Non-TTY unix -> no color, unicode from locale.
    assert_eq!(
        detect_output_style(
            false,
            false,
            None,
            None,
            None,
            Some("xterm-256color"),
            None,
            None,
            None,
            None,
            Some("en_US.UTF-8"),
            None,
            None
        ),
        OutputStyle {
            color: false,
            unicode: true
        }
    );
    // Unix TTY -> color + unicode.
    assert_eq!(
        detect_output_style(
            true,
            false,
            None,
            None,
            None,
            Some("xterm-256color"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("en_US.UTF-8")
        ),
        OutputStyle {
            color: true,
            unicode: true
        }
    );
    // NO_COLOR disables color even with FORCE_COLOR.
    assert_eq!(
        detect_output_style(
            true,
            false,
            Some("1"),
            Some("1"),
            Some("1"),
            Some("xterm"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("en_US.UTF-8")
        ),
        OutputStyle {
            color: false,
            unicode: true
        }
    );
    // CLICOLOR_FORCE=1 enables color on non-TTY.
    assert_eq!(
        detect_output_style(
            false,
            false,
            None,
            Some("1"),
            None,
            Some("xterm"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("en_US.UTF-8")
        ),
        OutputStyle {
            color: true,
            unicode: true
        }
    );
    // FORCE_COLOR=1 enables color on non-TTY; FORCE_COLOR=0 does not.
    assert!(
        detect_output_style(
            false,
            false,
            None,
            None,
            Some("1"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None
        )
        .color
    );
    assert!(
        !detect_output_style(
            false,
            false,
            None,
            None,
            Some("0"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None
        )
        .color
    );
    // TERM=dumb disables color and unicode.
    assert_eq!(
        detect_output_style(
            true,
            false,
            None,
            Some("1"),
            None,
            Some("dumb"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("en_US.UTF-8")
        ),
        plain
    );
    // Linux C/POSIX locale falls back to ASCII.
    assert_eq!(
        detect_output_style(
            true,
            false,
            None,
            None,
            None,
            Some("xterm"),
            None,
            None,
            None,
            None,
            Some("C"),
            None,
            Some("en_US.UTF-8")
        ),
        OutputStyle {
            color: true,
            unicode: false
        }
    );
    // Windows Terminal & VS Code get color + unicode.
    assert_eq!(
        detect_output_style(
            true,
            true,
            None,
            None,
            None,
            None,
            Some("wt-123"),
            None,
            None,
            None,
            None,
            None,
            None
        ),
        OutputStyle {
            color: true,
            unicode: true
        }
    );
    assert_eq!(
        detect_output_style(
            true,
            true,
            None,
            None,
            None,
            None,
            None,
            Some("vscode"),
            None,
            None,
            None,
            None,
            None
        ),
        OutputStyle {
            color: true,
            unicode: true
        }
    );
    // Legacy Windows conhost/cmd falls back to no color + ASCII.
    assert_eq!(
        detect_output_style(
            true, true, None, None, None, None, None, None, None, None, None, None, None
        ),
        plain
    );
}

#[test]
fn shorten_home_path_handles_unix_and_windows_paths() {
    let unix_home = Path::new("/Users/alex");
    assert_eq!(
        shorten_home_path_with(Path::new("/Users/alex"), Some(unix_home), '/', false),
        "~"
    );
    assert_eq!(
        shorten_home_path_with(Path::new("/Users/alex/.zshrc"), Some(unix_home), '/', false),
        "~/.zshrc"
    );
    assert_eq!(
        shorten_home_path_with(
            Path::new("/Users/alexander/.zshrc"),
            Some(unix_home),
            '/',
            false
        ),
        "/Users/alexander/.zshrc"
    );
    assert_eq!(
        shorten_home_path_with(Path::new("/opt/bin/agy"), Some(unix_home), '/', false),
        "/opt/bin/agy"
    );

    let win_home = Path::new("C:\\Users\\Alex");
    assert_eq!(
        shorten_home_path_with(
            Path::new("c:\\users\\alex/.gemini/config/plugins/agy-companion"),
            Some(win_home),
            '\\',
            true
        ),
        "~\\.gemini\\config\\plugins\\agy-companion"
    );
}

#[test]
fn format_install_report_plain_and_colored_and_json() {
    let home = Path::new("/Users/alex");
    let report = sample_install_report();

    let mut plain_buf = Vec::new();
    format_install_report(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        &mut plain_buf,
    )
    .unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains("\x1b["));
    assert!(plain.contains("OK Antigravity Companion v1.1.0 installed"));
    assert!(plain.contains("Proxy      * running at http://127.0.0.1:24141"));
    assert!(plain.contains(&format!("Launcher   enabled ({})", tilde_path(&[".zshrc"]))));
    assert!(plain.contains(&format!(
        "Plugin     {}",
        tilde_path(&[".gemini", "config", "plugins", "agy-companion"])
    )));
    assert!(plain.contains("> Next step"));
    assert!(plain.contains("Uninstall anytime: agy-companion uninstall"));

    let mut color_buf = Vec::new();
    format_install_report(
        &report,
        false,
        OutputStyle {
            color: true,
            unicode: true,
        },
        Some(home),
        &mut color_buf,
    )
    .unwrap();
    let colored = String::from_utf8(color_buf).unwrap();
    assert!(colored.contains("\x1b[1;32m✓\x1b[0m"));
    assert!(colored.contains("\x1b[32m●\x1b[0m"));
    assert!(colored.contains("\x1b[36mhttp://127.0.0.1:24141\x1b[0m"));
    assert!(colored.contains("\x1b[1;36m▸\x1b[0m"));

    let mut json_buf = Vec::new();
    format_install_report(
        &report,
        true,
        OutputStyle {
            color: true,
            unicode: true,
        },
        Some(home),
        &mut json_buf,
    )
    .unwrap();
    let json_out = String::from_utf8(json_buf).unwrap();
    assert!(!json_out.contains("\x1b["));
    let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(parsed["ok"], true);
}

#[test]
fn format_install_report_covers_proxy_variants_manual_launcher_and_warnings() {
    let home = Path::new("/Users/alex");
    let mut report = sample_install_report();
    report.proxy_started = false;
    report.proxy_replaced = true;
    report.port_auto_selected = true;
    report.listen_port = 24142;
    report.warnings.push("sample warning".to_string());
    report.launcher_integration = Some(IntegrationStatus {
        state: IntegrationState::ManualRequired,
        enabled: false,
        hybrid_active: false,
        shell: Some(ShellKind::Zsh),
        rc_path: Some(PathBuf::from("/Users/alex/.zshrc")),
        env_script_path: None,
        binary_path: None,
        symlink_target: None,
        manual_snippet: Some("source ~/.local/share/agy-companion/env.sh".to_string()),
        message: None,
    });

    let mut buf = Vec::new();
    format_install_report(&report, false, OutputStyle::plain(), Some(home), &mut buf).unwrap();
    let out = String::from_utf8(buf).unwrap();
    assert!(out.contains("upgraded & running at http://127.0.0.1:24142"));
    assert!(out.contains("(auto-selected; default 24141 in use)"));
    assert!(out.contains(&format!(
        "manual setup required ({})",
        tilde_path(&[".zshrc"])
    )));
    assert!(!out.contains("ManualRequired"));
    assert!(out.contains("source ~/.local/share/agy-companion/env.sh"));
    assert!(out.contains("! warning: sample warning"));

    report.proxy_replaced = false;
    report.proxy_version = None;
    let mut no_proxy_buf = Vec::new();
    format_install_report(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        &mut no_proxy_buf,
    )
    .unwrap();
    let no_proxy_out = String::from_utf8(no_proxy_buf).unwrap();
    assert!(no_proxy_out.contains("Port       24142"));
    assert!(!no_proxy_out.contains("Proxy      "));
}

#[test]
fn format_uninstall_report_plain_colored_dry_run_and_json() {
    let home = Path::new("/Users/alex");
    let report = UninstallReport {
        ok: true,
        dry_run: true,
        purge: false,
        rc_modified: Vec::new(),
        rc_deleted: Vec::new(),
        rc_manual_remaining: vec![PathBuf::from("/Users/alex/.zshrc")],
        env_script_removed: true,
        plugin_dir_removed: true,
        proxy_stopped: false,
        proxy_pid: None,
        binary_removed: true,
        local_bin_symlink_removed: false,
        agyc_launcher_removed: false,
        windows_shortcut_removed: false,
        purged_paths: vec![PathBuf::from(
            "/Users/alex/.local/share/agy-companion/proxy.log",
        )],
        preserved_paths: vec![PathBuf::from(
            "/Users/alex/.config/agy-companion/config.json",
        )],
        warnings: vec!["could not stop pid".to_string()],
    };

    let mut buf = Vec::new();
    format_uninstall_report(&report, false, OutputStyle::plain(), Some(home), &mut buf).unwrap();
    let out = String::from_utf8(buf).unwrap();
    assert!(!out.contains("\x1b["));
    assert!(out.contains("> Dry run (no files modified, no processes stopped)"));
    assert!(out.contains("Plugin removed   yes"));
    assert!(out.contains("Proxy stopped    no"));
    assert!(out.contains(&format!(
        "- {}",
        tilde_path(&[".config", "agy-companion", "config.json"])
    )));
    assert!(out.contains(&format!(
        "- {}",
        tilde_path(&[".local", "share", "agy-companion", "proxy.log"])
    )));
    assert!(out.contains(&format!("- {}", tilde_path(&[".zshrc"]))));
    assert!(out.contains("! warning: could not stop pid"));

    let mut color_buf = Vec::new();
    format_uninstall_report(
        &report,
        false,
        OutputStyle {
            color: true,
            unicode: true,
        },
        Some(home),
        &mut color_buf,
    )
    .unwrap();
    let colored = String::from_utf8(color_buf).unwrap();
    assert!(colored.contains("\x1b[1;33m▸\x1b[0m"));
    assert!(colored.contains("\x1b[32myes\x1b[0m"));

    let mut json_buf = Vec::new();
    format_uninstall_report(
        &report,
        true,
        OutputStyle {
            color: true,
            unicode: true,
        },
        Some(home),
        &mut json_buf,
    )
    .unwrap();
    assert!(!String::from_utf8(json_buf).unwrap().contains("\x1b["));
}

#[test]
fn format_install_report_shows_agyc_cli_next_step_and_path_hint_when_missing() {
    let home = Path::new("/Users/alex");
    let mut report = sample_install_report();
    report.agyc_launcher = Some(PathBuf::from("/Users/alex/.local/bin/agyc"));

    // 1. Not on PATH -> emits CLI row, agyc / agyc --hub guidance, and non-invasive PATH hint.
    let mut missing_path_buf = Vec::new();
    format_install_report_with_path(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        Some(OsStr::new("/usr/bin:/bin")),
        &mut missing_path_buf,
    )
    .unwrap();
    let out_missing = String::from_utf8(missing_path_buf).unwrap();
    assert!(out_missing.contains(&format!(
        "CLI        {}",
        tilde_path(&[".local", "bin", "agyc"])
    )));
    assert!(out_missing.contains("For Antigravity CLI, run agyc or agyc --hub."));
    #[cfg(not(windows))]
    assert!(out_missing.contains("export PATH=\"$HOME/.local/bin:$PATH\""));
    #[cfg(windows)]
    assert!(out_missing.contains("Add ") && out_missing.contains("User PATH"));

    // 2. Launcher dir already on PATH -> keeps CLI row and agyc guidance, omits PATH hint.
    let on_path = std::env::join_paths([
        home.join(".local").join("bin"),
        std::path::PathBuf::from("/usr/bin"),
    ])
    .unwrap();
    let mut on_path_buf = Vec::new();
    format_install_report_with_path(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        Some(on_path.as_os_str()),
        &mut on_path_buf,
    )
    .unwrap();
    let out_present = String::from_utf8(on_path_buf).unwrap();
    assert!(out_present.contains(&format!(
        "CLI        {}",
        tilde_path(&[".local", "bin", "agyc"])
    )));
    assert!(out_present.contains("For Antigravity CLI, run agyc or agyc --hub."));
    assert!(!out_present.contains("export PATH="));
    assert!(!out_present.contains("User PATH"));
}

#[test]
fn format_uninstall_report_shows_agyc_removed_row_only_when_true() {
    let home = Path::new("/Users/alex");
    let mut report = UninstallReport {
        ok: true,
        dry_run: false,
        purge: false,
        rc_modified: Vec::new(),
        rc_deleted: Vec::new(),
        rc_manual_remaining: Vec::new(),
        env_script_removed: false,
        plugin_dir_removed: true,
        proxy_stopped: false,
        proxy_pid: None,
        binary_removed: true,
        local_bin_symlink_removed: true,
        agyc_launcher_removed: true,
        windows_shortcut_removed: false,
        purged_paths: Vec::new(),
        preserved_paths: Vec::new(),
        warnings: Vec::new(),
    };

    let mut buf_true = Vec::new();
    format_uninstall_report(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        &mut buf_true,
    )
    .unwrap();
    let out_true = String::from_utf8(buf_true).unwrap();
    assert!(out_true.contains("agyc removed     yes"));

    report.agyc_launcher_removed = false;
    let mut buf_false = Vec::new();
    format_uninstall_report(
        &report,
        false,
        OutputStyle::plain(),
        Some(home),
        &mut buf_false,
    )
    .unwrap();
    let out_false = String::from_utf8(buf_false).unwrap();
    assert!(!out_false.contains("agyc removed"));
}
