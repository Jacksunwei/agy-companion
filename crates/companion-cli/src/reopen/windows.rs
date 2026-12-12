//! Windows OS boundary for "Reopen with Companion" (PowerShell CIM queries + WMI process create).

use std::ffi::OsStr;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use winsafe::{HPROCESS, co};

use super::{AntigravityMain, ProcessRow, ReopenPlatform, SpawnedHelper, find_antigravity_main_in};
use crate::process::CREATE_NO_WINDOW;

const CMDLINE_ENV: &str = "AGY_COMPANION_REOPEN_CMDLINE";
const CWD_ENV: &str = "AGY_COMPANION_REOPEN_CWD";
const TOKEN_ENV: &str = "AGY_COMPANION_REOPEN_TOKEN";

/// `Win32_Process.Create` runs the helper as a child of `WmiPrvSE.exe`: outside Antigravity's
/// kill-on-close job, with the user's default environment (no inherited proxy/sidecar vars or
/// secrets). `CreateFlags = 8` is `DETACHED_PROCESS` (no console); `ShowWindow = 0` hides it.
/// The command line and cwd arrive via env vars, so nothing is interpolated into the script.
const SPAWN_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$su = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{ ShowWindow = [uint16]0; CreateFlags = [uint32]8 }
$r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = $env:AGY_COMPANION_REOPEN_CMDLINE; CurrentDirectory = $env:AGY_COMPANION_REOPEN_CWD; ProcessStartupInformation = $su }
if ($r.ReturnValue -ne 0) { [pscustomobject]@{ error = [uint32]$r.ReturnValue } | ConvertTo-Json -Compress; exit 0 }
$p = Get-CimInstance Win32_Process -Filter ('ProcessId = ' + [uint32]$r.ProcessId)
if ($null -eq $p -or $null -eq $p.CreationDate) { [pscustomobject]@{ pid = [uint32]$r.ProcessId; start_token = $null } | ConvertTo-Json -Compress } else { [pscustomobject]@{ pid = [uint32]$r.ProcessId; start_token = [string]$p.CreationDate.ToFileTimeUtc() } | ConvertTo-Json -Compress }"#;

const PROCESS_TABLE_SCRIPT: &str = "$ErrorActionPreference = 'Stop'; Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine | ConvertTo-Json -Compress";

/// A non-inheritable synchronization handle stays bound to this process even if its PID is reused.
pub(super) fn wait_for_exit(pid: u32) -> io::Result<()> {
    let process = match HPROCESS::OpenProcess(co::PROCESS::SYNCHRONIZE, false, pid) {
        Ok(process) => process,
        Err(co::ERROR::INVALID_PARAMETER) => return Ok(()), // Already exited before attachment.
        Err(err) => return Err(io::Error::other(err)),
    };
    tracing::debug!(pid, "attached to watched process");
    match process
        .WaitForSingleObject(None)
        .map_err(io::Error::other)?
    {
        co::WAIT::OBJECT_0 => Ok(()),
        _ => Err(io::Error::other("unexpected process wait result")),
    }
}

pub(super) struct WindowsReopenPlatform;

pub(super) fn run_powershell(script: &str, envs: &[(&str, &OsStr)]) -> Result<String, String> {
    // Under CREATE_NO_WINDOW without a console attached, Windows PowerShell 5.1 defaults
    // [Console]::OutputEncoding to the host OEM codepage, which corrupts non-ASCII paths in
    // ConvertTo-Json output. Force UTF-8 without BOM before running any script.
    let full_script =
        format!("[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n{script}");
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-InputFormat",
        "None",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &full_script,
    ])
    .stdin(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd
        .output()
        .map_err(|err| format!("failed to run powershell.exe: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first_line = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        return match first_line {
            Some(detail) => Err(format!(
                "powershell.exe exited with {}: {detail}",
                output.status
            )),
            None => Err(format!("powershell.exe exited with {}", output.status)),
        };
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[derive(serde::Deserialize)]
struct SpawnOutput {
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    start_token: Option<String>,
    #[serde(default)]
    error: Option<u32>,
}

impl ReopenPlatform for WindowsReopenPlatform {
    fn find_antigravity_main(&self) -> Result<AntigravityMain, String> {
        let raw = run_powershell(PROCESS_TABLE_SCRIPT, &[])?;
        let value: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|err| format!("failed to parse process table: {err}"))?;
        let rows: Vec<ProcessRow> = match value {
            serde_json::Value::Array(items) => items
                .into_iter()
                .filter_map(|item| serde_json::from_value(item).ok())
                .collect(),
            other => serde_json::from_value(other).into_iter().collect(),
        };
        find_antigravity_main_in(&rows, std::process::id()).ok_or_else(|| {
            "Could not find the running Antigravity window this panel belongs to.".to_string()
        })
    }

    fn spawn_helper(&self, command_line: &str, cwd: &Path) -> Result<SpawnedHelper, String> {
        let raw = run_powershell(
            SPAWN_SCRIPT,
            &[
                (CMDLINE_ENV, OsStr::new(command_line)),
                (CWD_ENV, cwd.as_os_str()),
            ],
        )?;
        let parsed: SpawnOutput = serde_json::from_str(&raw)
            .map_err(|err| format!("failed to parse helper spawn result: {err}"))?;
        match parsed {
            SpawnOutput {
                error: Some(code), ..
            } => Err(format!("Win32_Process.Create failed with code {code}")),
            SpawnOutput {
                pid: Some(pid),
                start_token,
                ..
            } if pid > 4 => Ok(SpawnedHelper {
                pid,
                start_token: start_token.filter(|t| !t.is_empty()),
            }),
            _ => Err("helper spawn returned no process id".to_string()),
        }
    }

    fn process_start_token(&self, pid: u32) -> Option<String> {
        if pid <= 4 || pid > i32::MAX as u32 {
            return None;
        }
        let script = format!(
            "$ErrorActionPreference = 'Stop'; $p = Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}'; if ($p -and $p.CreationDate) {{ [string]$p.CreationDate.ToFileTimeUtc() }}"
        );
        run_powershell(&script, &[]).ok().filter(|t| !t.is_empty())
    }

    fn kill_process(&self, pid: u32, start_token: &str) {
        if pid <= 4 || pid > i32::MAX as u32 || pid == std::process::id() || start_token.is_empty()
        {
            return;
        }
        let script = format!(
            "$ErrorActionPreference = 'Stop'; $p = Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}'; if ($p -and $p.CreationDate -and ([string]$p.CreationDate.ToFileTimeUtc() -eq $env:{TOKEN_ENV})) {{ $null = Invoke-CimMethod -InputObject $p -MethodName Terminate }}"
        );
        let _ = run_powershell(&script, &[(TOKEN_ENV, OsStr::new(start_token))]);
    }
}
