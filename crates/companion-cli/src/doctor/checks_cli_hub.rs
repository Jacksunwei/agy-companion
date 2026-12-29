use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use companion_core::fs_safe::{self, DirChainStatus, PathLeafKind};
use companion_core::{AGY_SUMMARIES_DB_FILENAME, Config, ProxyHealthSummary, sanitize_base_url};
use companion_providers::LoopbackProxyClient;

#[cfg(unix)]
use crate::BINARY_NAME;
use crate::daemon::{PROXY_PID_FILENAME, read_proxy_pid, resolve_runtime_data_dir};
#[cfg(unix)]
use crate::install::AGYC_BINARY_NAME;
use crate::launch::{TargetOs, resolve_agy_cli_binary_with};

use super::{CheckStatus, DoctorCheck, DoctorEnv, DoctorOptions, EnvUrlState};

fn is_wsl_windows_exe(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let lower = raw.replace('\\', "/").to_ascii_lowercase();
    lower.starts_with("/mnt/") && lower.ends_with(".exe")
}

fn validate_app_data_dir_c5(dir: &Path, home_dir: Option<&Path>) -> Result<PathBuf, String> {
    if !dir.is_absolute() {
        return Err("ANTIGRAVITY_APP_DATA_DIR must be an absolute path".to_string());
    }
    if let Err(err) = fs_safe::validate_path(dir) {
        return Err(format!("ANTIGRAVITY_APP_DATA_DIR invalid: {err}"));
    }
    let norm = fs_safe::normalize_path(dir);
    if let Err(err) = fs_safe::inspect_existing_dir(&norm) {
        return Err(format!(
            "ANTIGRAVITY_APP_DATA_DIR '{}' failed C5 symlink check: {err}",
            norm.display()
        ));
    }
    if let Some(home) = home_dir
        && fs_safe::validate_path(home).is_ok()
    {
        let gemini_root = fs_safe::normalize_path(&home.join(".gemini"));
        if let Ok(rel) = norm.strip_prefix(&gemini_root) {
            let mut segs: Vec<String> = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::Normal(s) => {
                        let Some(text) = s.to_str() else {
                            return Err(
                                "ANTIGRAVITY_APP_DATA_DIR contains non-UTF-8 segment".to_string()
                            );
                        };
                        segs.push(text.to_owned());
                    }
                    _ => {
                        return Err(
                            "ANTIGRAVITY_APP_DATA_DIR contains invalid path segment".to_string()
                        );
                    }
                }
            }
            let seg_refs: Vec<&str> = segs.iter().map(String::as_str).collect();
            match fs_safe::inspect_gemini_dir_chain(home, &seg_refs) {
                Ok(DirChainStatus::SafeDir | DirChainStatus::Missing) => {}
                Ok(
                    DirChainStatus::Symlink { path, .. } | DirChainStatus::NotDirectory { path },
                ) => {
                    return Err(format!(
                        "ANTIGRAVITY_APP_DATA_DIR '{}' failed C5 symlink check at '{}'",
                        norm.display(),
                        path.display()
                    ));
                }
                Err(err) => {
                    return Err(format!(
                        "ANTIGRAVITY_APP_DATA_DIR '{}' check failed: {err}",
                        norm.display()
                    ));
                }
            }
        }
    }
    Ok(norm)
}

#[cfg(unix)]
fn check_unix_agyc_launcher(
    home: Option<&Path>,
    data_dir: Option<&Path>,
) -> (CheckStatus, String, bool) {
    let Some(home) = home else {
        return (
            CheckStatus::Info,
            "home directory unavailable; skipped agyc launcher check".to_string(),
            false,
        );
    };
    let agyc_path = home.join(".local").join("bin").join(AGYC_BINARY_NAME);
    match fs_safe::inspect_dir_chain(home, &[".local", "bin"]) {
        Ok(DirChainStatus::Missing) => (
            CheckStatus::Info,
            format!(
                "agyc launcher not installed at '{}' (run 'agy-companion install')",
                agyc_path.display()
            ),
            false,
        ),
        Ok(DirChainStatus::Symlink { path, .. } | DirChainStatus::NotDirectory { path }) => (
            CheckStatus::Warn,
            format!(
                "launcher directory '{}' failed C5 symlink check",
                path.display()
            ),
            false,
        ),
        Ok(DirChainStatus::SafeDir) => match fs_safe::inspect_leaf_kind(&agyc_path) {
            Ok(PathLeafKind::Symlink) => {
                let expected_bin = data_dir.map(|d| d.join("bin").join(BINARY_NAME));
                let owned = match expected_bin {
                    Some(ref stable) => crate::install::symlink_points_to_path(&agyc_path, stable),
                    None => std::fs::read_link(&agyc_path).is_ok_and(|target| {
                        target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == BINARY_NAME)
                    }),
                };
                if owned {
                    (
                        CheckStatus::Pass,
                        format!("agyc launcher symlinked at {}", agyc_path.display()),
                        true,
                    )
                } else {
                    (
                        CheckStatus::Warn,
                        format!(
                            "foreign symlink at '{}' (expected symlink to {BINARY_NAME})",
                            agyc_path.display()
                        ),
                        false,
                    )
                }
            }
            Ok(PathLeafKind::Missing) => (
                CheckStatus::Info,
                format!(
                    "agyc launcher not installed at '{}' (run 'agy-companion install')",
                    agyc_path.display()
                ),
                false,
            ),
            Ok(PathLeafKind::RegularFile | PathLeafKind::Directory | PathLeafKind::Other) => (
                CheckStatus::Warn,
                format!(
                    "non-symlink entry at '{}' prevents agyc launcher install",
                    agyc_path.display()
                ),
                false,
            ),
            Err(err) => (
                CheckStatus::Warn,
                format!("unable to inspect '{}': {err}", agyc_path.display()),
                false,
            ),
        },
        Err(err) => (
            CheckStatus::Warn,
            format!("unable to inspect ~/.local/bin: {err}"),
            false,
        ),
    }
}

fn check_windows_agyc_launcher(data_dir: Option<&Path>) -> (CheckStatus, String, bool) {
    let Some(data_dir) = data_dir else {
        return (
            CheckStatus::Info,
            "data directory unavailable; skipped agyc.exe launcher check".to_string(),
            false,
        );
    };
    let agyc_path = data_dir.join("bin").join("agyc.exe");
    match fs_safe::inspect_leaf_kind(&agyc_path) {
        Ok(PathLeafKind::RegularFile) => (
            CheckStatus::Pass,
            format!("agyc launcher installed at {}", agyc_path.display()),
            true,
        ),
        Ok(PathLeafKind::Missing) => (
            CheckStatus::Info,
            format!(
                "agyc launcher not installed at '{}' (run 'agy-companion install')",
                agyc_path.display()
            ),
            false,
        ),
        Ok(PathLeafKind::Symlink | PathLeafKind::Directory | PathLeafKind::Other) => (
            CheckStatus::Warn,
            format!(
                "unexpected non-regular entry at '{}' for agyc launcher",
                agyc_path.display()
            ),
            false,
        ),
        Err(err) => (
            CheckStatus::Warn,
            format!("unable to inspect '{}': {err}", agyc_path.display()),
            false,
        ),
    }
}

pub(super) struct CliHubCheckContext<'a> {
    pub(super) env: &'a DoctorEnv,
    pub(super) options: &'a DoctorOptions,
    pub(super) loaded_config: Option<&'a Config>,
    pub(super) target_port: u16,
    pub(super) proxy_summary: &'a ProxyHealthSummary,
    pub(super) base_url_matches_proxy: bool,
    pub(super) any_provider_configured: bool,
}

pub(super) async fn check_cli_hub_checks(
    ctx: CliHubCheckContext<'_>,
    checks: &mut Vec<DoctorCheck>,
) {
    let target_port = ctx.target_port;

    // 1. env_cloud_code_url
    let (cloud_code_matches_proxy, cc_status, cc_message) = match &ctx.env.cloud_code_url {
        EnvUrlState::Unset => (
            false,
            CheckStatus::Info,
            "CLOUD_CODE_URL is unset (set automatically by agyc and desktop login hook)"
                .to_string(),
        ),
        EnvUrlState::SetInvalidUtf8 => (
            false,
            CheckStatus::Warn,
            "CLOUD_CODE_URL is set (invalid UTF-8)".to_string(),
        ),
        EnvUrlState::Set(raw) => match sanitize_base_url(raw, target_port) {
            Some((sanitized, true)) => (
                true,
                CheckStatus::Pass,
                format!("CLOUD_CODE_URL targets local proxy ({sanitized})"),
            ),
            Some((sanitized, false)) => (
                false,
                CheckStatus::Warn,
                format!(
                    "CLOUD_CODE_URL ({sanitized}) does not target http://127.0.0.1:{target_port}"
                ),
            ),
            None => (
                false,
                CheckStatus::Warn,
                "CLOUD_CODE_URL is set but is not a valid http/https URL".to_string(),
            ),
        },
    };
    checks.push(DoctorCheck {
        name: "env_cloud_code_url".to_string(),
        status: cc_status,
        critical: false,
        message: cc_message,
    });

    // 2. cli_agy_binary (warns on WSL /mnt/<drive>/.../agy.exe)
    let (cli_agy_available, agy_bin_status, agy_bin_message) = match resolve_agy_cli_binary_with(
        None,
        &ctx.env.cli_discovery,
        ctx.env.target_os,
    ) {
        Ok(path) => {
            if ctx.env.is_wsl && is_wsl_windows_exe(&path) {
                (
                    false,
                    CheckStatus::Warn,
                    format!(
                        "resolved Windows agy binary under WSL ({}); install Linux 'agy' inside WSL for native agyc / Hybrid Mode",
                        path.display()
                    ),
                )
            } else {
                (
                    true,
                    CheckStatus::Pass,
                    format!("agy CLI binary found at {}", path.display()),
                )
            }
        }
        Err(_) => (
            false,
            CheckStatus::Info,
            "agy CLI binary not found on PATH (optional unless using agyc or agy --hub)"
                .to_string(),
        ),
    };
    checks.push(DoctorCheck {
        name: "cli_agy_binary".to_string(),
        status: agy_bin_status,
        critical: false,
        message: agy_bin_message,
    });

    // 3. cli_data_dir (C5-safe $ANTIGRAVITY_APP_DATA_DIR & ~/.gemini/antigravity-cli)
    let (cli_data_status, cli_data_message) = {
        let app_dir_res = ctx
            .env
            .app_data_dir
            .as_deref()
            .map(|d| validate_app_data_dir_c5(d, ctx.env.home_dir.as_deref()));
        match app_dir_res {
            Some(Err(err_msg)) => (CheckStatus::Warn, err_msg),
            _ => match ctx.env.home_dir.as_deref() {
                Some(home) => match fs_safe::inspect_gemini_dir_chain(home, &["antigravity-cli"]) {
                    Ok(
                        DirChainStatus::Symlink { path, .. }
                        | DirChainStatus::NotDirectory { path },
                    ) => (
                        CheckStatus::Warn,
                        format!("CLI data path '{}' failed C5 symlink check", path.display()),
                    ),
                    Ok(DirChainStatus::SafeDir) => {
                        let cli_dir = home.join(".gemini").join("antigravity-cli");
                        let db_path = cli_dir.join(AGY_SUMMARIES_DB_FILENAME);
                        let db_note = match fs_safe::inspect_regular_file_if_exists(&db_path, None)
                        {
                            Ok(Some(_)) => "conversation_summaries.db present",
                            Ok(None) => "conversation_summaries.db not created yet",
                            Err(_) => "conversation_summaries.db failed C5 regular-file check",
                        };
                        (
                            CheckStatus::Pass,
                            format!(
                                "CLI data directory is C5-safe ({}; {db_note})",
                                cli_dir.display()
                            ),
                        )
                    }
                    Ok(DirChainStatus::Missing) => {
                        if let Some(Ok(app_dir)) = app_dir_res {
                            (
                                CheckStatus::Pass,
                                format!(
                                    "ANTIGRAVITY_APP_DATA_DIR is C5-safe ({})",
                                    app_dir.display()
                                ),
                            )
                        } else {
                            (
                                    CheckStatus::Info,
                                    "~/.gemini/antigravity-cli not created yet (created on first agy CLI run)"
                                        .to_string(),
                                )
                        }
                    }
                    Err(err) => (
                        CheckStatus::Warn,
                        format!("failed inspecting ~/.gemini/antigravity-cli: {err}"),
                    ),
                },
                None => {
                    if let Some(Ok(app_dir)) = app_dir_res {
                        (
                            CheckStatus::Pass,
                            format!(
                                "ANTIGRAVITY_APP_DATA_DIR is C5-safe ({})",
                                app_dir.display()
                            ),
                        )
                    } else {
                        (
                            CheckStatus::Info,
                            "home directory unavailable; skipped ~/.gemini/antigravity-cli check"
                                .to_string(),
                        )
                    }
                }
            },
        }
    };
    checks.push(DoctorCheck {
        name: "cli_data_dir".to_string(),
        status: cli_data_status,
        critical: false,
        message: cli_data_message,
    });

    // 4. agyc_launcher
    let resolved_data_dir: Option<PathBuf> = ctx.env.data_dir_override.clone().or_else(|| {
        if !ctx.env.allow_process_runtime_data {
            return None;
        }
        let default_cfg = Config::default();
        let cfg_ref = ctx.loaded_config.unwrap_or(&default_cfg);
        resolve_runtime_data_dir(cfg_ref).ok()
    });
    let (agyc_status, agyc_message, agyc_installed) = match ctx.env.target_os {
        TargetOs::Windows => check_windows_agyc_launcher(resolved_data_dir.as_deref()),
        #[cfg(unix)]
        TargetOs::Macos | TargetOs::Linux => {
            check_unix_agyc_launcher(ctx.env.home_dir.as_deref(), resolved_data_dir.as_deref())
        }
        #[cfg(not(unix))]
        TargetOs::Macos | TargetOs::Linux => (
            CheckStatus::Info,
            "Unix agyc symlink check skipped on Windows".to_string(),
            false,
        ),
    };
    checks.push(DoctorCheck {
        name: "agyc_launcher".to_string(),
        status: agyc_status,
        critical: false,
        message: agyc_message,
    });

    // 5. proxy_watch_clients (GET /_internal/watch-pids)
    let (watch_status, watch_message) = if !ctx.proxy_summary.reachable {
        (
            CheckStatus::Skip,
            "skipped because proxy /health is unreachable".to_string(),
        )
    } else if let Some(ref runtime_dir) = resolved_data_dir {
        let pid_path = runtime_dir.join(PROXY_PID_FILENAME);
        match read_proxy_pid(&pid_path) {
            Ok(Some(info)) if info.control_token.is_some() => {
                let tok = info.control_token.as_ref().expect("checked is_some above");
                match LoopbackProxyClient::new(
                    ctx.options.health_timeout,
                    ctx.options.health_connect_timeout,
                ) {
                    Ok(client) => match client
                        .list_watch_pids(
                            target_port,
                            tok.expose(),
                            Some(ctx.options.health_timeout),
                        )
                        .await
                    {
                        Ok(resp) => {
                            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
                            for entry in &resp.entries {
                                let label = serde_json::to_value(entry.kind)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_string))
                                    .unwrap_or_else(|| "unknown".to_string());
                                *counts.entry(label).or_insert(0) += 1;
                            }
                            if resp.entries.is_empty() {
                                (
                                    CheckStatus::Info,
                                    "0 active watched clients registered on proxy".to_string(),
                                )
                            } else {
                                let breakdown = counts
                                    .into_iter()
                                    .map(|(k, n)| format!("{k}:{n}"))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                (
                                    CheckStatus::Pass,
                                    format!(
                                        "{} active watched client(s) ({breakdown})",
                                        resp.entries.len()
                                    ),
                                )
                            }
                        }
                        Err(err) => (
                            CheckStatus::Info,
                            format!("unable to query /_internal/watch-pids: {err}"),
                        ),
                    },
                    Err(err) => (
                        CheckStatus::Info,
                        format!("failed creating probe client for watch-pids: {err}"),
                    ),
                }
            }
            Ok(Some(_)) => (
                CheckStatus::Info,
                "proxy.pid has no control_token (legacy or standalone proxy)".to_string(),
            ),
            Ok(None) => (
                CheckStatus::Info,
                "proxy.pid absent (external or foreground serve proxy)".to_string(),
            ),
            Err(err) => (
                CheckStatus::Warn,
                format!("proxy.pid unreadable for watch-pids check: {err}"),
            ),
        }
    } else {
        (
            CheckStatus::Info,
            "runtime data directory unavailable; skipped /_internal/watch-pids check".to_string(),
        )
    };
    checks.push(DoctorCheck {
        name: "proxy_watch_clients".to_string(),
        status: watch_status,
        critical: false,
        message: watch_message,
    });

    // 6. hybrid_mode_readiness
    let (hybrid_status, hybrid_message) = if ctx.proxy_summary.reachable
        && cloud_code_matches_proxy
        && ctx.base_url_matches_proxy
    {
        (
            CheckStatus::Pass,
            format!(
                "Hybrid Mode active in shell (CLOUD_CODE_URL + GOOGLE_GEMINI_BASE_URL -> http://127.0.0.1:{target_port})"
            ),
        )
    } else if cloud_code_matches_proxy != ctx.base_url_matches_proxy {
        (
            CheckStatus::Warn,
            format!(
                "partial Hybrid Mode env detected (both CLOUD_CODE_URL and GOOGLE_GEMINI_BASE_URL must target http://127.0.0.1:{target_port}; run 'agyc' instead of exporting one manually)"
            ),
        )
    } else if ctx.proxy_summary.reachable && (cli_agy_available || agyc_installed) {
        if ctx.any_provider_configured {
            (
                CheckStatus::Pass,
                "ready for 'agyc' / 'agyc --hub' (proxy reachable and providers configured)"
                    .to_string(),
            )
        } else {
            (
                CheckStatus::Info,
                "proxy reachable for 'agyc' / 'agyc --hub'; run 'agy-companion ui' to configure a provider"
                    .to_string(),
            )
        }
    } else {
        (
            CheckStatus::Info,
            "run 'agy-companion install' and 'agyc' to use Hybrid Mode with agy CLI".to_string(),
        )
    };
    checks.push(DoctorCheck {
        name: "hybrid_mode_readiness".to_string(),
        status: hybrid_status,
        critical: false,
        message: hybrid_message,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_wsl_windows_exe_matches_mnt_drive_executables_only() {
        assert!(is_wsl_windows_exe(Path::new("/mnt/c/Users/dev/agy.exe")));
        assert!(is_wsl_windows_exe(Path::new("/MNT/D/Antigravity/AGY.EXE")));
        assert!(!is_wsl_windows_exe(Path::new("/usr/local/bin/agy")));
        assert!(!is_wsl_windows_exe(Path::new("/mnt/c/Users/dev/agy")));
    }
}
