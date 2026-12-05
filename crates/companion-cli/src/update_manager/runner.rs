use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use companion_core::SemVer;
use companion_core::fs_safe;
use companion_core::{
    CONFIG_PATH_ENV_VAR, InstallChannel, default_config_path, default_plugins_dir,
};

const NPX_UPGRADE_ARGS: &[&str] = &["-y", "agy-companion@latest", "install", "--channel", "npx"];
const UVX_UPGRADE_ARGS: &[&str] = &["--refresh", "agy-companion", "install", "--channel", "uvx"];

#[cfg(unix)]
const UNIX_STANDARD_SYSTEM_BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

#[cfg(unix)]
const UNIX_HOMEBREW_OPT_DIRS: &[&str] = &["/opt/homebrew/opt", "/usr/local/opt"];

#[cfg(unix)]
const UNIX_STANDARD_HOME_BIN_SUBDIRS: &[&str] = &[
    ".local/bin",
    ".cargo/bin",
    ".volta/bin",
    ".local/share/mise/shims",
    ".asdf/shims",
];

const SCRUBBED_EXACT_ENV_VARS: &[&str] = &[
    "CLOUD_CODE_URL",
    "GOOGLE_GEMINI_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OLLAMA_API_KEY",
];

const SCRUBBED_ENV_PREFIXES: &[&str] = &[
    "ANTIGRAVITY_SIDECAR_",
    "ANTIGRAVITY_LS_",
    "AGY_COMPANION_",
    "JETSKI_MCP_ENV_RESTORE_",
];

#[cfg(unix)]
fn is_dir_world_writable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(dir) {
        Ok(meta) => meta.is_dir() && (meta.permissions().mode() & 0o002 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_dir_world_writable(_dir: &Path) -> bool {
    false
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn channel_executable_names(channel: InstallChannel) -> &'static [&'static str] {
    #[cfg(windows)]
    {
        match channel {
            InstallChannel::Npx => &["npx.cmd", "npx.exe"],
            InstallChannel::Uvx => &["uvx.exe"],
            InstallChannel::Direct | InstallChannel::Local => &[],
        }
    }
    #[cfg(not(windows))]
    {
        match channel {
            InstallChannel::Npx => &["npx"],
            InstallChannel::Uvx => &["uvx"],
            InstallChannel::Direct | InstallChannel::Local => &[],
        }
    }
}

fn channel_upgrade_args(channel: InstallChannel) -> &'static [&'static str] {
    match channel {
        InstallChannel::Npx => NPX_UPGRADE_ARGS,
        InstallChannel::Uvx => UVX_UPGRADE_ARGS,
        InstallChannel::Direct | InstallChannel::Local => &[],
    }
}

#[cfg(unix)]
fn collect_homebrew_keg_node_bin_dirs(homebrew_opt_dirs: &[&Path]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for opt_root in homebrew_opt_dirs {
        if !opt_root.is_dir() || is_dir_world_writable(opt_root) {
            continue;
        }
        let Ok(entries) = fs::read_dir(opt_root) else {
            continue;
        };
        let mut kegs: Vec<(u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(major_str) = name_str.strip_prefix("node@") else {
                continue;
            };
            if major_str.is_empty() || !major_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(major) = major_str.parse::<u64>() else {
                continue;
            };
            let keg_path = entry.path();
            if !keg_path.is_dir() || is_dir_world_writable(&keg_path) {
                continue;
            }
            kegs.push((major, keg_path.join("bin")));
        }
        kegs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        out.extend(kegs.into_iter().map(|(_, bin)| bin));
    }
    out
}

#[cfg(unix)]
fn collect_nvm_node_bin_dirs(home_dir: &Path) -> Vec<PathBuf> {
    let nvm_root = home_dir.join(".nvm/versions/node");
    if !nvm_root.is_dir() || is_dir_world_writable(&nvm_root) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&nvm_root) else {
        return Vec::new();
    };
    let mut versions: Vec<(SemVer, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let ver_str = name_str.strip_prefix('v').unwrap_or(name_str);
        let Ok(semver) = SemVer::parse(ver_str) else {
            continue;
        };
        let ver_path = entry.path();
        if !ver_path.is_dir() || is_dir_world_writable(&ver_path) {
            continue;
        }
        versions.push((semver, ver_path.join("bin")));
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    versions.into_iter().map(|(_, bin)| bin).collect()
}

pub(super) fn resolve_upgrade_executable_with_roots(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
    system_bin_dirs: &[&Path],
    homebrew_opt_dirs: &[&Path],
) -> Option<PathBuf> {
    let names = channel_executable_names(channel);
    if names.is_empty() {
        return None;
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(raw_path) = path_env {
        for dir in std::env::split_paths(raw_path) {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                dirs.push(dir);
            }
        }
    }

    #[cfg(unix)]
    {
        if let Some(home) = home_dir {
            let local_bin = home.join(".local/bin");
            if seen.insert(local_bin.clone()) {
                dirs.push(local_bin);
            }
        }
        for sys_dir in system_bin_dirs {
            let p = sys_dir.to_path_buf();
            if seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
        if let Some(home) = home_dir {
            for sub in &UNIX_STANDARD_HOME_BIN_SUBDIRS[1..] {
                let p = home.join(sub);
                if seen.insert(p.clone()) {
                    dirs.push(p);
                }
            }
        }
        if channel == InstallChannel::Npx {
            if let Some(home) = home_dir {
                let fnm_bin = home.join(".fnm/aliases/default/bin");
                if seen.insert(fnm_bin.clone()) {
                    dirs.push(fnm_bin);
                }
            }
            for keg_bin in collect_homebrew_keg_node_bin_dirs(homebrew_opt_dirs) {
                if seen.insert(keg_bin.clone()) {
                    dirs.push(keg_bin);
                }
            }
            if let Some(home) = home_dir {
                for nvm_bin in collect_nvm_node_bin_dirs(home) {
                    if seen.insert(nvm_bin.clone()) {
                        dirs.push(nvm_bin);
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (home_dir, system_bin_dirs, homebrew_opt_dirs);

    for dir in dirs {
        if !dir.is_dir() || is_dir_world_writable(&dir) {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn resolve_upgrade_executable_with_env(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let sys_dirs: Vec<&Path> = UNIX_STANDARD_SYSTEM_BIN_DIRS
            .iter()
            .map(Path::new)
            .collect();
        let opt_dirs: Vec<&Path> = UNIX_HOMEBREW_OPT_DIRS.iter().map(Path::new).collect();
        resolve_upgrade_executable_with_roots(channel, path_env, home_dir, &sys_dirs, &opt_dirs)
    }
    #[cfg(not(unix))]
    {
        resolve_upgrade_executable_with_roots(channel, path_env, home_dir, &[], &[])
    }
}

pub fn resolve_upgrade_executable(channel: InstallChannel) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    let home = fs_safe::default_home_dir();
    resolve_upgrade_executable_with_env(channel, path_env.as_deref(), home.as_deref())
}

#[cfg(test)]
pub(super) fn resolve_upgrade_plan_with_roots(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
    system_bin_dirs: &[&Path],
    homebrew_opt_dirs: &[&Path],
) -> Option<(InstallChannel, PathBuf)> {
    for &runner in channel.preferred_upgrade_runners() {
        if let Some(exe) = resolve_upgrade_executable_with_roots(
            runner,
            path_env,
            home_dir,
            system_bin_dirs,
            homebrew_opt_dirs,
        ) {
            return Some((runner, exe));
        }
    }
    None
}

pub fn resolve_upgrade_plan_with_env(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<(InstallChannel, PathBuf)> {
    for &runner in channel.preferred_upgrade_runners() {
        if let Some(exe) = resolve_upgrade_executable_with_env(runner, path_env, home_dir) {
            return Some((runner, exe));
        }
    }
    None
}

pub fn resolve_upgrade_plan(channel: InstallChannel) -> Option<(InstallChannel, PathBuf)> {
    let path_env = std::env::var_os("PATH");
    let home = fs_safe::default_home_dir();
    resolve_upgrade_plan_with_env(channel, path_env.as_deref(), home.as_deref())
}

pub(super) fn missing_upgrade_runners_label(channel: InstallChannel) -> String {
    let runners = channel.preferred_upgrade_runners();
    match runners {
        [] => channel.as_str().to_string(),
        [only] => only.as_str().to_string(),
        many => many
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(" or "),
    }
}

pub fn build_child_path(resolved_exe: &Path, inherited_path: Option<&OsStr>) -> Option<OsString> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(parent) = resolved_exe.parent()
        && !parent.as_os_str().is_empty()
        && seen.insert(parent.to_path_buf())
    {
        dirs.push(parent.to_path_buf());
    }

    #[cfg(unix)]
    {
        for sys_dir in UNIX_STANDARD_SYSTEM_BIN_DIRS {
            let p = PathBuf::from(sys_dir);
            if p.is_dir() && !is_dir_world_writable(&p) && seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }

    if let Some(raw) = inherited_path {
        for dir in std::env::split_paths(raw) {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                dirs.push(dir);
            }
        }
    }

    std::env::join_paths(dirs).ok()
}

pub fn build_upgrade_command(
    resolved_exe: &Path,
    channel: InstallChannel,
    config_path: &Path,
    working_dir: &Path,
    inherited_path: Option<&OsStr>,
    current_env: impl IntoIterator<Item = (OsString, OsString)>,
) -> Command {
    let mut cmd = Command::new(resolved_exe);
    // Always pin an explicit live, owned working directory (runtime_data_dir):
    // Antigravity launches sidecars inside the plugin directory, which atomic
    // installs/upgrades unlink while the sidecar stays running — inheriting a
    // deleted cwd causes Node/npx `uv_cwd` ENOENT (exit 7) and could also pick
    // up unrelated workspace `.npmrc` / `pyproject.toml` files.
    cmd.current_dir(working_dir);
    cmd.args(channel_upgrade_args(channel));

    let default_cfg = default_config_path().ok();
    let default_plugins = default_plugins_dir().ok();
    let mut non_default_plugins_dir: Option<OsString> = None;

    for (key, val) in current_env {
        let key_str = key.to_string_lossy();
        if key_str == "AGY_PLUGINS_DIR" {
            let is_default = default_plugins
                .as_ref()
                .is_some_and(|def| Path::new(&val) == def.as_path());
            if !is_default && !val.is_empty() {
                non_default_plugins_dir = Some(val);
            } else {
                cmd.env_remove(&key);
            }
            continue;
        }
        if SCRUBBED_ENV_PREFIXES
            .iter()
            .any(|prefix| key_str.starts_with(prefix))
            || SCRUBBED_EXACT_ENV_VARS
                .iter()
                .any(|exact| key_str == *exact)
        {
            cmd.env_remove(&key);
        }
    }

    for exact in SCRUBBED_EXACT_ENV_VARS {
        cmd.env_remove(exact);
    }

    let is_default_cfg = default_cfg
        .as_ref()
        .is_some_and(|def| def.as_path() == config_path);
    if !is_default_cfg {
        cmd.env(CONFIG_PATH_ENV_VAR, config_path);
    }
    if let Some(plugins_dir) = non_default_plugins_dir {
        cmd.env("AGY_PLUGINS_DIR", plugins_dir);
    }

    if let Some(child_path) = build_child_path(resolved_exe, inherited_path) {
        cmd.env("PATH", child_path);
    }

    if channel == InstallChannel::Npx {
        // Force npm/arborist to revalidate cached packuments against the registry so
        // an up-to-date abbreviated packument (`latest = X.Y.Z`) never collides with
        // a stale locally-cached full packument in `~/.npm/_cacache` (`ETARGET`).
        cmd.env("npm_config_prefer_online", "true");
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    cmd
}

pub(super) fn compute_can_one_click(
    channel: InstallChannel,
    executable_override: &Option<Option<PathBuf>>,
) -> bool {
    if !channel.supports_one_click() {
        return false;
    }
    match executable_override {
        Some(override_val) => override_val.is_some(),
        None => resolve_upgrade_plan(channel).is_some(),
    }
}
