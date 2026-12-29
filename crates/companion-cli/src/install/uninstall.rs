use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use companion_core::Config;
use companion_core::fs_safe::{FsError, PathLeafKind, inspect_leaf_kind, unlink_symlink};
#[cfg(any(windows, test))]
use companion_core::fs_safe::{
    inspect_regular_file_if_exists, rename_with_retry, unique_temp_suffix,
};
use companion_providers::LoopbackProxyClient;

#[cfg(unix)]
use super::bundle::symlink_points_to_path;
use super::bundle::{AGYC_BINARY_NAME, PLUGIN_DIR_NAME, STABLE_BIN_NAME, is_companion_plugin_dir};
use super::format::{OutputStyle, format_uninstall_report};
#[cfg(unix)]
use super::safety::inspect_non_symlink_rel_chain;
use super::safety::{
    ExistingDirSafety, deduplicate_paths, inspect_config_dir, inspect_data_dir,
    inspect_existing_dir, inspect_gemini_subpath_chain, remove_dir_if_non_symlink,
    remove_regular_file_if_present, resolve_home_dir, resolve_plugins_root, usage_dir_under_dir,
};
#[cfg(windows)]
use super::windows::remove_windows_start_menu_shortcut;
#[cfg(windows)]
use super::windows_plugin::{
    WindowsPluginUninstallStep3, finalize_plugin_dir_cleanup_windows,
    uninstall_plugin_dir_step3_windows,
};
use super::{
    INSTALL_HEALTH_PROBE_TIMEOUT, UninstallOptions, UninstallReport, is_versioned_bin_subdir_name,
    remove_versioned_bin_subdir_best_effort,
};
use crate::daemon::{
    PROXY_LOG_FILENAME, PROXY_LOG_ROTATED_FILENAME, PROXY_PID_FILENAME, resolve_runtime_data_dir,
};
use crate::process::{
    parse_mcp_pid_filename, snapshot_watched_process, stop_mcp_from_pid_dirs,
    stop_proxy_from_pid_files,
};
use crate::serve::mcp_bridge::{MCP_BRIDGE_FILENAME, read_mcp_bridge};
use crate::sidecar_ui::ls_snapshot::{
    cleanup_stale_sidecar_snapshot_files, parse_sidecar_snapshot_filename_pid,
};
use crate::{
    BINARY_NAME, CliError, load_config_checked, normalized_metadata_path, resolve_cli_config_path,
};

const PURGED_RUNTIME_FILENAMES: &[&str] = &[
    PROXY_LOG_FILENAME,
    PROXY_LOG_ROTATED_FILENAME,
    MCP_BRIDGE_FILENAME,
    companion_core::UPDATE_STATE_FILENAME,
    companion_core::UPDATE_STATE_LOCK_FILENAME,
    companion_core::UPDATE_CHECK_LOCK_FILENAME,
    crate::update_manager::UPGRADE_LOCK_FILENAME,
    crate::update_manager::UPGRADE_LOG_FILENAME,
    crate::reopen::REOPEN_LOCK_FILENAME,
];

fn safe_runtime_dir_candidates(
    runtime_data_dir: &Path,
    runtime_data_dir_safety: ExistingDirSafety,
    data_dir: &Path,
    data_dir_safety: ExistingDirSafety,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if runtime_data_dir_safety == ExistingDirSafety::SafeDir {
        dirs.push(runtime_data_dir.to_path_buf());
    }
    if data_dir_safety == ExistingDirSafety::SafeDir {
        dirs.push(data_dir.to_path_buf());
    }
    deduplicate_paths(dirs)
}

fn cancel_pending_reopen_in_dirs<F: FnMut(&Path)>(
    dirs: &[PathBuf],
    dry_run: bool,
    mut cancel_fn: F,
) {
    if dry_run {
        return;
    }
    for dir in dirs {
        cancel_fn(dir);
    }
}

fn purge_runtime_files_in_dirs(
    dirs: &[PathBuf],
    dry_run: bool,
    warnings: &mut Vec<String>,
    purged_paths: &mut Vec<PathBuf>,
) -> Result<(), CliError> {
    for dir in dirs {
        for fname in PURGED_RUNTIME_FILENAMES {
            let state_or_log_path = dir.join(fname);
            if remove_regular_file_if_present(&state_or_log_path, dry_run, warnings)? {
                purged_paths.push(state_or_log_path);
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            let mut dynamic_paths: Vec<PathBuf> = Vec::new();
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(name_str) = file_name.to_str() else {
                    continue;
                };
                if parse_sidecar_snapshot_filename_pid(name_str).is_some()
                    || parse_mcp_pid_filename(name_str).is_some()
                {
                    dynamic_paths.push(entry.path());
                }
            }
            dynamic_paths.sort();
            for path in dynamic_paths {
                if remove_regular_file_if_present(&path, dry_run, warnings)? {
                    purged_paths.push(path);
                }
            }
        }
    }
    Ok(())
}

fn cleanup_stale_discovery_files_in_dirs(
    dirs: &[PathBuf],
    proxy_stopped: bool,
    warnings: &mut Vec<String>,
) -> Result<(), CliError> {
    for dir in dirs {
        let bridge_path = dir.join(MCP_BRIDGE_FILENAME);
        let should_remove_bridge = match read_mcp_bridge(&bridge_path) {
            Ok(Some(info)) => proxy_stopped || snapshot_watched_process(info.pid).is_none(),
            Ok(None) => false,
            Err(_) => false,
        };
        if should_remove_bridge {
            let _ = remove_regular_file_if_present(&bridge_path, false, warnings)?;
        }
        cleanup_stale_sidecar_snapshot_files(dir);
    }
    Ok(())
}

fn cleanup_versioned_bin_dirs(bin_dir: &Path, dry_run: bool, warnings: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut old_bins: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if meta.file_type().is_dir() && is_versioned_bin_subdir_name(name) {
            subdirs.push(path);
        } else if meta.file_type().is_file()
            && (name.starts_with(&format!(".{BINARY_NAME}.old."))
                || name.starts_with(&format!("{BINARY_NAME}.old."))
                || name.starts_with(".agyc.old.")
                || name.starts_with("agyc.old."))
        {
            old_bins.push(path);
        }
    }
    subdirs.sort();
    for subdir in subdirs {
        remove_versioned_bin_subdir_best_effort(&subdir, dry_run, warnings);
    }
    if !dry_run {
        for old_bin in old_bins {
            let _ = fs::remove_file(old_bin);
        }
    }
}

#[cfg(unix)]
fn remove_owned_local_bin_symlink(
    local_bin_dir: &Path,
    link_name: &str,
    stable_bin: &Path,
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CliError> {
    let local_bin_link = local_bin_dir.join(link_name);
    match inspect_leaf_kind(&local_bin_link) {
        Ok(PathLeafKind::Symlink) => {
            if symlink_points_to_path(&local_bin_link, stable_bin) {
                if !dry_run {
                    fs::remove_file(&local_bin_link)?;
                }
                Ok(true)
            } else {
                warnings.push(format!(
                    "preserving foreign symlink '{}'",
                    local_bin_link.display()
                ));
                Ok(false)
            }
        }
        Ok(PathLeafKind::RegularFile | PathLeafKind::Directory | PathLeafKind::Other) => {
            warnings.push(format!(
                "preserving non-symlink file '{}'",
                local_bin_link.display()
            ));
            Ok(false)
        }
        Ok(PathLeafKind::Missing) => Ok(false),
        Err(err) => {
            warnings.push(format!(
                "failed inspecting '{}': {err}",
                local_bin_link.display()
            ));
            Ok(false)
        }
    }
}

#[cfg(unix)]
pub(super) fn remove_owned_local_bin_symlinks(
    home: &Path,
    stable_bin: &Path,
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> Result<(bool, bool), CliError> {
    if inspect_non_symlink_rel_chain(home, &[".local", "bin"], "local bin directory", warnings)?
        != ExistingDirSafety::SafeDir
    {
        return Ok((false, false));
    }
    let local_bin_dir = home.join(".local").join("bin");
    let companion_removed =
        remove_owned_local_bin_symlink(&local_bin_dir, BINARY_NAME, stable_bin, dry_run, warnings)?;
    let agyc_removed = remove_owned_local_bin_symlink(
        &local_bin_dir,
        AGYC_BINARY_NAME,
        stable_bin,
        dry_run,
        warnings,
    )?;
    Ok((companion_removed, agyc_removed))
}

#[cfg(any(windows, test))]
pub(super) fn remove_windows_bin_with_locked_fallback(
    bin_dir: &Path,
    target_bin: &Path,
    old_stem: &str,
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CliError> {
    match inspect_regular_file_if_exists(target_bin, None) {
        Ok(Some(_)) => {
            if dry_run {
                Ok(true)
            } else if let Err(rm_err) = fs::remove_file(target_bin) {
                let renamed = bin_dir.join(format!(".{old_stem}.old.{}.exe", unique_temp_suffix()));
                if rename_with_retry(target_bin, &renamed).is_ok() {
                    Ok(true)
                } else {
                    warnings.push(format!(
                        "could not remove running binary '{}': {rm_err}",
                        target_bin.display()
                    ));
                    Ok(false)
                }
            } else {
                Ok(true)
            }
        }
        Ok(None) | Err(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. }) => {
            Ok(false)
        }
        Err(FsError::Io { source, .. }) => Err(CliError::Io(source)),
        Err(err) => Err(CliError::from(err)),
    }
}

pub async fn run_uninstall<W: Write>(opts: UninstallOptions, out: &mut W) -> Result<(), CliError> {
    let mut warnings: Vec<String> = Vec::new();

    // 1. Validate inputs fail-closed before touching anything.
    let home = resolve_home_dir()?;
    let plugins_root = resolve_plugins_root(opts.plugins_dir.as_deref())?;
    let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

    let config_path = resolve_cli_config_path(opts.config.as_deref())?;
    let norm_config_path = normalized_metadata_path(&config_path);
    let data_dir = companion_core::default_data_dir()?;
    let data_dir_safety = inspect_data_dir(&home, &data_dir, &mut warnings)?;
    let config_dir_safety = inspect_config_dir(&home, &norm_config_path, &mut warnings)?;

    let config = if config_dir_safety == ExistingDirSafety::SafeDir {
        match load_config_checked(&config_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                warnings.push(format!(
                    "could not load config '{}' ({err}); continuing uninstall with defaults",
                    config_path.display()
                ));
                Config::default()
            }
        }
    } else {
        Config::default()
    };
    let runtime_data_dir = resolve_runtime_data_dir(&config).unwrap_or_else(|_| data_dir.clone());
    let runtime_differs =
        normalized_metadata_path(&runtime_data_dir) != normalized_metadata_path(&data_dir);
    let runtime_data_dir_safety = if !runtime_differs {
        data_dir_safety
    } else if data_dir_safety == ExistingDirSafety::Unsafe
        && usage_dir_under_dir(&runtime_data_dir, &data_dir)
    {
        ExistingDirSafety::Unsafe
    } else {
        inspect_existing_dir(&runtime_data_dir, "runtime data directory", &mut warnings)?
    };

    // Step 1: Strip ALL known shell RC files (Unix).
    #[cfg(not(windows))]
    let (rc_modified, rc_deleted, rc_manual_remaining) = {
        let zdotdir = std::env::var_os("ZDOTDIR")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        match companion_core::integration::strip_all_known_rc_files(
            &home,
            zdotdir.as_deref(),
            xdg_config_home.as_deref(),
            opts.dry_run,
        ) {
            Ok(strip) => (
                strip.modified_files,
                strip.deleted_files,
                strip.skipped_manual_files,
            ),
            Err(err) => {
                warnings.push(format!("shell RC cleanup warning: {err}"));
                (Vec::new(), Vec::new(), Vec::new())
            }
        }
    };
    #[cfg(windows)]
    let (rc_modified, rc_deleted, rc_manual_remaining): (
        Vec<PathBuf>,
        Vec<PathBuf>,
        Vec<PathBuf>,
    ) = (Vec::new(), Vec::new(), Vec::new());

    // Step 2: Remove owned env.sh (instant global neutralization even on read-only/Nix RCs).
    let env_script = data_dir.join(companion_core::integration::ENV_SCRIPT_FILENAME);
    let env_script_removed = if data_dir_safety == ExistingDirSafety::SafeDir {
        remove_regular_file_if_present(&env_script, opts.dry_run, &mut warnings)?
    } else {
        false
    };

    // Step 3: CRITICAL ORDER — delete plugin dir BEFORE stopping proxy to beat SidecarManager respawn race.
    // Never traverse a symlinked or non-directory plugins_root (applies to both normal and --dry-run).
    let mut plugin_dir_removed = false;
    #[cfg(windows)]
    let mut pending_plugin_dir_cleanup = false;
    let default_plugins_under_home = home.join(".gemini").join("config").join("plugins");
    let plugins_root_safe = if opts.plugins_dir.is_none()
        && normalized_metadata_path(&plugins_root)
            == normalized_metadata_path(&default_plugins_under_home)
    {
        inspect_gemini_subpath_chain(&home, &["config", "plugins"], "plugins root", &mut warnings)?
            == ExistingDirSafety::SafeDir
    } else {
        inspect_existing_dir(&plugins_root, "plugins root", &mut warnings)?
            == ExistingDirSafety::SafeDir
    };
    if plugins_root_safe {
        match inspect_leaf_kind(&plugin_target) {
            Ok(PathLeafKind::Symlink) => {
                // Unlink symlink ONLY; never delete the symlink target directory.
                if !opts.dry_run {
                    unlink_symlink(&plugin_target)?;
                }
                plugin_dir_removed = true;
            }
            Ok(PathLeafKind::Directory) => match is_companion_plugin_dir(&plugin_target) {
                Ok(true) => {
                    #[cfg(not(windows))]
                    {
                        if !opts.dry_run {
                            fs::remove_dir_all(&plugin_target)?;
                        }
                        plugin_dir_removed = true;
                    }
                    #[cfg(windows)]
                    {
                        if opts.dry_run {
                            plugin_dir_removed = true;
                        } else {
                            match uninstall_plugin_dir_step3_windows(&plugin_target)? {
                                WindowsPluginUninstallStep3::Removed => {
                                    plugin_dir_removed = true;
                                }
                                WindowsPluginUninstallStep3::PendingLockedDir => {
                                    pending_plugin_dir_cleanup = true;
                                }
                            }
                        }
                    }
                }
                Ok(false) => {
                    warnings.push(format!(
                        "refusing to remove plugin directory '{}': missing or non-companion plugin.json",
                        plugin_target.display()
                    ));
                }
                Err(err) => {
                    warnings.push(format!(
                        "refusing to remove plugin directory '{}': {err}",
                        plugin_target.display()
                    ));
                }
            },
            Ok(PathLeafKind::RegularFile | PathLeafKind::Other) => {
                warnings.push(format!(
                    "refusing to remove non-directory plugin path '{}'",
                    plugin_target.display()
                ));
            }
            Ok(PathLeafKind::Missing) => {}
            Err(FsError::Io { source, .. }) => return Err(CliError::Io(source)),
            Err(err) => return Err(CliError::from(err)),
        }
    }

    // Step 4: Stop verified companion proxy via 4-layer zero-unsafe PID check, cancel any pending
    // reopen helper in safe runtime/data dirs, + remove Windows .lnk.
    let mut pid_paths = Vec::new();
    if runtime_data_dir_safety == ExistingDirSafety::SafeDir {
        pid_paths.push(runtime_data_dir.join(PROXY_PID_FILENAME));
    }
    if data_dir_safety == ExistingDirSafety::SafeDir {
        pid_paths.push(data_dir.join(PROXY_PID_FILENAME));
    }
    let pid_candidates = deduplicate_paths(pid_paths);
    let (proxy_stopped, proxy_pid) = if pid_candidates
        .iter()
        .any(|p| !matches!(inspect_leaf_kind(p), Ok(PathLeafKind::Missing)))
    {
        let probe =
            LoopbackProxyClient::new(INSTALL_HEALTH_PROBE_TIMEOUT, INSTALL_HEALTH_PROBE_TIMEOUT)?;
        stop_proxy_from_pid_files(&probe, &pid_candidates, None, opts.dry_run, &mut warnings).await
    } else {
        (false, None)
    };
    let reopen_dirs = safe_runtime_dir_candidates(
        &runtime_data_dir,
        runtime_data_dir_safety,
        &data_dir,
        data_dir_safety,
    );
    if !reopen_dirs.is_empty() {
        let _ = stop_mcp_from_pid_dirs(&reopen_dirs, opts.dry_run, &mut warnings).await;
        if !opts.dry_run && !opts.purge {
            cleanup_stale_discovery_files_in_dirs(&reopen_dirs, proxy_stopped, &mut warnings)?;
        }
    }
    if !opts.dry_run && !reopen_dirs.is_empty() {
        let _ = tokio::task::spawn_blocking(move || {
            cancel_pending_reopen_in_dirs(&reopen_dirs, false, |dir| {
                crate::reopen::cancel_pending_reopen_in_dir(dir);
            });
        })
        .await;
    }

    #[cfg(windows)]
    let windows_shortcut_removed = remove_windows_start_menu_shortcut(opts.dry_run, &mut warnings)?;
    #[cfg(not(windows))]
    let windows_shortcut_removed = false;

    #[cfg(windows)]
    if pending_plugin_dir_cleanup {
        plugin_dir_removed = finalize_plugin_dir_cleanup_windows(&plugin_target, &mut warnings)?;
    }

    // Step 5: Validate bin_dir before checking ~/.local/bin/agy-companion symlink ownership
    // (macOS /var -> /private/var canonicalization needs stable_bin to still exist) or deleting
    // stable_bin / .version / bin_dir.
    let bin_dir = data_dir.join("bin");
    let stable_bin = bin_dir.join(STABLE_BIN_NAME);
    let version_file = bin_dir.join(".version");
    let bin_dir_safety = match data_dir_safety {
        ExistingDirSafety::SafeDir => {
            inspect_existing_dir(&bin_dir, "bin directory", &mut warnings)?
        }
        ExistingDirSafety::NotFound => ExistingDirSafety::NotFound,
        ExistingDirSafety::Unsafe => ExistingDirSafety::Unsafe,
    };

    #[cfg(unix)]
    let (local_bin_symlink_removed, unix_agyc_removed) =
        if bin_dir_safety == ExistingDirSafety::Unsafe {
            (false, false)
        } else {
            remove_owned_local_bin_symlinks(&home, &stable_bin, opts.dry_run, &mut warnings)?
        };
    #[cfg(not(unix))]
    let (local_bin_symlink_removed, unix_agyc_removed) = (false, false);

    #[cfg(not(windows))]
    let (binary_removed, agyc_launcher_removed) = {
        let bin_removed = if bin_dir_safety == ExistingDirSafety::SafeDir {
            remove_regular_file_if_present(&stable_bin, opts.dry_run, &mut warnings)?
        } else {
            false
        };
        (bin_removed, unix_agyc_removed)
    };
    #[cfg(windows)]
    let (binary_removed, agyc_launcher_removed) = {
        let _ = unix_agyc_removed;
        if bin_dir_safety == ExistingDirSafety::SafeDir {
            let agyc_bin = bin_dir.join(AGYC_BINARY_NAME);
            let agyc_owned =
                super::windows::is_same_hardlink_or_identical_bytes(&stable_bin, &agyc_bin);
            let bin_removed = remove_windows_bin_with_locked_fallback(
                &bin_dir,
                &stable_bin,
                BINARY_NAME,
                opts.dry_run,
                &mut warnings,
            )?;
            let agyc_removed = if agyc_owned {
                remove_windows_bin_with_locked_fallback(
                    &bin_dir,
                    &agyc_bin,
                    "agyc",
                    opts.dry_run,
                    &mut warnings,
                )?
            } else {
                false
            };
            (bin_removed, agyc_removed)
        } else {
            (false, false)
        }
    };
    if bin_dir_safety == ExistingDirSafety::SafeDir {
        let _ = remove_regular_file_if_present(&version_file, opts.dry_run, &mut warnings)?;
        cleanup_versioned_bin_dirs(&bin_dir, opts.dry_run, &mut warnings);
        if !opts.dry_run {
            let _ = fs::remove_dir(&bin_dir);
        }
    }

    // Step 6: Preserve config & usage by default, or delete everything on --purge.
    // NEVER touch ~/.gemini/config/config.json or /Applications/Antigravity.app.
    let mut purged_paths: Vec<PathBuf> = Vec::new();
    let mut preserved_paths: Vec<PathBuf> = Vec::new();
    let auth_dir = companion_core::auth_dir_for_config_path(&norm_config_path)?;

    let mut usage_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(u) = config.effective_usage_dir() {
        usage_dirs.push(u);
    }
    if let Ok(u) = companion_core::default_usage_dir() {
        usage_dirs.push(u);
    }
    let usage_dirs = deduplicate_paths(usage_dirs);
    #[cfg(feature = "dev-debug")]
    let debug_config_path =
        companion_core::dev_debug::debug_config_path_for_config(&norm_config_path)?;
    #[cfg(feature = "dev-debug")]
    let debug_dirs = {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(d) = companion_core::dev_debug::debug_cache_dir_for_config(&config) {
            dirs.push(d);
        }
        dirs.push(data_dir.join(companion_core::dev_debug::DEBUG_CACHE_DIR_NAME));
        deduplicate_paths(dirs)
    };

    if opts.purge {
        if config_dir_safety == ExistingDirSafety::SafeDir
            && remove_regular_file_if_present(&config_path, opts.dry_run, &mut warnings)?
        {
            purged_paths.push(config_path.clone());
        }
        if config_dir_safety == ExistingDirSafety::SafeDir
            && remove_dir_if_non_symlink(&auth_dir, opts.dry_run, &mut warnings)?
        {
            purged_paths.push(auth_dir.clone());
        }
        for usage_dir in &usage_dirs {
            if (runtime_data_dir_safety == ExistingDirSafety::Unsafe
                && usage_dir_under_dir(usage_dir, &runtime_data_dir))
                || (data_dir_safety == ExistingDirSafety::Unsafe
                    && usage_dir_under_dir(usage_dir, &data_dir))
            {
                continue;
            }
            if remove_dir_if_non_symlink(usage_dir, opts.dry_run, &mut warnings)? {
                purged_paths.push(usage_dir.clone());
            }
        }
        #[cfg(feature = "dev-debug")]
        {
            if config_dir_safety == ExistingDirSafety::SafeDir
                && remove_regular_file_if_present(&debug_config_path, opts.dry_run, &mut warnings)?
            {
                purged_paths.push(debug_config_path.clone());
            }
            for debug_dir in &debug_dirs {
                if (runtime_data_dir_safety == ExistingDirSafety::Unsafe
                    && usage_dir_under_dir(debug_dir, &runtime_data_dir))
                    || (data_dir_safety == ExistingDirSafety::Unsafe
                        && usage_dir_under_dir(debug_dir, &data_dir))
                {
                    continue;
                }
                if remove_dir_if_non_symlink(debug_dir, opts.dry_run, &mut warnings)? {
                    purged_paths.push(debug_dir.clone());
                }
            }
        }
        let log_dirs = safe_runtime_dir_candidates(
            &runtime_data_dir,
            runtime_data_dir_safety,
            &data_dir,
            data_dir_safety,
        );
        purge_runtime_files_in_dirs(&log_dirs, opts.dry_run, &mut warnings, &mut purged_paths)?;
        if data_dir_safety == ExistingDirSafety::SafeDir {
            let lock_path = data_dir.join(companion_core::integration::INTEGRATION_LOCK_FILENAME);
            if remove_regular_file_if_present(&lock_path, opts.dry_run, &mut warnings)? {
                purged_paths.push(lock_path);
            }
        }
        for host_subdir in ["antigravity", "antigravity-cli"] {
            let sidecar_data_dir = home
                .join(".gemini")
                .join(host_subdir)
                .join("sidecar_data")
                .join(PLUGIN_DIR_NAME);
            if inspect_gemini_subpath_chain(
                &home,
                &[host_subdir, "sidecar_data"],
                "sidecar data directory",
                &mut warnings,
            )? == ExistingDirSafety::SafeDir
                && remove_dir_if_non_symlink(&sidecar_data_dir, opts.dry_run, &mut warnings)?
            {
                purged_paths.push(sidecar_data_dir);
            }
        }

        if !opts.dry_run {
            if config_dir_safety == ExistingDirSafety::SafeDir
                && let Some(cfg_parent) = norm_config_path.parent()
                && cfg_parent.file_name().and_then(|n| n.to_str()) == Some(PLUGIN_DIR_NAME)
            {
                let _ = fs::remove_dir(cfg_parent);
            }
            if data_dir_safety == ExistingDirSafety::SafeDir {
                let _ = fs::remove_dir(&data_dir);
            }
            if runtime_differs && runtime_data_dir_safety == ExistingDirSafety::SafeDir {
                let _ = fs::remove_dir(&runtime_data_dir);
            }
        }
    } else {
        if config_dir_safety == ExistingDirSafety::SafeDir
            && inspect_leaf_kind(&config_path).is_ok_and(|k| k != PathLeafKind::Missing)
        {
            preserved_paths.push(config_path.clone());
        }
        if config_dir_safety == ExistingDirSafety::SafeDir
            && inspect_leaf_kind(&auth_dir).is_ok_and(|k| k != PathLeafKind::Missing)
        {
            preserved_paths.push(auth_dir.clone());
        }
        for usage_dir in &usage_dirs {
            if (runtime_data_dir_safety == ExistingDirSafety::Unsafe
                && usage_dir_under_dir(usage_dir, &runtime_data_dir))
                || (data_dir_safety == ExistingDirSafety::Unsafe
                    && usage_dir_under_dir(usage_dir, &data_dir))
            {
                continue;
            }
            if inspect_leaf_kind(usage_dir).is_ok_and(|k| k != PathLeafKind::Missing) {
                preserved_paths.push(usage_dir.clone());
            }
        }
        #[cfg(feature = "dev-debug")]
        {
            if config_dir_safety == ExistingDirSafety::SafeDir
                && inspect_leaf_kind(&debug_config_path).is_ok_and(|k| k != PathLeafKind::Missing)
            {
                preserved_paths.push(debug_config_path.clone());
            }
            for debug_dir in &debug_dirs {
                if (runtime_data_dir_safety == ExistingDirSafety::Unsafe
                    && usage_dir_under_dir(debug_dir, &runtime_data_dir))
                    || (data_dir_safety == ExistingDirSafety::Unsafe
                        && usage_dir_under_dir(debug_dir, &data_dir))
                {
                    continue;
                }
                if inspect_leaf_kind(debug_dir).is_ok_and(|k| k != PathLeafKind::Missing) {
                    preserved_paths.push(debug_dir.clone());
                }
            }
        }
    }

    let report = UninstallReport {
        ok: true,
        dry_run: opts.dry_run,
        purge: opts.purge,
        rc_modified,
        rc_deleted,
        rc_manual_remaining,
        env_script_removed,
        plugin_dir_removed,
        proxy_stopped,
        proxy_pid,
        binary_removed,
        local_bin_symlink_removed,
        agyc_launcher_removed,
        windows_shortcut_removed,
        purged_paths,
        preserved_paths,
        warnings,
    };

    let style = opts.output_style.unwrap_or_else(OutputStyle::plain);
    format_uninstall_report(&report, opts.json, style, Some(home.as_path()), out)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn safe_runtime_dir_candidates_gates_on_safe_dir_and_deduplicates() {
        let tmp = TempDir::new().unwrap();
        let runtime_dir = tmp.path().join("runtime");
        let data_dir = tmp.path().join("data");

        assert_eq!(
            safe_runtime_dir_candidates(
                &runtime_dir,
                ExistingDirSafety::SafeDir,
                &runtime_dir,
                ExistingDirSafety::SafeDir
            ),
            vec![runtime_dir.clone()]
        );
        assert_eq!(
            safe_runtime_dir_candidates(
                &runtime_dir,
                ExistingDirSafety::Unsafe,
                &data_dir,
                ExistingDirSafety::SafeDir
            ),
            vec![data_dir.clone()]
        );
        assert!(
            safe_runtime_dir_candidates(
                &runtime_dir,
                ExistingDirSafety::NotFound,
                &data_dir,
                ExistingDirSafety::Unsafe
            )
            .is_empty()
        );
    }

    #[test]
    fn cancel_pending_reopen_in_dirs_respects_dry_run() {
        let tmp = TempDir::new().unwrap();
        let dirs = vec![tmp.path().to_path_buf()];
        let mut called = Vec::new();
        cancel_pending_reopen_in_dirs(&dirs, true, |d| called.push(d.to_path_buf()));
        assert!(called.is_empty(), "dry_run must not cancel reopen helper");
        cancel_pending_reopen_in_dirs(&dirs, false, |d| called.push(d.to_path_buf()));
        assert_eq!(called, dirs);
    }

    #[test]
    fn purge_runtime_files_in_dirs_includes_reopen_lock_and_honors_dry_run() {
        let tmp = TempDir::new().unwrap();
        let lock_path = tmp.path().join(crate::reopen::REOPEN_LOCK_FILENAME);
        let bridge_path = tmp.path().join(MCP_BRIDGE_FILENAME);
        let sidecar_path = tmp.path().join("sidecar-snapshot-99999.json");
        let mcp_pid_path = tmp.path().join("mcp-99999.pid");
        fs::write(&lock_path, b"{}").unwrap();
        fs::write(&bridge_path, b"{}").unwrap();
        fs::write(&sidecar_path, b"{}").unwrap();
        fs::write(&mcp_pid_path, b"{}").unwrap();
        let dirs = vec![tmp.path().to_path_buf()];

        let mut warnings = Vec::new();
        let mut dry_purged = Vec::new();
        purge_runtime_files_in_dirs(&dirs, true, &mut warnings, &mut dry_purged).unwrap();
        assert!(dry_purged.contains(&lock_path));
        assert!(dry_purged.contains(&bridge_path));
        assert!(dry_purged.contains(&sidecar_path));
        assert!(dry_purged.contains(&mcp_pid_path));
        assert!(lock_path.exists());
        assert!(bridge_path.exists());

        let mut purged = Vec::new();
        purge_runtime_files_in_dirs(&dirs, false, &mut warnings, &mut purged).unwrap();
        assert!(purged.contains(&lock_path));
        assert!(purged.contains(&bridge_path));
        assert!(purged.contains(&sidecar_path));
        assert!(purged.contains(&mcp_pid_path));
        assert!(!lock_path.exists());
        assert!(!bridge_path.exists());
        assert!(!sidecar_path.exists());
        assert!(!mcp_pid_path.exists());
    }

    #[test]
    fn cleanup_versioned_bin_dirs_removes_version_subdirs_and_preserves_symlinks() {
        let tmp = TempDir::new().unwrap();
        let bin_dir = tmp.path().join("bin");
        let ver_dir = bin_dir.join("0.5.7-dev.0");
        fs::create_dir_all(&ver_dir).unwrap();
        fs::write(ver_dir.join(STABLE_BIN_NAME), b"exe").unwrap();

        let foreign_dir = bin_dir.join("custom-tools");
        fs::create_dir_all(&foreign_dir).unwrap();
        fs::write(foreign_dir.join("keep.txt"), b"keep").unwrap();

        let mut warnings = Vec::new();
        cleanup_versioned_bin_dirs(&bin_dir, true, &mut warnings);
        assert!(ver_dir.exists(), "dry_run must preserve versioned dir");

        cleanup_versioned_bin_dirs(&bin_dir, false, &mut warnings);
        assert!(!ver_dir.exists(), "versioned dir must be removed");
        assert!(foreign_dir.exists(), "non-version dir must be preserved");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    }

    #[test]
    fn uninstall_purge_removes_auth_dir_with_custom_endpoints_json() {
        use companion_core::{AuthStore, FileAuthStore, SecretString};

        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("agy-companion").join("config.json");
        Config::default().save_secure(&cfg_path).unwrap();
        let auth_store = FileAuthStore::for_config_path(&cfg_path).unwrap();
        auth_store
            .set_custom_endpoint_api_key("deepseek", SecretString::new("sk-purge-test-key"))
            .unwrap();
        let custom_auth_path = auth_store.custom_endpoint_path("deepseek").unwrap();
        assert!(custom_auth_path.is_file());

        let auth_dir = auth_store.auth_dir().unwrap().to_path_buf();
        let mut warnings = Vec::new();
        assert!(remove_dir_if_non_symlink(&auth_dir, false, &mut warnings).unwrap());
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert!(!custom_auth_path.exists());
        assert!(!auth_dir.exists());
    }
}
