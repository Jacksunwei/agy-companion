use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[cfg(test)]
mod tests;

#[derive(Parser, Debug, PartialEq, Eq)]
#[command(
    name = "agy-companion",
    bin_name = "agy-companion",
    version = env!("CARGO_PKG_VERSION"),
    about = "Antigravity Companion: local Gemini pass-through proxy and Aux Pane Sidecar Web UI"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Commands {
    /// Run the read-only MCP stdio server forwarding to the local proxy bridge.
    Mcp {
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Run the loopback Gemini pass-through HTTP proxy and optional Sidecar Web UI.
    Serve {
        /// Loopback listen port (1-65535; overrides config.proxy.port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Run in sidecar adopt/supervise mode: never bind the proxy port directly; monitor
        /// `/health`, spawn a detached bootstrap daemon if unreachable or version-skewed,
        /// and keep the Sidecar Web UI / LS collector alive (intended for sidecar startup).
        #[arg(long = "adopt-running")]
        adopt_running: bool,
        /// Auto-enable the login-shell launcher hook once on first run (intended for plugin sidecar startup).
        #[arg(long = "auto-enable-launcher")]
        auto_enable_launcher: bool,
        /// Automatically exit cleanly after this many seconds with zero in-flight requests
        /// (0 or omitted disables idle shutdown).
        #[arg(long = "idle-shutdown-secs")]
        idle_shutdown_secs: Option<u64>,
        /// Automatically exit cleanly after this watched parent PID exits and in-flight requests
        /// drain to zero (intended for bootstrap daemons tied to Antigravity.app).
        #[arg(long = "watch-pid", value_parser = parse_watch_pid)]
        watch_pid: Option<u32>,
        /// If a stale-version agy-companion proxy occupies the port, gracefully signal it and
        /// reclaim the port as it drains; exit 0 if a matching version is already running.
        #[arg(long = "replace-stale", conflicts_with = "adopt_running")]
        replace_stale: bool,
    },
    /// Inspect local config permissions, proxy /health, version skew, and environment.
    Doctor {
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Proxy port to probe (1-65535; overrides config.proxy.port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Emit machine-readable JSON report to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Emit Antigravity CLI customModelsConfig JSON pointing to the local proxy.
    Models {
        /// Emit pure JSON only (suitable for scripting or piping).
        #[arg(long)]
        json: bool,
        /// Proxy port to embed in model URLs (1-65535; overrides config.proxy.port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Launch Antigravity App in Hybrid Mode (original Google AI Pro models + proxy models).
    Launch {
        /// Proxy port (1-65535; overrides config.proxy.port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override path to the Antigravity executable.
        #[arg(long)]
        app: Option<PathBuf>,
        /// Print the shell launch command without starting Antigravity.
        #[arg(long = "print-env")]
        print_env: bool,
        /// Wait for this Antigravity process PID to exit before launching.
        #[arg(long = "after-exit", value_parser = parse_watch_pid, conflicts_with = "print_env")]
        after_exit: Option<u32>,
        /// Launch Antigravity CLI (`agy`) instead of Antigravity Desktop in Hybrid Mode.
        #[arg(long, conflicts_with = "after_exit")]
        cli: bool,
        /// Arguments forwarded verbatim to `agy` when `--cli` is set.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, requires = "cli")]
        args: Vec<OsString>,
    },
    /// Ensure the local proxy daemon is running for login-shell hooks and print its port (fail-open).
    #[command(name = "hook-env")]
    HookEnv {
        /// Spawn the detached Managed On-Demand Daemon if the proxy is not already healthy.
        #[arg(long = "ensure-running")]
        ensure_running: bool,
        /// Print ONLY the validated loopback port (`<port>\n`) when healthy.
        #[arg(long = "print-port")]
        print_port: bool,
        /// Proxy port (1-65535; overrides config.proxy.port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override Antigravity plugins directory (defaults to ~/.gemini/config/plugins).
        #[arg(long = "plugins-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Manage Antigravity Dock / Launcher login-shell integration.
    Integration {
        #[command(subcommand)]
        action: IntegrationCommands,
    },
    /// Install the embedded Antigravity plugin, stable binary, Dock/Launcher hook, and local proxy.
    Install {
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override Antigravity plugins directory (defaults to ~/.gemini/config/plugins).
        #[arg(long = "plugins-dir")]
        plugins_dir: Option<PathBuf>,
        /// Skip configuring the Dock / Launcher shell hook (and Windows Start Menu shortcut).
        #[arg(long = "no-launcher-hook")]
        no_launcher_hook: bool,
        /// Skip starting or upgrading the background local proxy daemon.
        #[arg(long = "no-start-proxy")]
        no_start_proxy: bool,
        /// Overwrite an existing symlinked plugin directory (e.g. a legacy dev symlink).
        #[arg(long)]
        force: bool,
        /// Installation channel used for update checks and upgrades (npx, uvx, direct, or local).
        #[arg(long, value_enum)]
        channel: Option<CliInstallChannel>,
        /// Emit machine-readable JSON install report to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Uninstall Antigravity Companion plugin, launcher hooks, proxy daemon, and managed binary.
    Uninstall {
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override Antigravity plugins directory (defaults to ~/.gemini/config/plugins).
        #[arg(long = "plugins-dir")]
        plugins_dir: Option<PathBuf>,
        /// Also delete config.json, usage/ database, proxy.log, and sidecar_data/agy-companion.
        #[arg(long)]
        purge: bool,
        /// Report what would be removed without modifying any files or stopping processes.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Emit machine-readable JSON uninstall report to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Open the standalone Companion Web UI in a browser.
    Ui {
        /// Loopback listen port (1-65535; defaults to an ephemeral port).
        #[arg(long, value_parser = parse_nonzero_port)]
        port: Option<u16>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Print the authenticated URL without opening a browser.
        #[arg(long = "no-open")]
        no_open: bool,
        /// Do not auto-start the local proxy daemon if it is offline.
        #[arg(long = "no-start-proxy")]
        no_start_proxy: bool,
        /// Detach the UI server in the background (defaults --idle-shutdown-secs to 1800).
        #[arg(long)]
        detach: bool,
        /// Automatically exit cleanly after this many seconds with zero authenticated API calls (0 disables).
        #[arg(long = "idle-shutdown-secs")]
        idle_shutdown_secs: Option<u64>,
        #[arg(long = "internal-detach-child", hide = true, conflicts_with = "detach")]
        internal_detach_child: bool,
    },
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliInstallChannel {
    Npx,
    Uvx,
    Direct,
    Local,
}

impl From<CliInstallChannel> for companion_core::InstallChannel {
    fn from(value: CliInstallChannel) -> Self {
        match value {
            CliInstallChannel::Npx => Self::Npx,
            CliInstallChannel::Uvx => Self::Uvx,
            CliInstallChannel::Direct => Self::Direct,
            CliInstallChannel::Local => Self::Local,
        }
    }
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliShell {
    Zsh,
    Bash,
    Fish,
}

impl From<CliShell> for companion_core::integration::ShellKind {
    fn from(value: CliShell) -> Self {
        match value {
            CliShell::Zsh => Self::Zsh,
            CliShell::Bash => Self::Bash,
            CliShell::Fish => Self::Fish,
        }
    }
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum IntegrationCommands {
    /// Enable Dock / Launcher auto-start by writing 0600 env.sh and a 1-line RC hook.
    Enable {
        /// Target shell (auto-detected from $SHELL when omitted).
        #[arg(long, value_enum)]
        shell: Option<CliShell>,
        /// Override shell RC file path.
        #[arg(long = "rc-file")]
        rc_file: Option<PathBuf>,
        /// Override agy-companion binary path embedded in env.sh.
        #[arg(long)]
        binary: Option<PathBuf>,
        /// Follow a symlinked RC file and edit its regular-file target.
        #[arg(long = "follow-rc-symlink")]
        follow_rc_symlink: bool,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Emit machine-readable JSON status to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Disable Dock / Launcher auto-start by stripping the managed RC hook and deleting env.sh.
    Disable {
        /// Target shell (auto-detected from $SHELL when omitted).
        #[arg(long, value_enum)]
        shell: Option<CliShell>,
        /// Override shell RC file path.
        #[arg(long = "rc-file")]
        rc_file: Option<PathBuf>,
        /// Follow a symlinked RC file and edit its regular-file target.
        #[arg(long = "follow-rc-symlink")]
        follow_rc_symlink: bool,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Emit machine-readable JSON status to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Inspect Dock / Launcher integration status without modifying files.
    Status {
        /// Target shell (auto-detected from $SHELL when omitted).
        #[arg(long, value_enum)]
        shell: Option<CliShell>,
        /// Override shell RC file path.
        #[arg(long = "rc-file")]
        rc_file: Option<PathBuf>,
        /// Path to config.json (overrides AGY_COMPANION_CONFIG).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Emit machine-readable JSON status to stdout.
        #[arg(long)]
        json: bool,
    },
}

pub fn parse_nonzero_port(raw: &str) -> Result<u16, String> {
    let port: u16 = raw
        .parse()
        .map_err(|_| format!("invalid port '{raw}': expected integer between 1 and 65535"))?;
    if port == 0 {
        return Err("port must be between 1 and 65535 (0 is not allowed)".to_string());
    }
    Ok(port)
}

pub fn parse_watch_pid(raw: &str) -> Result<u32, String> {
    let pid: u32 = raw.parse().map_err(|_| {
        format!(
            "invalid watch PID '{raw}': expected integer between 2 and {}",
            i32::MAX
        )
    })?;
    if pid <= 1 || pid > i32::MAX as u32 {
        return Err(format!(
            "watch PID must be between 2 and {} (got {pid})",
            i32::MAX
        ));
    }
    Ok(pid)
}
