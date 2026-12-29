#[cfg(any(windows, test))]
use std::fs::{self, File};
#[cfg(any(windows, test))]
use std::io::{self, Read, Write};
#[cfg(any(windows, test))]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

#[cfg(windows)]
use companion_core::fs_safe::default_platform_config_dir;
#[cfg(any(windows, test))]
use companion_core::fs_safe::{
    FsError, PathLeafKind, TempPathGuard, inspect_leaf_kind, inspect_regular_file_if_exists,
    rename_with_retry, unique_temp_suffix,
};

#[cfg(any(windows, test))]
use super::bundle::{EMBEDDED_PLUGIN_FILES, files_have_identical_bytes};
#[cfg(windows)]
use super::safety::ensure_non_symlink_dir;
#[cfg(windows)]
use super::safety::inspect_non_symlink_rel_chain;
#[cfg(any(windows, test))]
use super::safety::{ExistingDirSafety, inspect_existing_dir};
#[cfg(any(windows, test))]
use crate::CliError;
#[cfg(windows)]
use crate::process::CREATE_NO_WINDOW;

pub const WINDOWS_SHORTCUT_NAME: &str = "Antigravity (Companion).lnk";
#[cfg(any(windows, test))]
pub(crate) const WINDOWS_AGYC_BIN_NAME: &str = "agyc.exe";

#[cfg(any(windows, test))]
fn embedded_plugin_content(rel_path: &str) -> Result<&'static str, CliError> {
    EMBEDDED_PLUGIN_FILES
        .iter()
        .find(|entry| entry.rel_path == rel_path)
        .map(|entry| entry.content)
        .ok_or_else(|| {
            CliError::Install(format!(
                "embedded plugin bundle is missing required manifest '{rel_path}'"
            ))
        })
}

#[cfg(any(windows, test))]
fn strip_run_companion_wrapper_arg(
    args: Option<&mut serde_json::Value>,
    manifest_label: &str,
) -> Result<(), CliError> {
    let arr = args.and_then(|v| v.as_array_mut()).ok_or_else(|| {
        CliError::Install(format!("embedded {manifest_label} missing 'args' array"))
    })?;
    let is_wrapper = arr.first().and_then(|v| v.as_str()).is_some_and(|first| {
        first == "run-companion.sh"
            || first.ends_with("/run-companion.sh")
            || first.ends_with("\\run-companion.sh")
    });
    if !is_wrapper {
        return Err(CliError::Install(format!(
            "embedded {manifest_label} first arg is not a run-companion.sh wrapper"
        )));
    }
    arr.remove(0);
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn patch_windows_sidecar_config_from_str(
    embedded_json: &str,
    binary_path: &Path,
) -> Result<String, CliError> {
    let mut payload: serde_json::Value =
        serde_json::from_str(embedded_json).map_err(|e| CliError::Serialization(e.to_string()))?;
    let obj = payload.as_object_mut().ok_or_else(|| {
        CliError::Install("embedded sidecars/proxy/sidecar.json is not a JSON object".to_string())
    })?;
    obj.insert(
        "command".to_string(),
        serde_json::Value::String(binary_path.to_string_lossy().into_owned()),
    );
    strip_run_companion_wrapper_arg(obj.get_mut("args"), "sidecars/proxy/sidecar.json")?;
    let mut rendered = serde_json::to_string_pretty(&payload)
        .map_err(|e| CliError::Serialization(e.to_string()))?;
    rendered.push('\n');
    Ok(rendered)
}

#[cfg(any(windows, test))]
pub(crate) fn render_windows_sidecar_config(binary_path: &Path) -> Result<String, CliError> {
    patch_windows_sidecar_config_from_str(
        embedded_plugin_content("sidecars/proxy/sidecar.json")?,
        binary_path,
    )
}

#[cfg(any(windows, test))]
pub(crate) fn patch_windows_mcp_config_from_str(
    embedded_json: &str,
    versioned_bin_path: &Path,
) -> Result<String, CliError> {
    let mut payload: serde_json::Value =
        serde_json::from_str(embedded_json).map_err(|e| CliError::Serialization(e.to_string()))?;
    let root = payload.as_object_mut().ok_or_else(|| {
        CliError::Install("embedded mcp_config.json is not a JSON object".to_string())
    })?;
    let servers = root
        .get_mut("mcpServers")
        .and_then(|v| v.as_object_mut())
        .ok_or_else(|| {
            CliError::Install("embedded mcp_config.json missing 'mcpServers' object".to_string())
        })?;
    let mcp = servers
        .get_mut("mcp")
        .and_then(|v| v.as_object_mut())
        .ok_or_else(|| {
            CliError::Install(
                "embedded mcp_config.json missing 'mcpServers.mcp' object".to_string(),
            )
        })?;
    mcp.insert(
        "command".to_string(),
        serde_json::Value::String(versioned_bin_path.to_string_lossy().into_owned()),
    );
    strip_run_companion_wrapper_arg(mcp.get_mut("args"), "mcp_config.json")?;
    let mut rendered = serde_json::to_string_pretty(&payload)
        .map_err(|e| CliError::Serialization(e.to_string()))?;
    rendered.push('\n');
    Ok(rendered)
}

#[cfg(any(windows, test))]
pub(crate) fn render_windows_mcp_config(versioned_bin_path: &Path) -> Result<String, CliError> {
    patch_windows_mcp_config_from_str(
        embedded_plugin_content("mcp_config.json")?,
        versioned_bin_path,
    )
}

#[cfg(any(windows, test))]
pub(crate) fn resolve_windows_shortcut_path(app_data: &Path) -> PathBuf {
    app_data
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join(WINDOWS_SHORTCUT_NAME)
}

#[cfg(any(windows, test))]
pub(crate) fn ps_single_quote(raw: &str) -> String {
    // PowerShell 5.1 treats both ASCII apostrophe and Unicode single-quote variants
    // (U+2018, U+2019, U+201A, U+201B) as single-quote string delimiters.
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('\'');
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            escaped.push(ch);
        }
        escaped.push(ch);
    }
    escaped.push('\'');
    escaped
}

#[cfg(any(windows, test))]
pub(crate) fn reject_ps_path_newlines(path: &Path) -> Result<(), CliError> {
    let text = path.to_string_lossy();
    if text.contains('\r') || text.contains('\n') {
        return Err(CliError::Install(format!(
            "refusing to embed path containing newline characters in PowerShell shortcut script: '{}'",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn render_windows_shortcut_ps_script(
    shortcut_path: &Path,
    binary_path: &Path,
    icon_path: Option<&Path>,
) -> String {
    let shortcut_lit = ps_single_quote(&shortcut_path.to_string_lossy());
    let target_lit = ps_single_quote(&binary_path.to_string_lossy());
    let working_dir = binary_path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let working_dir_lit = ps_single_quote(&working_dir);

    let mut script = format!(
        "$ErrorActionPreference = 'Stop'; \
$ws = New-Object -ComObject WScript.Shell; \
$s = $ws.CreateShortcut({shortcut_lit}); \
$s.TargetPath = {target_lit}; \
$s.Arguments = 'launch'; \
$s.WorkingDirectory = {working_dir_lit}; \
$s.WindowStyle = 7; \
$s.Description = 'Launch Antigravity with Antigravity Companion proxy'; "
    );
    if let Some(icon) = icon_path {
        let icon_lit = ps_single_quote(&format!("{},0", icon.to_string_lossy()));
        script.push_str(&format!("$s.IconLocation = {icon_lit}; "));
    }
    script.push_str("$s.Save();");
    script
}

#[cfg(windows)]
pub(crate) fn create_windows_start_menu_shortcut(binary_path: &Path) -> Result<PathBuf, CliError> {
    use std::os::windows::process::CommandExt;

    let app_data = std::env::var_os("APPDATA")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .or_else(default_platform_config_dir)
        .ok_or_else(|| {
            CliError::Install(
                "cannot resolve %APPDATA% for Windows Start Menu shortcut".to_string(),
            )
        })?;
    companion_core::validate_path(&app_data)?;
    let mut shortcut_warnings = Vec::new();
    if inspect_non_symlink_rel_chain(
        &app_data,
        &["Microsoft", "Windows", "Start Menu", "Programs"],
        "Start Menu Programs directory",
        &mut shortcut_warnings,
    )? == ExistingDirSafety::Unsafe
    {
        return Err(CliError::Install(
            shortcut_warnings.into_iter().next().unwrap_or_else(|| {
                "refusing to traverse symlinked Start Menu directory".to_string()
            }),
        ));
    }
    let shortcut_path = resolve_windows_shortcut_path(&app_data);
    if let Some(parent) = shortcut_path.parent() {
        ensure_non_symlink_dir(parent, 0o755)?;
    }
    match inspect_regular_file_if_exists(&shortcut_path, None) {
        Ok(_) => {}
        Err(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. }) => {
            return Err(CliError::Install(format!(
                "refusing to overwrite symlinked/non-regular Start Menu shortcut '{}'",
                shortcut_path.display()
            )));
        }
        Err(FsError::Io { source, .. }) => return Err(CliError::Io(source)),
        Err(err) => return Err(CliError::from(err)),
    }

    let discovered_app = crate::launch::default_antigravity_app_path();
    let icon_path = discovered_app.is_file().then_some(discovered_app.as_path());
    reject_ps_path_newlines(&shortcut_path)?;
    reject_ps_path_newlines(binary_path)?;
    if let Some(icon) = icon_path {
        reject_ps_path_newlines(icon)?;
    }
    let script = render_windows_shortcut_ps_script(&shortcut_path, binary_path, icon_path);

    let output = Command::new("powershell.exe")
        .stdin(std::process::Stdio::null())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CliError::Install(format!(
            "failed to create Start Menu shortcut '{}': {}",
            shortcut_path.display(),
            stderr.trim()
        )));
    }
    Ok(shortcut_path)
}

#[cfg(windows)]
pub(crate) fn remove_windows_start_menu_shortcut(
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> Result<bool, CliError> {
    let Some(app_data) = std::env::var_os("APPDATA")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .or_else(default_platform_config_dir)
    else {
        return Ok(false);
    };
    if companion_core::validate_path(&app_data).is_err() {
        return Ok(false);
    }
    if inspect_non_symlink_rel_chain(
        &app_data,
        &["Microsoft", "Windows", "Start Menu", "Programs"],
        "Start Menu Programs directory",
        warnings,
    )? != ExistingDirSafety::SafeDir
    {
        return Ok(false);
    }
    let shortcut_path = resolve_windows_shortcut_path(&app_data);
    match inspect_regular_file_if_exists(&shortcut_path, None) {
        Ok(Some(_)) => {
            if !dry_run {
                fs::remove_file(&shortcut_path)?;
            }
            Ok(true)
        }
        Ok(None) | Err(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. }) => {
            Ok(false)
        }
        Err(FsError::Io { source, .. }) => Err(CliError::Io(source)),
        Err(err) => Err(CliError::from(err)),
    }
}

#[cfg(any(windows, test))]
fn is_cross_device_link_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(18) {
        return true;
    }
    #[cfg(windows)]
    if err.raw_os_error() == Some(17) {
        return true;
    }
    false
}

#[cfg(any(windows, test))]
pub(crate) fn is_same_hardlink_or_identical_bytes(stable_bin: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(Some(meta_a)), Ok(Some(meta_b))) = (
            inspect_regular_file_if_exists(stable_bin, None),
            inspect_regular_file_if_exists(target, None),
        ) && meta_a.dev() == meta_b.dev()
            && meta_a.ino() == meta_b.ino()
        {
            return true;
        }
    }
    files_have_identical_bytes(stable_bin, target)
}

#[cfg(any(windows, test))]
fn stage_agyc_copy_fallback(stable_bin: &Path, tmp_path: &Path) -> io::Result<()> {
    let mut reader = File::open(stable_bin)?;
    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o755);
    }
    let mut writer = open_opts.open(tmp_path)?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
    }
    writer.sync_all()?;
    drop(writer);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp_path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn install_windows_agyc_hardlink(
    bin_dir: &Path,
    stable_bin: &Path,
    prev_agyc_owned: bool,
    warnings: &mut Vec<String>,
) -> Option<PathBuf> {
    let target = bin_dir.join(WINDOWS_AGYC_BIN_NAME);

    match inspect_existing_dir(bin_dir, "bin directory", warnings) {
        Ok(ExistingDirSafety::SafeDir) => {}
        Ok(ExistingDirSafety::NotFound) => {
            warnings.push(format!(
                "skipping {} hardlink because bin directory '{}' does not exist",
                target.display(),
                bin_dir.display()
            ));
            return None;
        }
        Ok(ExistingDirSafety::Unsafe) => return None,
        Err(err) => {
            warnings.push(format!(
                "failed to inspect bin directory '{}': {err}",
                bin_dir.display()
            ));
            return None;
        }
    }

    match inspect_regular_file_if_exists(stable_bin, None) {
        Ok(Some(_)) => {}
        Ok(None) | Err(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. }) => {
            warnings.push(format!(
                "skipping {} hardlink because '{}' is not a regular file",
                target.display(),
                stable_bin.display()
            ));
            return None;
        }
        Err(err) => {
            warnings.push(format!(
                "failed to inspect '{}': {err}",
                stable_bin.display()
            ));
            return None;
        }
    }

    match inspect_leaf_kind(&target) {
        Ok(PathLeafKind::Missing) => {}
        Ok(PathLeafKind::RegularFile) => {
            if let Err(err) = inspect_regular_file_if_exists(&target, None) {
                warnings.push(format!(
                    "leaving existing '{}' untouched: {err}",
                    target.display()
                ));
                return None;
            }
            if is_same_hardlink_or_identical_bytes(stable_bin, &target) {
                return Some(target);
            }
            if !prev_agyc_owned {
                warnings.push(format!(
                    "leaving existing '{}' untouched (not owned by agy-companion)",
                    target.display()
                ));
                return None;
            }
        }
        Ok(PathLeafKind::Symlink) => {
            warnings.push(format!(
                "leaving existing symlink '{}' untouched",
                target.display()
            ));
            return None;
        }
        Ok(PathLeafKind::Directory | PathLeafKind::Other) => {
            warnings.push(format!(
                "leaving existing non-regular '{}' untouched",
                target.display()
            ));
            return None;
        }
        Err(err) => {
            warnings.push(format!("failed to inspect '{}': {err}", target.display()));
            return None;
        }
    }

    let tmp_path = bin_dir.join(format!(".agyc.new.{}.exe", unique_temp_suffix()));
    let mut tmp_guard = TempPathGuard::file(tmp_path.clone());
    if let Err(link_err) = fs::hard_link(stable_bin, &tmp_path) {
        if is_cross_device_link_error(&link_err) {
            if let Err(copy_err) = stage_agyc_copy_fallback(stable_bin, &tmp_path) {
                warnings.push(format!(
                    "failed to copy '{}' after cross-volume link error ({link_err}): {copy_err}",
                    target.display()
                ));
                return None;
            }
        } else {
            warnings.push(format!(
                "failed to hardlink '{}' to '{}': {link_err}",
                target.display(),
                stable_bin.display()
            ));
            return None;
        }
    }

    match rename_with_retry(&tmp_path, &target) {
        Ok(()) => {
            tmp_guard.disarm();
            Some(target)
        }
        Err(ren_err) => {
            #[cfg(windows)]
            if target.exists() {
                let old_bin = bin_dir.join(format!(".agyc.old.{}.exe", unique_temp_suffix()));
                if rename_with_retry(&target, &old_bin).is_ok() {
                    if rename_with_retry(&tmp_path, &target).is_ok() {
                        tmp_guard.disarm();
                        let _ = fs::remove_file(&old_bin);
                        return Some(target);
                    }
                    let _ = rename_with_retry(&old_bin, &target);
                }
            }
            warnings.push(format!(
                "failed to install '{}': {ren_err}",
                target.display()
            ));
            None
        }
    }
}
