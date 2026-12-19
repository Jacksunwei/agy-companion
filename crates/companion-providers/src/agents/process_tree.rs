use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::AgentRunError;

pub const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
const TERM_GRACE_TIMEOUT: Duration = Duration::from_millis(250);
const TERM_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[cfg(any(windows, test))]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Configures an async child command to run in its own process group (Unix)
/// and with `CREATE_NO_WINDOW` (Windows) so the entire tree can be terminated
/// without `unsafe` and without flashing console windows on Windows.
pub fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Terminates a spawned child and all of its descendants without `unsafe`.
///
/// - Unix: signals the child's process group (`-<pid>`) with `SIGTERM`, polls briefly
///   for exit, and escalates to `SIGKILL` if any process remains in the group.
/// - Windows: invokes `taskkill /T /F /PID <pid>` with `CREATE_NO_WINDOW`.
pub async fn terminate_process_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    if pid <= 1 || pid > i32::MAX as u32 {
        return;
    }

    #[cfg(unix)]
    {
        let pgid_arg = format!("-{pid}");
        let sent_term = run_kill_command(&["-TERM", "--", &pgid_arg]).await;
        if !sent_term {
            // Process group may already have exited; nothing left to wait for.
            return;
        }
        let deadline = tokio::time::Instant::now() + TERM_GRACE_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if !run_kill_command(&["-0", "--", &pgid_arg]).await {
                return;
            }
            tokio::time::sleep(TERM_POLL_INTERVAL).await;
        }
        let _ = run_kill_command(&["-KILL", "--", &pgid_arg]).await;
    }

    #[cfg(windows)]
    {
        let pid_str = pid.to_string();
        let mut cmd = Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &pid_str])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.status().await;
    }
}

#[cfg(unix)]
async fn run_kill_command(args: &[&str]) -> bool {
    let mut cmd = Command::new("/bin/kill");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.status().await {
        Ok(status) => status.success(),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut fallback = Command::new("kill");
            fallback
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            fallback.status().await.is_ok_and(|s| s.success())
        }
        Err(_) => false,
    }
}

/// Reads a single `\n`-delimited line from an async buffered reader while strictly
/// enforcing `max_bytes` *before* allocating beyond the limit.
///
/// Strips trailing `\r` if present. Returns `Ok(None)` on clean EOF.
pub async fn read_bounded_line<R>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, AgentRunError>
where
    R: AsyncBufRead + Unpin,
{
    let mut accum: Vec<u8> = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            if accum.is_empty() {
                return Ok(None);
            }
            if accum.ends_with(b"\r") {
                accum.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&accum).into_owned()));
        }

        if let Some(newline_pos) = buf.iter().position(|&b| b == b'\n') {
            let line_bytes = newline_pos;
            let total_with_newline = accum.len().saturating_add(line_bytes).saturating_add(1);
            if total_with_newline > max_bytes {
                return Err(AgentRunError::OutputLimitExceeded { max_bytes });
            }
            accum.extend_from_slice(&buf[..line_bytes]);
            reader.consume(newline_pos + 1);
            if accum.ends_with(b"\r") {
                accum.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&accum).into_owned()));
        }

        if accum.len().saturating_add(buf.len()) > max_bytes {
            return Err(AgentRunError::OutputLimitExceeded { max_bytes });
        }
        let len = buf.len();
        accum.extend_from_slice(buf);
        reader.consume(len);
    }
}

/// Drains `stderr` into a bounded tail buffer (`<= max_bytes`), ensuring the child
/// never blocks on a full stderr pipe while preventing unbounded memory growth.
pub async fn read_capped_stderr<R>(mut reader: R, max_bytes: usize) -> String
where
    R: AsyncRead + Unpin,
{
    let mut buf = [0u8; 4096];
    let mut ring: Vec<u8> = Vec::new();
    let mut truncated = false;

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                if max_bytes == 0 {
                    truncated = true;
                    continue;
                }
                if chunk.len() >= max_bytes {
                    ring.clear();
                    ring.extend_from_slice(&chunk[chunk.len() - max_bytes..]);
                    truncated = true;
                } else {
                    let overflow = (ring.len() + chunk.len()).saturating_sub(max_bytes);
                    if overflow > 0 {
                        ring.drain(..overflow);
                        truncated = true;
                    }
                    ring.extend_from_slice(chunk);
                }
            }
            Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&ring).into_owned();
    if truncated {
        format!("...[stderr truncated]...\n{text}")
    } else {
        text
    }
}
