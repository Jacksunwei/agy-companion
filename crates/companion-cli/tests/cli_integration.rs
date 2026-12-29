#![forbid(unsafe_code)]

mod common;

#[path = "cli_integration/agyc_launcher.rs"]
mod agyc_launcher;
#[path = "cli_integration/cli_idle_shutdown.rs"]
mod cli_idle_shutdown;
#[path = "cli_integration/daemon_integration.rs"]
mod daemon_integration;
#[path = "cli_integration/dev_debug.rs"]
mod dev_debug;
#[path = "cli_integration/install_lifecycle.rs"]
mod install_lifecycle;
#[path = "cli_integration/install_symlink_safety.rs"]
mod install_symlink_safety;
#[path = "cli_integration/mcp.rs"]
mod mcp;
#[path = "cli_integration/proxy_lifecycle.rs"]
mod proxy_lifecycle;
#[path = "cli_integration/serve_doctor.rs"]
mod serve_doctor;
#[path = "cli_integration/standalone_ui.rs"]
mod standalone_ui;
#[path = "cli_integration/watch_registry.rs"]
mod watch_registry;
