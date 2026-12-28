use std::io::Write;
use std::path::Path;

use companion_core::DEFAULT_LISTEN_PORT;
use companion_core::integration::IntegrationState;

use super::{InstallReport, UninstallReport};
use crate::CliError;

const ANSI_RESET: &str = "\x1b[0m";
const ANSI_BOLD: &str = "\x1b[1m";
const ANSI_DIM: &str = "\x1b[2m";
const ANSI_GREEN: &str = "\x1b[32m";
const ANSI_BOLD_GREEN: &str = "\x1b[1;32m";
const ANSI_YELLOW: &str = "\x1b[33m";
const ANSI_BOLD_YELLOW: &str = "\x1b[1;33m";
const ANSI_CYAN: &str = "\x1b[36m";
const ANSI_BOLD_CYAN: &str = "\x1b[1;36m";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputStyle {
    pub color: bool,
    pub unicode: bool,
}

impl OutputStyle {
    pub const fn plain() -> Self {
        Self {
            color: false,
            unicode: false,
        }
    }

    pub fn detect(is_tty: bool) -> Self {
        let env_str = |key: &str| std::env::var(key).ok();
        detect_output_style(
            is_tty,
            cfg!(windows),
            env_str("NO_COLOR").as_deref(),
            env_str("CLICOLOR_FORCE").as_deref(),
            env_str("FORCE_COLOR").as_deref(),
            env_str("TERM").as_deref(),
            env_str("WT_SESSION").as_deref(),
            env_str("TERM_PROGRAM").as_deref(),
            env_str("ANSICON").as_deref(),
            env_str("ConEmuANSI").as_deref(),
            env_str("LC_ALL").as_deref(),
            env_str("LC_CTYPE").as_deref(),
            env_str("LANG").as_deref(),
        )
    }
}

fn non_empty(val: Option<&str>) -> bool {
    val.is_some_and(|s| !s.is_empty())
}

fn is_force_color(val: Option<&str>) -> bool {
    val.is_some_and(|s| !s.is_empty() && s != "0")
}

#[allow(clippy::too_many_arguments)]
fn detect_output_style(
    is_tty: bool,
    is_windows: bool,
    no_color: Option<&str>,
    clicolor_force: Option<&str>,
    force_color: Option<&str>,
    term: Option<&str>,
    wt_session: Option<&str>,
    term_program: Option<&str>,
    ansicon: Option<&str>,
    conemu_ansi: Option<&str>,
    lc_all: Option<&str>,
    lc_ctype: Option<&str>,
    lang: Option<&str>,
) -> OutputStyle {
    let is_dumb = term.is_some_and(|t| t.eq_ignore_ascii_case("dumb"));
    if is_dumb {
        return OutputStyle::plain();
    }

    let disabled_by_no_color = non_empty(no_color);
    let forced = is_force_color(clicolor_force) || is_force_color(force_color);

    if is_windows {
        let modern_windows_term = non_empty(wt_session)
            || non_empty(term_program)
            || non_empty(ansicon)
            || conemu_ansi.is_some_and(|v| v.eq_ignore_ascii_case("on"))
            || non_empty(term);
        let color = !disabled_by_no_color && (forced || (is_tty && modern_windows_term));
        let unicode = modern_windows_term;
        return OutputStyle { color, unicode };
    }

    let color = !disabled_by_no_color && (forced || is_tty);
    let locale = lc_all
        .filter(|s| !s.is_empty())
        .or_else(|| lc_ctype.filter(|s| !s.is_empty()))
        .or_else(|| lang.filter(|s| !s.is_empty()));
    let unicode = match locale {
        Some(loc) => {
            let lower = loc.to_ascii_lowercase();
            lower.contains("utf-8") || lower.contains("utf8")
        }
        None => true,
    };

    OutputStyle { color, unicode }
}

fn paint(style: OutputStyle, code: &str, text: &str) -> String {
    if style.color {
        format!("{code}{text}{ANSI_RESET}")
    } else {
        text.to_string()
    }
}

fn shorten_home_path_with(
    path: &Path,
    home: Option<&Path>,
    sep: char,
    case_insensitive: bool,
) -> String {
    let raw = path.to_string_lossy();
    let Some(home) = home else {
        return raw.into_owned();
    };
    let home_raw = home.to_string_lossy();
    if home_raw.is_empty() {
        return raw.into_owned();
    }

    if !case_insensitive && let Ok(rel) = path.strip_prefix(home) {
        let rel_str = rel.to_string_lossy();
        if rel_str.is_empty() {
            return "~".to_string();
        }
        return format!("~{sep}{rel_str}");
    }

    let norm_path = raw.replace('\\', "/");
    let norm_home_owned = home_raw.replace('\\', "/");
    let norm_home = norm_home_owned.trim_end_matches('/');
    if norm_home.is_empty() {
        return raw.into_owned();
    }

    let matches_prefix = if case_insensitive {
        norm_path.len() >= norm_home.len()
            && norm_path.is_char_boundary(norm_home.len())
            && norm_path[..norm_home.len()].eq_ignore_ascii_case(norm_home)
    } else {
        norm_path.starts_with(norm_home)
    };

    if matches_prefix {
        let rest = &norm_path[norm_home.len()..];
        if rest.is_empty() {
            return "~".to_string();
        }
        if let Some(rel) = rest.strip_prefix('/') {
            if rel.is_empty() {
                return "~".to_string();
            }
            let rel_display = if sep == '\\' {
                rel.replace('/', "\\")
            } else {
                rel.to_string()
            };
            return format!("~{sep}{rel_display}");
        }
    }

    raw.into_owned()
}

pub(crate) fn shorten_home_path(path: &Path, home: Option<&Path>) -> String {
    shorten_home_path_with(path, home, std::path::MAIN_SEPARATOR, cfg!(windows))
}

fn format_integration_state(state: IntegrationState, style: OutputStyle) -> String {
    match state {
        IntegrationState::Active => paint(style, ANSI_GREEN, "active"),
        IntegrationState::Enabled => paint(style, ANSI_GREEN, "enabled"),
        IntegrationState::ManualRequired => paint(style, ANSI_YELLOW, "manual setup required"),
        IntegrationState::Disabled => paint(style, ANSI_DIM, "disabled"),
        IntegrationState::Unsupported => paint(style, ANSI_DIM, "unsupported"),
    }
}

fn write_kv<W: Write>(
    out: &mut W,
    style: OutputStyle,
    label: &str,
    value: &str,
) -> Result<(), CliError> {
    let padded = format!("{label:<10}");
    writeln!(out, "  {} {value}", paint(style, ANSI_DIM, &padded))?;
    Ok(())
}

pub(crate) fn format_install_report<W: Write>(
    report: &InstallReport,
    json: bool,
    style: OutputStyle,
    home: Option<&Path>,
    out: &mut W,
) -> Result<(), CliError> {
    if json {
        let json_out = serde_json::to_string_pretty(report)
            .map_err(|e| CliError::Serialization(e.to_string()))?;
        writeln!(out, "{json_out}")?;
        return Ok(());
    }

    let ok_mark = if style.unicode { "✓" } else { "OK" };
    let dot_mark = if style.unicode { "●" } else { "*" };
    let arrow_mark = if style.unicode { "▸" } else { ">" };
    let warn_mark = if style.unicode { "▲" } else { "!" };

    writeln!(
        out,
        "{} {} {} {}",
        paint(style, ANSI_BOLD_GREEN, ok_mark),
        paint(style, ANSI_BOLD, "Antigravity Companion"),
        paint(style, ANSI_DIM, &format!("v{}", report.version)),
        paint(style, ANSI_GREEN, "installed"),
    )?;
    writeln!(out)?;

    let url = format!("http://127.0.0.1:{}", report.listen_port);
    let auto_note = if report.port_auto_selected {
        format!(
            " {}",
            paint(
                style,
                ANSI_DIM,
                &format!("(auto-selected; default {DEFAULT_LISTEN_PORT} in use)"),
            )
        )
    } else {
        String::new()
    };

    let has_proxy_line =
        report.proxy_replaced || report.proxy_started || report.proxy_version.is_some();
    if has_proxy_line {
        let status = if report.proxy_replaced {
            "upgraded & running".to_string()
        } else if report.proxy_started {
            "running".to_string()
        } else {
            format!(
                "running v{}",
                report.proxy_version.as_deref().unwrap_or_default()
            )
        };
        let value = format!(
            "{} {status} {} {}{auto_note}",
            paint(style, ANSI_GREEN, dot_mark),
            paint(style, ANSI_DIM, "at"),
            paint(style, ANSI_CYAN, &url),
        );
        write_kv(out, style, "Proxy", &value)?;
    } else {
        let value = format!("{}{auto_note}", report.listen_port);
        write_kv(out, style, "Port", &value)?;
    }

    if let Some(ref integ) = report.launcher_integration {
        let state_label = format_integration_state(integ.state(), style);
        let value = if let Some(ref rc_path) = integ.rc_path {
            let short = shorten_home_path(rc_path, home);
            format!(
                "{state_label} {}",
                paint(style, ANSI_DIM, &format!("({short})"))
            )
        } else {
            state_label
        };
        write_kv(out, style, "Launcher", &value)?;
        if let Some(ref snippet) = integ.manual_snippet {
            writeln!(out, "  {}", paint(style, ANSI_DIM, "Manual RC snippet:"))?;
            writeln!(out, "{snippet}")?;
        }
    }

    if let Some(ref shortcut) = report.windows_shortcut {
        let short = shorten_home_path(shortcut, home);
        write_kv(out, style, "Shortcut", &paint(style, ANSI_DIM, &short))?;
    }

    let plugin_short = shorten_home_path(&report.plugin_dir, home);
    write_kv(out, style, "Plugin", &paint(style, ANSI_DIM, &plugin_short))?;

    let binary_short = shorten_home_path(&report.binary_path, home);
    write_kv(out, style, "Binary", &paint(style, ANSI_DIM, &binary_short))?;

    if let Some(ref link) = report.local_bin_symlink {
        let link_short = shorten_home_path(link, home);
        write_kv(out, style, "Symlink", &paint(style, ANSI_DIM, &link_short))?;
    }

    write_kv(
        out,
        style,
        "Channel",
        &paint(style, ANSI_DIM, &report.install_channel.to_string()),
    )?;

    writeln!(out)?;
    writeln!(
        out,
        "{} {}",
        paint(style, ANSI_BOLD_CYAN, arrow_mark),
        paint(style, ANSI_BOLD, "Next step"),
    )?;
    if cfg!(target_os = "macos") {
        let quit_key = paint(
            style,
            ANSI_BOLD_YELLOW,
            if style.unicode { "⌘Q" } else { "Cmd+Q" },
        );
        if report.antigravity_running {
            writeln!(
                out,
                "  Antigravity is running — quit completely ({quit_key}; closing the window is not enough) and reopen from Dock or Spotlight."
            )?;
        } else {
            writeln!(
                out,
                "  Open Antigravity from Dock or Spotlight (if it is running in the menu bar, quit completely with {quit_key} first)."
            )?;
        }
    } else if cfg!(windows) {
        writeln!(
            out,
            "  Quit Antigravity completely and launch {} from the Start Menu (or run {}).",
            paint(style, ANSI_BOLD, "'Antigravity (Companion)'"),
            paint(style, ANSI_CYAN, "agy-companion launch"),
        )?;
    } else {
        writeln!(
            out,
            "  Quit Antigravity completely and reopen it from your desktop launcher."
        )?;
    }

    if !report.warnings.is_empty() {
        writeln!(out)?;
        for warning in &report.warnings {
            writeln!(
                out,
                "{} {warning}",
                paint(style, ANSI_BOLD_YELLOW, &format!("{warn_mark} warning:")),
            )?;
        }
    }

    writeln!(out)?;
    writeln!(
        out,
        "{} {}",
        paint(style, ANSI_DIM, "Uninstall anytime:"),
        paint(style, ANSI_CYAN, &report.uninstall_command),
    )?;
    Ok(())
}

pub(crate) fn format_uninstall_report<W: Write>(
    report: &UninstallReport,
    json: bool,
    style: OutputStyle,
    home: Option<&Path>,
    out: &mut W,
) -> Result<(), CliError> {
    if json {
        let json_out = serde_json::to_string_pretty(report)
            .map_err(|e| CliError::Serialization(e.to_string()))?;
        writeln!(out, "{json_out}")?;
        return Ok(());
    }

    let ok_mark = if style.unicode { "✓" } else { "OK" };
    let arrow_mark = if style.unicode { "▸" } else { ">" };
    let warn_mark = if style.unicode { "▲" } else { "!" };

    if report.dry_run {
        writeln!(
            out,
            "{} {} {}",
            paint(style, ANSI_BOLD_YELLOW, arrow_mark),
            paint(style, ANSI_BOLD, "Dry run"),
            paint(style, ANSI_DIM, "(no files modified, no processes stopped)"),
        )?;
    } else {
        writeln!(
            out,
            "{} {} {}",
            paint(style, ANSI_BOLD_GREEN, ok_mark),
            paint(style, ANSI_BOLD, "Antigravity Companion"),
            paint(style, ANSI_GREEN, "uninstalled"),
        )?;
    }
    writeln!(out)?;

    let yn = |flag: bool| {
        if flag {
            paint(style, ANSI_GREEN, "yes")
        } else {
            paint(style, ANSI_DIM, "no")
        }
    };
    let write_row = |out: &mut W, label: &str, flag: bool| -> Result<(), CliError> {
        let padded = format!("{label:<16}");
        writeln!(out, "  {} {}", paint(style, ANSI_DIM, &padded), yn(flag))?;
        Ok(())
    };
    write_row(out, "Plugin removed", report.plugin_dir_removed)?;
    write_row(out, "env.sh removed", report.env_script_removed)?;
    write_row(out, "Proxy stopped", report.proxy_stopped)?;
    write_row(out, "Binary removed", report.binary_removed)?;

    if !report.preserved_paths.is_empty() {
        writeln!(
            out,
            "  {}",
            paint(
                style,
                ANSI_DIM,
                "Preserved (re-run with --purge to delete):"
            )
        )?;
        for path in &report.preserved_paths {
            let short = shorten_home_path(path, home);
            writeln!(out, "    {} {}", paint(style, ANSI_DIM, "-"), short)?;
        }
    }
    if !report.purged_paths.is_empty() {
        writeln!(out, "  {}", paint(style, ANSI_DIM, "Purged:"))?;
        for path in &report.purged_paths {
            let short = shorten_home_path(path, home);
            writeln!(out, "    {} {}", paint(style, ANSI_DIM, "-"), short)?;
        }
    }
    if !report.rc_manual_remaining.is_empty() {
        writeln!(
            out,
            "  {}",
            paint(
                style,
                ANSI_YELLOW,
                "Manual RC cleanup required (symlinked/read-only files):"
            )
        )?;
        for path in &report.rc_manual_remaining {
            let short = shorten_home_path(path, home);
            writeln!(out, "    {} {}", paint(style, ANSI_YELLOW, "-"), short)?;
        }
    }

    if !report.warnings.is_empty() {
        writeln!(out)?;
        for warning in &report.warnings {
            writeln!(
                out,
                "{} {warning}",
                paint(style, ANSI_BOLD_YELLOW, &format!("{warn_mark} warning:")),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
        format_uninstall_report(&report, false, OutputStyle::plain(), Some(home), &mut buf)
            .unwrap();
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
}
