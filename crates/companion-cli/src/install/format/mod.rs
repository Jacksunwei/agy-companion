use std::ffi::OsStr;
use std::fs;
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

fn is_dir_on_path_env(dir: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(path_var) = path_env else {
        return false;
    };
    let norm_dir = crate::normalized_metadata_path(dir);
    let canon_dir = fs::canonicalize(dir).ok();
    for entry in std::env::split_paths(path_var) {
        if entry.as_os_str().is_empty() {
            continue;
        }
        let norm_entry = crate::normalized_metadata_path(&entry);
        if cfg!(windows) {
            if norm_entry
                .to_string_lossy()
                .eq_ignore_ascii_case(&norm_dir.to_string_lossy())
            {
                return true;
            }
        } else if norm_entry == norm_dir {
            return true;
        }
        if let (Some(c_dir), Ok(c_entry)) = (&canon_dir, fs::canonicalize(&entry))
            && c_entry == *c_dir
        {
            return true;
        }
    }
    false
}

pub(crate) fn format_install_report<W: Write>(
    report: &InstallReport,
    json: bool,
    style: OutputStyle,
    home: Option<&Path>,
    out: &mut W,
) -> Result<(), CliError> {
    format_install_report_with_path(
        report,
        json,
        style,
        home,
        std::env::var_os("PATH").as_deref(),
        out,
    )
}

pub(crate) fn format_install_report_with_path<W: Write>(
    report: &InstallReport,
    json: bool,
    style: OutputStyle,
    home: Option<&Path>,
    path_env: Option<&OsStr>,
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

    if let Some(ref agyc) = report.agyc_launcher {
        let agyc_short = shorten_home_path(agyc, home);
        write_kv(out, style, "CLI", &paint(style, ANSI_DIM, &agyc_short))?;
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
    if report.agyc_launcher.is_some() {
        writeln!(
            out,
            "  For Antigravity CLI, run {} or {}.",
            paint(style, ANSI_CYAN, "agyc"),
            paint(style, ANSI_CYAN, "agyc --hub"),
        )?;
    } else {
        writeln!(
            out,
            "  For Antigravity CLI, run {} or {}.",
            paint(style, ANSI_CYAN, "agy-companion launch --cli"),
            paint(style, ANSI_CYAN, "agy-companion launch --cli -- --hub"),
        )?;
    }
    if let Some(launcher_dir) = report.agyc_launcher.as_deref().and_then(Path::parent)
        && !is_dir_on_path_env(launcher_dir, path_env)
    {
        if cfg!(windows) {
            let dir_short = shorten_home_path(launcher_dir, home);
            writeln!(
                out,
                "  Add {} to your User PATH (zero profile files modified) to run {} from any terminal.",
                paint(style, ANSI_CYAN, &dir_short),
                paint(style, ANSI_CYAN, "agyc"),
            )?;
        } else {
            let export_dir = match home {
                Some(h)
                    if crate::normalized_metadata_path(launcher_dir)
                        == crate::normalized_metadata_path(&h.join(".local").join("bin")) =>
                {
                    "$HOME/.local/bin".to_string()
                }
                _ => launcher_dir.to_string_lossy().into_owned(),
            };
            writeln!(
                out,
                "  {} is not on PATH (no shell files were modified); add it with:",
                paint(style, ANSI_DIM, &shorten_home_path(launcher_dir, home)),
            )?;
            writeln!(
                out,
                "    {}",
                paint(
                    style,
                    ANSI_CYAN,
                    &format!("export PATH=\"{export_dir}:$PATH\"")
                ),
            )?;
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
    if report.agyc_launcher_removed {
        write_row(out, "agyc removed", true)?;
    }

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
mod tests;
