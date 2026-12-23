#![cfg(windows)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use companion_core::fs_safe::{
    self, DirChainStatus, FsError, PathLeafKind, SymlinkPolicy, TempPathGuard, inspect_dir_chain,
    inspect_existing_dir, inspect_leaf_kind, read_regular_file_bounded, unique_temp_suffix,
    unlink_symlink,
};

#[cfg(test)]
use super::bundle::PLUGIN_DIR_NAME;
use super::bundle::{EMBEDDED_PLUGIN_FILES, swap_plugin_dir_two_step, write_staged_plugin_dir};
use super::windows::{render_windows_mcp_config, render_windows_sidecar_config};
use crate::CliError;

pub(crate) const WINDOWS_PLUGIN_OP_BACKOFFS: [Duration; 5] = [
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(75),
    Duration::from_millis(100),
    Duration::from_millis(150),
];

const MAX_IN_PLACE_SNAPSHOT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_IN_PLACE_TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn is_windows_lock_error(err: &io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

pub(crate) fn is_fs_lock_error(err: &FsError) -> bool {
    matches!(err, FsError::Io { source, .. } if is_windows_lock_error(source))
}

pub(crate) fn is_cli_lock_error(err: &CliError) -> bool {
    match err {
        CliError::Io(source) => is_windows_lock_error(source),
        CliError::Core(companion_core::CoreError::Fs(fs_err)) => is_fs_lock_error(fs_err),
        _ => false,
    }
}

fn is_cross_device_error(err: &io::Error) -> bool {
    err.kind() == ErrorKind::CrossesDevices || err.raw_os_error() == Some(17)
}

fn is_cli_cross_device_error(err: &CliError) -> bool {
    match err {
        CliError::Io(source) => is_cross_device_error(source),
        CliError::Core(companion_core::CoreError::Fs(FsError::Io { source, .. })) => {
            is_cross_device_error(source)
        }
        _ => false,
    }
}

fn is_dir_not_empty_error(err: &io::Error) -> bool {
    err.kind() == ErrorKind::DirectoryNotEmpty || err.raw_os_error() == Some(145)
}

pub(crate) fn normalize_windows_rel_key(rel: &str) -> String {
    rel.replace('\\', "/").to_ascii_lowercase()
}

fn retry_windows_plugin_op<F>(backoffs: &[Duration], mut op: F) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
{
    let mut attempt = 0;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(err) if is_windows_lock_error(&err) && attempt < backoffs.len() => {
                std::thread::sleep(backoffs[attempt]);
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

fn rename_plugin_op_with_retry(from: &Path, to: &Path, backoffs: &[Duration]) -> io::Result<()> {
    retry_windows_plugin_op(backoffs, || fs::rename(from, to))
}

fn remove_file_with_retry(path: &Path, backoffs: &[Duration]) -> io::Result<()> {
    retry_windows_plugin_op(backoffs, || match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    })
}

fn remove_dir_with_retry(path: &Path, backoffs: &[Duration]) -> io::Result<()> {
    retry_windows_plugin_op(backoffs, || match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    })
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedPluginFile {
    pub(crate) rel_path: String,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) fn render_windows_plugin_bundle(
    stable_bin: &Path,
    versioned_bin: &Path,
) -> Result<Vec<RenderedPluginFile>, CliError> {
    let mut files = Vec::with_capacity(EMBEDDED_PLUGIN_FILES.len());
    for entry in EMBEDDED_PLUGIN_FILES {
        let bytes = match entry.rel_path {
            "sidecars/proxy/sidecar.json" => {
                render_windows_sidecar_config(stable_bin)?.into_bytes()
            }
            "mcp_config.json" => render_windows_mcp_config(versioned_bin)?.into_bytes(),
            _ => entry.content.as_bytes().to_vec(),
        };
        files.push(RenderedPluginFile {
            rel_path: entry.rel_path.replace('\\', "/"),
            bytes,
        });
    }
    Ok(files)
}

#[derive(Debug)]
pub(crate) struct WindowsPreparedPlugin {
    pub(crate) files: Vec<RenderedPluginFile>,
    pub(crate) sibling_root: Option<PathBuf>,
    pub(crate) staged: Option<(PathBuf, TempPathGuard)>,
}

fn validate_rel_path(rel_path: &str) -> Result<Vec<String>, CliError> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err(CliError::Install(format!(
            "invalid plugin relative path '{rel_path}'"
        )));
    }
    let normalized = rel_path.replace('\\', "/");
    let mut parts = Vec::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    CliError::Install(format!("non-UTF-8 plugin path segment in '{rel_path}'"))
                })?;
                parts.push(s.to_string());
            }
            _ => {
                return Err(CliError::Install(format!(
                    "unsafe plugin relative path '{rel_path}'"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(CliError::Install(format!(
            "empty plugin relative path '{rel_path}'"
        )));
    }
    Ok(parts)
}

fn write_bundle_into_new_dir(dir: &Path, files: &[RenderedPluginFile]) -> Result<(), CliError> {
    for entry in files {
        let parts = validate_rel_path(&entry.rel_path)?;
        let mut dest = dir.to_path_buf();
        for seg in &parts {
            dest.push(seg);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)?;
        file.write_all(&entry.bytes)?;
        file.sync_all()?;
    }
    Ok(())
}

fn resolve_sibling_root(plugins_root: &Path) -> Result<Option<PathBuf>, CliError> {
    let normalized_plugins_root = fs_safe::normalize_path(plugins_root);
    let candidate_parent = normalized_plugins_root
        .parent()
        .filter(|p| !p.as_os_str().is_empty());

    match candidate_parent {
        Some(parent) => match inspect_existing_dir(parent) {
            Ok(Some(_)) => Ok(Some(parent.to_path_buf())),
            Ok(None) | Err(FsError::SymlinkRejected { .. } | FsError::NotDirectory { .. }) => {
                Ok(None)
            }
            Err(FsError::Io { source, .. }) if is_windows_lock_error(&source) => Ok(None),
            Err(err) => Err(CliError::from(err)),
        },
        None => Ok(None),
    }
}

pub(crate) fn prepare_windows_plugin_install(
    plugins_root: &Path,
    stable_bin: &Path,
    versioned_bin: &Path,
) -> Result<WindowsPreparedPlugin, CliError> {
    let files = render_windows_plugin_bundle(stable_bin, versioned_bin)?;
    let mut sibling_root = resolve_sibling_root(plugins_root)?;
    let mut staged = None;
    if let Some(ref root) = sibling_root {
        match write_staged_plugin_dir(root, stable_bin, versioned_bin) {
            Ok(stage) => staged = Some(stage),
            Err(err) if is_cli_lock_error(&err) => {
                sibling_root = None;
            }
            Err(err) => return Err(err),
        }
    }

    Ok(WindowsPreparedPlugin {
        files,
        sibling_root,
        staged,
    })
}

#[cfg(test)]
pub(crate) fn prepare_windows_plugin_install_with_bundle(
    plugins_root: &Path,
    files: Vec<RenderedPluginFile>,
) -> Result<WindowsPreparedPlugin, CliError> {
    let mut sibling_root = resolve_sibling_root(plugins_root)?;
    let mut staged = None;
    if let Some(ref root) = sibling_root {
        let stage_dir = root.join(format!(".{PLUGIN_DIR_NAME}.stage.{}", unique_temp_suffix()));
        match fs::create_dir(&stage_dir) {
            Ok(()) => {
                let guard = TempPathGuard::dir(stage_dir.clone());
                write_bundle_into_new_dir(&stage_dir, &files)?;
                staged = Some((stage_dir, guard));
            }
            Err(err) if is_windows_lock_error(&err) => {
                sibling_root = None;
            }
            Err(err) => return Err(CliError::Io(err)),
        }
    }

    Ok(WindowsPreparedPlugin {
        files,
        sibling_root,
        staged,
    })
}

fn direct_create_plugin_dir(
    plugins_root: &Path,
    plugin_target: &Path,
    files: &[RenderedPluginFile],
) -> Result<(), CliError> {
    if inspect_existing_dir(plugins_root)?.is_none() {
        return Err(CliError::Install(format!(
            "plugins root '{}' does not exist",
            plugins_root.display()
        )));
    }
    match fs::create_dir(plugin_target) {
        Ok(()) => {}
        Err(err) if is_windows_lock_error(&err) => {
            return Err(CliError::Install(format!(
                "Antigravity (or another process) still holds a lock on '{}'. Quit Antigravity completely and retry.",
                plugin_target.display()
            )));
        }
        Err(err) => return Err(CliError::Io(err)),
    }
    let mut dir_guard = TempPathGuard::dir(plugin_target.to_path_buf());
    write_bundle_into_new_dir(plugin_target, files)?;
    dir_guard.disarm();
    Ok(())
}

pub(crate) fn apply_windows_plugin_install(
    prepared: WindowsPreparedPlugin,
    plugins_root: &Path,
    plugin_target: &Path,
    warnings: &mut Vec<String>,
) -> Result<(), CliError> {
    apply_windows_plugin_install_with_backoffs(
        prepared,
        plugins_root,
        plugin_target,
        warnings,
        &WINDOWS_PLUGIN_OP_BACKOFFS,
    )
}

pub(crate) fn apply_windows_plugin_install_with_backoffs(
    prepared: WindowsPreparedPlugin,
    plugins_root: &Path,
    plugin_target: &Path,
    warnings: &mut Vec<String>,
    backoffs: &[Duration],
) -> Result<(), CliError> {
    let WindowsPreparedPlugin {
        files,
        sibling_root,
        staged,
    } = prepared;

    match inspect_leaf_kind(plugin_target) {
        Ok(PathLeafKind::Missing) => {
            if let (Some(root), Some((stage_dir, stage_guard))) = (sibling_root.as_ref(), staged) {
                match swap_plugin_dir_two_step(
                    root,
                    plugin_target,
                    &stage_dir,
                    stage_guard,
                    warnings,
                ) {
                    Ok(()) => return Ok(()),
                    Err(err) if is_cli_cross_device_error(&err) => {}
                    Err(err) if is_cli_lock_error(&err) => {
                        return Err(CliError::Install(format!(
                            "Antigravity (or another process) still holds a lock on '{}'. Quit Antigravity completely and retry.",
                            plugin_target.display()
                        )));
                    }
                    Err(err) => return Err(err),
                }
            }
            direct_create_plugin_dir(plugins_root, plugin_target, &files)
        }
        Ok(PathLeafKind::Symlink) => {
            if let Err(err) = unlink_symlink(plugin_target) {
                if is_windows_lock_error(&err) {
                    return Err(CliError::Install(format!(
                        "Antigravity (or another process) still holds a lock on '{}'. Quit Antigravity completely and retry.",
                        plugin_target.display()
                    )));
                }
                return Err(CliError::Io(err));
            }

            let map_post_unlink_err = |err: CliError| -> CliError {
                CliError::Install(format!(
                    "removed symlink at '{}', but failed to install plugin directory ({err}). Quit Antigravity completely and retry `agy-companion install`.",
                    plugin_target.display()
                ))
            };

            if let (Some(root), Some((stage_dir, stage_guard))) = (sibling_root.as_ref(), staged) {
                match swap_plugin_dir_two_step(
                    root,
                    plugin_target,
                    &stage_dir,
                    stage_guard,
                    warnings,
                ) {
                    Ok(()) => return Ok(()),
                    Err(err) if is_cli_cross_device_error(&err) => {}
                    Err(err) => return Err(map_post_unlink_err(err)),
                }
            }
            direct_create_plugin_dir(plugins_root, plugin_target, &files)
                .map_err(map_post_unlink_err)
        }
        Ok(PathLeafKind::Directory) => {
            if let (Some(root), Some((stage_dir, stage_guard))) = (sibling_root.as_ref(), staged) {
                match swap_plugin_dir_two_step(
                    root,
                    plugin_target,
                    &stage_dir,
                    stage_guard,
                    warnings,
                ) {
                    Ok(()) => Ok(()),
                    Err(err) if is_cli_lock_error(&err) => {
                        sync_plugin_dir_in_place(
                            &files,
                            sibling_root.as_deref(),
                            plugin_target,
                            warnings,
                            backoffs,
                        )?;
                        warnings.push(format!(
                            "plugin directory '{}' is locked by Antigravity or another process; updated plugin files in place",
                            plugin_target.display()
                        ));
                        Ok(())
                    }
                    Err(err) if is_cli_cross_device_error(&err) => {
                        sync_plugin_dir_in_place(&files, None, plugin_target, warnings, backoffs)?;
                        warnings.push(
                            "sibling staging directory is on a different volume; updated plugin files in place"
                                .to_string(),
                        );
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            } else {
                sync_plugin_dir_in_place(
                    &files,
                    sibling_root.as_deref(),
                    plugin_target,
                    warnings,
                    backoffs,
                )?;
                warnings.push(
                    "sibling staging directory unavailable; updated plugin files in place"
                        .to_string(),
                );
                Ok(())
            }
        }
        Ok(PathLeafKind::RegularFile | PathLeafKind::Other) => Err(CliError::Install(format!(
            "cannot install plugin at '{}': path exists and is not a directory",
            plugin_target.display()
        ))),
        Err(FsError::Io { source, .. }) if is_windows_lock_error(&source) => {
            Err(CliError::Install(format!(
                "Antigravity (or another process) still holds a lock on '{}'. Quit Antigravity completely and retry.",
                plugin_target.display()
            )))
        }
        Err(FsError::Io { source, .. }) => Err(CliError::Io(source)),
        Err(err) => Err(CliError::from(err)),
    }
}

fn collect_plugin_tree_no_follow(
    root: &Path,
    current_dir: &Path,
    rel_prefix: &str,
    existing_files: &mut BTreeMap<String, PathBuf>,
    existing_dirs: &mut Vec<(String, PathBuf)>,
) -> Result<(), CliError> {
    let mut entries: Vec<_> = fs::read_dir(current_dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(CliError::from(FsError::SymlinkRejected { path }));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        let rel_key = normalize_windows_rel_key(&rel);

        if meta.file_type().is_dir() {
            existing_dirs.push((rel_key.clone(), path.clone()));
            collect_plugin_tree_no_follow(root, &path, &rel, existing_files, existing_dirs)?;
        } else if meta.file_type().is_file() {
            if existing_files.insert(rel_key, path.clone()).is_some() {
                return Err(CliError::Install(format!(
                    "conflicting case-insensitive plugin file '{}' under '{}'",
                    rel,
                    root.display()
                )));
            }
        } else {
            return Err(CliError::from(FsError::NotRegularFile { path }));
        }
    }

    Ok(())
}

fn stage_and_rename_file(
    sibling_root: Option<&Path>,
    dest: &Path,
    bytes: &[u8],
    backoffs: &[Duration],
) -> io::Result<()> {
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("plugin");

    if let Some(root) = sibling_root {
        let tmp_path = root.join(format!(".{file_name}.tmp.{}", unique_temp_suffix()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(mut file) => {
                let mut guard = TempPathGuard::file(tmp_path.clone());
                file.write_all(bytes)?;
                file.sync_all()?;
                drop(file);
                match rename_plugin_op_with_retry(&tmp_path, dest, backoffs) {
                    Ok(()) => {
                        guard.disarm();
                        return Ok(());
                    }
                    Err(err) if is_cross_device_error(&err) => {
                        drop(guard);
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(err)
                if err.kind() == ErrorKind::PermissionDenied || is_cross_device_error(&err) => {}
            Err(err) => return Err(err),
        }
    }

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", unique_temp_suffix()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    let mut guard = TempPathGuard::file(tmp_path.clone());
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    rename_plugin_op_with_retry(&tmp_path, dest, backoffs)?;
    guard.disarm();
    Ok(())
}

struct RollbackState {
    created_dirs: Vec<PathBuf>,
    created_files: Vec<PathBuf>,
    overwritten_files: Vec<(String, PathBuf)>,
    deleted_files: Vec<(String, PathBuf)>,
}

impl RollbackState {
    fn new() -> Self {
        Self {
            created_dirs: Vec::new(),
            created_files: Vec::new(),
            overwritten_files: Vec::new(),
            deleted_files: Vec::new(),
        }
    }
}

fn rollback_in_place(
    state: &RollbackState,
    snapshot: &BTreeMap<String, Vec<u8>>,
    sibling_root: Option<&Path>,
    backoffs: &[Duration],
) -> Vec<String> {
    let mut rollback_errors = Vec::new();

    for (rel_key, orig_path) in state
        .overwritten_files
        .iter()
        .chain(state.deleted_files.iter())
    {
        let Some(orig_bytes) = snapshot.get(rel_key) else {
            rollback_errors.push(format!(
                "missing snapshot entry for '{}'",
                orig_path.display()
            ));
            continue;
        };
        if let Some(parent) = orig_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            rollback_errors.push(format!(
                "failed restoring parent directory '{}': {err}",
                parent.display()
            ));
            continue;
        }
        if let Err(err) = stage_and_rename_file(sibling_root, orig_path, orig_bytes, backoffs) {
            rollback_errors.push(format!("failed restoring '{}': {err}", orig_path.display()));
        }
    }

    for path in &state.created_files {
        if let Err(err) = remove_file_with_retry(path, backoffs) {
            rollback_errors.push(format!(
                "failed removing created file '{}': {err}",
                path.display()
            ));
        }
    }

    for dir in state.created_dirs.iter().rev() {
        if let Err(err) = remove_dir_with_retry(dir, backoffs) {
            rollback_errors.push(format!(
                "failed removing created directory '{}': {err}",
                dir.display()
            ));
        }
    }

    rollback_errors
}

fn format_lock_failure(
    plugin_target: &Path,
    locked_path: &Path,
    err: &impl std::fmt::Display,
    rollback_errors: &[String],
) -> CliError {
    let mut msg = format!(
        "Failed to update plugin at '{}' because Antigravity (or another process) is holding a file lock on '{}' ({err}). Quit Antigravity completely and retry.",
        plugin_target.display(),
        locked_path.display()
    );
    if !rollback_errors.is_empty() {
        msg.push_str(&format!(
            " Rollback also encountered errors: {}.",
            rollback_errors.join("; ")
        ));
    }
    CliError::Install(msg)
}

fn sync_plugin_dir_in_place(
    files: &[RenderedPluginFile],
    sibling_root: Option<&Path>,
    plugin_target: &Path,
    warnings: &mut Vec<String>,
    backoffs: &[Duration],
) -> Result<(), CliError> {
    // 1. Pre-flight S6 validation (fail-closed BEFORE any mutation).
    if inspect_existing_dir(plugin_target)?.is_none() {
        return Err(CliError::Install(format!(
            "plugin directory '{}' disappeared before in-place update",
            plugin_target.display()
        )));
    }

    let mut validated_parts = Vec::with_capacity(files.len());
    for entry in files {
        let parts = validate_rel_path(&entry.rel_path)?;
        let mut cur = plugin_target.to_path_buf();
        for seg in &parts[..parts.len() - 1] {
            cur.push(seg);
            match inspect_leaf_kind(&cur)? {
                PathLeafKind::Directory | PathLeafKind::Missing => {}
                PathLeafKind::Symlink => {
                    return Err(CliError::from(FsError::SymlinkRejected { path: cur }));
                }
                PathLeafKind::RegularFile | PathLeafKind::Other => {
                    return Err(CliError::from(FsError::NotDirectory { path: cur }));
                }
            }
        }
        cur.push(&parts[parts.len() - 1]);
        match inspect_leaf_kind(&cur)? {
            PathLeafKind::RegularFile | PathLeafKind::Missing => {}
            PathLeafKind::Symlink => {
                return Err(CliError::from(FsError::SymlinkRejected { path: cur }));
            }
            PathLeafKind::Directory | PathLeafKind::Other => {
                return Err(CliError::from(FsError::NotRegularFile { path: cur }));
            }
        }
        validated_parts.push(parts);
    }

    let mut existing_files = BTreeMap::new();
    let mut existing_dirs = Vec::new();
    collect_plugin_tree_no_follow(
        plugin_target,
        plugin_target,
        "",
        &mut existing_files,
        &mut existing_dirs,
    )?;

    // 2. Bounded in-memory pre-mutation snapshot.
    let mut snapshot = BTreeMap::new();
    let mut total_bytes: usize = 0;
    for (rel_key, disk_path) in &existing_files {
        let Some(read_res) = read_regular_file_bounded(
            disk_path,
            MAX_IN_PLACE_SNAPSHOT_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Err(CliError::Install(format!(
                "plugin file '{}' disappeared during snapshot",
                disk_path.display()
            )));
        };
        total_bytes = total_bytes
            .checked_add(read_res.bytes.len())
            .ok_or_else(|| {
                CliError::Install(format!(
                    "existing plugin directory '{}' exceeds in-place snapshot limit of {} bytes",
                    plugin_target.display(),
                    MAX_IN_PLACE_TOTAL_BYTES
                ))
            })?;
        if total_bytes > MAX_IN_PLACE_TOTAL_BYTES {
            return Err(CliError::Install(format!(
                "existing plugin directory '{}' exceeds in-place snapshot limit of {} bytes",
                plugin_target.display(),
                MAX_IN_PLACE_TOTAL_BYTES
            )));
        }
        snapshot.insert(rel_key.clone(), read_res.bytes);
    }

    // 3. Ordered file sync (plugin.json LAST) & skip unchanged.
    let mut state = RollbackState::new();
    for (entry, parts) in files.iter().zip(&validated_parts) {
        let rel_key = normalize_windows_rel_key(&entry.rel_path);
        if snapshot
            .get(&rel_key)
            .is_some_and(|prev| prev == &entry.bytes)
        {
            continue;
        }

        let mut dir = plugin_target.to_path_buf();
        for seg in &parts[..parts.len() - 1] {
            dir.push(seg);
            match fs::create_dir(&dir) {
                Ok(()) => {
                    state.created_dirs.push(dir.clone());
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    match inspect_existing_dir(&dir) {
                        Ok(Some(_)) => {}
                        Ok(None) => {
                            let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
                            return Err(format_lock_failure(
                                plugin_target,
                                &dir,
                                &"directory disappeared concurrently",
                                &rb,
                            ));
                        }
                        Err(fs_err) => {
                            let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
                            let mut msg = fs_err.to_string();
                            if !rb.is_empty() {
                                msg.push_str(&format!(
                                    " Rollback also encountered errors: {}.",
                                    rb.join("; ")
                                ));
                            }
                            return Err(CliError::Install(msg));
                        }
                    }
                }
                Err(err) => {
                    let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
                    return Err(format_lock_failure(plugin_target, &dir, &err, &rb));
                }
            }
        }

        let dest = dir.join(&parts[parts.len() - 1]);
        if let Err(err) = stage_and_rename_file(sibling_root, &dest, &entry.bytes, backoffs) {
            let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
            return Err(format_lock_failure(plugin_target, &dest, &err, &rb));
        }

        if snapshot.contains_key(&rel_key) {
            state.overwritten_files.push((rel_key, dest));
        } else {
            state.created_files.push(dest);
        }
    }

    // 4. Prune stale files & empty stale subdirs AFTER writes.
    let mut expected_files = BTreeSet::new();
    let mut expected_dirs = BTreeSet::new();
    for (entry, parts) in files.iter().zip(&validated_parts) {
        expected_files.insert(normalize_windows_rel_key(&entry.rel_path));
        for depth in 1..parts.len() {
            let ancestor = parts[..depth].join("/");
            expected_dirs.insert(normalize_windows_rel_key(&ancestor));
        }
    }

    for (rel_key, path) in &existing_files {
        if expected_files.contains(rel_key) {
            continue;
        }
        if let Err(err) = remove_file_with_retry(path, backoffs) {
            let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
            return Err(format_lock_failure(plugin_target, path, &err, &rb));
        }
        state.deleted_files.push((rel_key.clone(), path.clone()));
    }

    existing_dirs.sort_by(|a, b| {
        let depth_a = a.0.matches('/').count();
        let depth_b = b.0.matches('/').count();
        depth_b.cmp(&depth_a).then_with(|| b.0.cmp(&a.0))
    });

    let mut local_warnings = Vec::new();
    let mut locked_stale_dirs = BTreeSet::new();
    for (rel_key, dir_path) in &existing_dirs {
        if expected_dirs.contains(rel_key) {
            continue;
        }
        match remove_dir_with_retry(dir_path, backoffs) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) if is_windows_lock_error(&err) => {
                locked_stale_dirs.insert(rel_key.clone());
                local_warnings.push(format!(
                    "removed files from stale plugin subdirectory '{}', but another process (such as Antigravity) still holds an open handle; quit Antigravity completely to remove the empty directory",
                    dir_path.display()
                ));
            }
            Err(err) if is_dir_not_empty_error(&err) => {
                let prefix = format!("{rel_key}/");
                if locked_stale_dirs
                    .iter()
                    .any(|child| child.starts_with(&prefix))
                {
                    continue;
                }
                let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
                return Err(format_lock_failure(plugin_target, dir_path, &err, &rb));
            }
            Err(err) => {
                let rb = rollback_in_place(&state, &snapshot, sibling_root, backoffs);
                return Err(format_lock_failure(plugin_target, dir_path, &err, &rb));
            }
        }
    }

    warnings.extend(local_warnings);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsPluginUninstallStep3 {
    Removed,
    PendingLockedDir,
}

fn remove_leaf_for_uninstall(
    path: &Path,
    backoffs: Option<&[Duration]>,
    saw_lock: &mut bool,
    frame_locked: &mut bool,
) -> Result<(), CliError> {
    let res = match inspect_leaf_kind(path)? {
        PathLeafKind::RegularFile => match backoffs {
            Some(b) => remove_file_with_retry(path, b),
            None => fs::remove_file(path),
        },
        PathLeafKind::Symlink => match backoffs {
            Some(b) => retry_windows_plugin_op(b, || unlink_symlink(path)),
            None => unlink_symlink(path),
        },
        PathLeafKind::Missing | PathLeafKind::Directory | PathLeafKind::Other => return Ok(()),
    };
    match res {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) if is_windows_lock_error(&err) => {
            *saw_lock = true;
            *frame_locked = true;
            Ok(())
        }
        Err(err) => Err(CliError::Io(err)),
    }
}

fn cleanup_dir_contents_no_follow(
    dir: &Path,
    backoffs: Option<&[Duration]>,
    saw_lock: &mut bool,
    frame_locked: &mut bool,
) -> Result<(), CliError> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) if is_windows_lock_error(&err) => {
            *saw_lock = true;
            *frame_locked = true;
            return Ok(());
        }
        Err(err) => return Err(CliError::Io(err)),
    };

    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) if is_windows_lock_error(&err) => {
                *saw_lock = true;
                *frame_locked = true;
                continue;
            }
            Err(err) => return Err(CliError::Io(err)),
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) if is_windows_lock_error(&err) => {
                *saw_lock = true;
                *frame_locked = true;
                continue;
            }
            Err(err) => return Err(CliError::Io(err)),
        };

        if meta.file_type().is_symlink() {
            let res = match backoffs {
                Some(b) => retry_windows_plugin_op(b, || unlink_symlink(&path)),
                None => unlink_symlink(&path),
            };
            match res {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) if is_windows_lock_error(&err) => {
                    *saw_lock = true;
                    *frame_locked = true;
                }
                Err(err) => return Err(CliError::Io(err)),
            }
        } else if meta.file_type().is_dir() {
            let mut child_locked = false;
            cleanup_dir_contents_no_follow(&path, backoffs, saw_lock, &mut child_locked)?;
            if child_locked {
                *frame_locked = true;
            }
            let rm_res = match backoffs {
                Some(b) => remove_dir_with_retry(&path, b),
                None => fs::remove_dir(&path),
            };
            match rm_res {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) if is_windows_lock_error(&err) => {
                    *saw_lock = true;
                    *frame_locked = true;
                }
                Err(err) if is_dir_not_empty_error(&err) && child_locked => {
                    *saw_lock = true;
                    *frame_locked = true;
                }
                Err(err) => return Err(CliError::Io(err)),
            }
        } else {
            let rm_res = match backoffs {
                Some(b) => remove_file_with_retry(&path, b),
                None => fs::remove_file(&path),
            };
            match rm_res {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) if is_windows_lock_error(&err) => {
                    *saw_lock = true;
                    *frame_locked = true;
                }
                Err(err) => return Err(CliError::Io(err)),
            }
        }
    }

    Ok(())
}

fn uninstall_plugin_dir_windows_inner(
    plugin_target: &Path,
    backoffs: Option<&[Duration]>,
) -> Result<WindowsPluginUninstallStep3, CliError> {
    if inspect_existing_dir(plugin_target)?.is_none() {
        return Ok(WindowsPluginUninstallStep3::Removed);
    }

    let mut saw_lock = false;
    let mut root_child_locked = false;

    // Delete plugin.json, mcp_config.json, and sidecars/proxy/sidecar.json first so
    // Antigravity cannot respawn MCP or SidecarManager during teardown.
    let manifest_path = plugin_target.join("plugin.json");
    remove_leaf_for_uninstall(
        &manifest_path,
        backoffs,
        &mut saw_lock,
        &mut root_child_locked,
    )?;

    let mcp_config_path = plugin_target.join("mcp_config.json");
    remove_leaf_for_uninstall(
        &mcp_config_path,
        backoffs,
        &mut saw_lock,
        &mut root_child_locked,
    )?;

    if matches!(
        inspect_dir_chain(plugin_target, &["sidecars", "proxy"])?,
        DirChainStatus::SafeDir
    ) {
        let sidecar_path = plugin_target
            .join("sidecars")
            .join("proxy")
            .join("sidecar.json");
        remove_leaf_for_uninstall(
            &sidecar_path,
            backoffs,
            &mut saw_lock,
            &mut root_child_locked,
        )?;
    }

    cleanup_dir_contents_no_follow(
        plugin_target,
        backoffs,
        &mut saw_lock,
        &mut root_child_locked,
    )?;

    let rm_root_res = match backoffs {
        Some(b) => remove_dir_with_retry(plugin_target, b),
        None => fs::remove_dir(plugin_target),
    };
    match rm_root_res {
        Ok(()) => Ok(WindowsPluginUninstallStep3::Removed),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if saw_lock {
                Ok(WindowsPluginUninstallStep3::PendingLockedDir)
            } else {
                Ok(WindowsPluginUninstallStep3::Removed)
            }
        }
        Err(err)
            if is_windows_lock_error(&err)
                || (is_dir_not_empty_error(&err) && saw_lock)
                || saw_lock =>
        {
            Ok(WindowsPluginUninstallStep3::PendingLockedDir)
        }
        Err(err) => Err(CliError::Io(err)),
    }
}

pub(crate) fn uninstall_plugin_dir_step3_windows(
    plugin_target: &Path,
) -> Result<WindowsPluginUninstallStep3, CliError> {
    uninstall_plugin_dir_windows_inner(plugin_target, None)
}

pub(crate) fn finalize_plugin_dir_cleanup_windows(
    plugin_target: &Path,
    warnings: &mut Vec<String>,
) -> Result<bool, CliError> {
    finalize_plugin_dir_cleanup_windows_with_backoffs(
        plugin_target,
        warnings,
        &WINDOWS_PLUGIN_OP_BACKOFFS,
    )
}

pub(crate) fn finalize_plugin_dir_cleanup_windows_with_backoffs(
    plugin_target: &Path,
    warnings: &mut Vec<String>,
    backoffs: &[Duration],
) -> Result<bool, CliError> {
    match uninstall_plugin_dir_windows_inner(plugin_target, Some(backoffs))? {
        WindowsPluginUninstallStep3::Removed => Ok(true),
        WindowsPluginUninstallStep3::PendingLockedDir => {
            warnings.push(format!(
                "removed companion plugin files, but Antigravity still holds an open handle on '{}'; quit Antigravity completely to remove the empty directory",
                plugin_target.display()
            ));
            Ok(false)
        }
    }
}
