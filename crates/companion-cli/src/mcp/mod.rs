pub(crate) mod fallback;
pub(crate) mod forwarder;
pub mod pid;
#[cfg(test)]
mod tests;
pub(crate) mod upgrade;

pub use forwarder::run_mcp;
pub use pid::{McpPidGuard, McpPidInfo, mcp_pid_filename};
