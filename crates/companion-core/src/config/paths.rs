use std::path::{Path, PathBuf};

use crate::fs_safe::{self, FsError};

use super::CoreError;

pub const CONFIG_PATH_ENV_VAR: &str = "AGY_COMPANION_CONFIG";
pub(crate) const XDG_CONFIG_HOME_ENV_VAR: &str = "XDG_CONFIG_HOME";
pub(crate) const XDG_DATA_HOME_ENV_VAR: &str = "XDG_DATA_HOME";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum TargetPlatform {
    Unix,
    Windows,
}

impl TargetPlatform {
    pub(crate) const fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(not(windows))]
        {
            Self::Unix
        }
    }
}

fn is_windows_drive_rooted(raw: &str, allow_forward_slash: bool) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || (allow_forward_slash && bytes[2] == b'/'))
}

fn is_windows_absolute(raw: &str) -> bool {
    if is_windows_drive_rooted(raw, true) {
        return true;
    }

    if let Some(verbatim_rest) = raw.strip_prefix(r"\\?\") {
        if verbatim_rest
            .as_bytes()
            .get(..4)
            .is_some_and(|prefix| prefix[..3].eq_ignore_ascii_case(b"UNC") && prefix[3] == b'\\')
        {
            let mut parts = verbatim_rest[4..].split('\\');
            let server = parts.next().unwrap_or("").trim();
            let share = parts.next().unwrap_or("").trim();
            return !server.is_empty()
                && !matches!(server, "." | "?")
                && !share.is_empty()
                && !matches!(share, "." | "?");
        }
        return is_windows_drive_rooted(verbatim_rest, false);
    }

    if let Some(unc_rest) = raw.strip_prefix(r"\\").or_else(|| raw.strip_prefix("//")) {
        let mut parts = unc_rest.split(['\\', '/']);
        let server = parts.next().unwrap_or("").trim();
        let share = parts.next().unwrap_or("").trim();
        return !server.is_empty()
            && !matches!(server, "." | "?")
            && !share.is_empty()
            && !matches!(share, "." | "?");
    }

    false
}

fn is_absolute_for_platform(raw: &str, platform: TargetPlatform) -> bool {
    match platform {
        TargetPlatform::Unix => raw.starts_with('/'),
        TargetPlatform::Windows => is_windows_absolute(raw),
    }
}

fn strip_optional_drive_prefix(segment: &str) -> &str {
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &segment[2..]
    } else {
        segment
    }
}

fn has_parent_dir_traversal(raw: &str, platform: TargetPlatform) -> bool {
    match platform {
        TargetPlatform::Unix => raw.split('/').any(|seg| seg == ".."),
        TargetPlatform::Windows => raw
            .split(['/', '\\'])
            .any(|seg| strip_optional_drive_prefix(seg) == ".."),
    }
}

fn is_non_empty_dir(dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && !dir.to_str().is_some_and(|s| s.trim().is_empty())
}

fn validate_platform_dir(dir: &Path, platform: TargetPlatform) -> Result<(), CoreError> {
    fs_safe::validate_path(dir)?;
    if dir
        .to_str()
        .is_some_and(|raw| has_parent_dir_traversal(raw, platform))
    {
        return Err(FsError::ParentDirTraversal.into());
    }
    Ok(())
}

pub(crate) fn resolve_xdg_base(
    xdg_env: Option<&str>,
    platform: TargetPlatform,
) -> Result<Option<PathBuf>, CoreError> {
    let Some(raw) = xdg_env else {
        return Ok(None);
    };

    if raw.trim().is_empty() {
        return Ok(None);
    }

    if raw.contains('\0') {
        return Err(FsError::ContainsNul.into());
    }

    if has_parent_dir_traversal(raw, platform) {
        return Err(FsError::ParentDirTraversal.into());
    }

    if !is_absolute_for_platform(raw, platform) {
        return Ok(None);
    }

    let candidate = PathBuf::from(raw);
    fs_safe::validate_path(&candidate)?;
    Ok(Some(candidate))
}

pub(super) fn resolve_config_path_for_platform(
    env_override: Option<&str>,
    xdg_config_home: Option<&str>,
    platform_config_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    if let Some(raw_override) = env_override {
        let trimmed = raw_override.trim();
        if !trimmed.is_empty() {
            if trimmed.contains('\0') {
                return Err(FsError::ContainsNul.into());
            }
            if has_parent_dir_traversal(trimmed, platform) {
                return Err(FsError::ParentDirTraversal.into());
            }
            let path = PathBuf::from(trimmed);
            fs_safe::validate_path(&path)?;
            return Ok(path);
        }
    }

    if let Some(xdg_base) = resolve_xdg_base(xdg_config_home, platform)? {
        return Ok(xdg_base.join("agy-companion").join("config.json"));
    }

    match platform {
        TargetPlatform::Windows => {
            if let Some(config_dir) = platform_config_dir.filter(|dir| is_non_empty_dir(dir)) {
                validate_platform_dir(&config_dir, platform)?;
                return Ok(config_dir.join("agy-companion").join("config.json"));
            }
        }
        TargetPlatform::Unix => {}
    }

    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir
        .join(".config")
        .join("agy-companion")
        .join("config.json"))
}

pub(super) fn resolve_data_dir_for_platform(
    xdg_data_home: Option<&str>,
    platform_data_local_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    if let Some(xdg_base) = resolve_xdg_base(xdg_data_home, platform)? {
        return Ok(xdg_base.join("agy-companion"));
    }

    match platform {
        TargetPlatform::Windows => {
            if let Some(data_local_dir) =
                platform_data_local_dir.filter(|dir| is_non_empty_dir(dir))
            {
                validate_platform_dir(&data_local_dir, platform)?;
                return Ok(data_local_dir.join("agy-companion"));
            }
        }
        TargetPlatform::Unix => {}
    }

    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir.join(".local").join("share").join("agy-companion"))
}

#[cfg(test)]
pub(super) fn resolve_usage_dir_for_platform(
    xdg_data_home: Option<&str>,
    platform_data_local_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    Ok(
        resolve_data_dir_for_platform(xdg_data_home, platform_data_local_dir, home, platform)?
            .join("usage"),
    )
}

pub(super) fn resolve_plugins_dir_for_platform(
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir.join(".gemini").join("config").join("plugins"))
}

pub(crate) fn read_optional_env(var_name: &str) -> Result<Option<String>, CoreError> {
    match std::env::var(var_name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(CoreError::InvalidPath {
            reason: format!("{var_name} contains invalid UTF-8"),
        }),
    }
}

#[cfg(test)]
pub(super) fn resolve_config_path(
    env_override: Option<&str>,
    home: Option<PathBuf>,
) -> Result<PathBuf, CoreError> {
    resolve_config_path_for_platform(env_override, None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(super) fn resolve_data_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_data_dir_for_platform(None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(super) fn resolve_usage_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_usage_dir_for_platform(None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(super) fn resolve_plugins_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_plugins_dir_for_platform(home, TargetPlatform::current())
}

pub fn default_config_path() -> Result<PathBuf, CoreError> {
    let platform = TargetPlatform::current();
    let env_override = read_optional_env(CONFIG_PATH_ENV_VAR)?;
    if let Some(ref raw) = env_override
        && !raw.trim().is_empty()
    {
        return resolve_config_path_for_platform(Some(raw), None, None, None, platform);
    }

    let xdg_config_home = read_optional_env(XDG_CONFIG_HOME_ENV_VAR)?;
    #[cfg(windows)]
    let platform_config_dir = fs_safe::default_platform_config_dir();
    #[cfg(not(windows))]
    let platform_config_dir = None;

    resolve_config_path_for_platform(
        None,
        xdg_config_home.as_deref(),
        platform_config_dir,
        fs_safe::default_home_dir(),
        platform,
    )
}

pub fn default_data_dir() -> Result<PathBuf, CoreError> {
    let platform = TargetPlatform::current();
    let xdg_data_home = read_optional_env(XDG_DATA_HOME_ENV_VAR)?;
    #[cfg(windows)]
    let platform_data_local_dir = fs_safe::default_platform_data_local_dir();
    #[cfg(not(windows))]
    let platform_data_local_dir = None;

    resolve_data_dir_for_platform(
        xdg_data_home.as_deref(),
        platform_data_local_dir,
        fs_safe::default_home_dir(),
        platform,
    )
}

pub fn default_usage_dir() -> Result<PathBuf, CoreError> {
    Ok(default_data_dir()?.join("usage"))
}

pub fn default_plugins_dir() -> Result<PathBuf, CoreError> {
    resolve_plugins_dir_for_platform(fs_safe::default_home_dir(), TargetPlatform::current())
}
