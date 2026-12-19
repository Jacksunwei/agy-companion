use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::fs_safe::{self, FsError};
use companion_core::{
    AgentProviderId, AuthStore, CODEX_AUTH_FILENAME, CODEX_REFRESH_LOCK_FILENAME, Config,
    DEFAULT_LISTEN_PORT, FileAuthStore, GEMINI_AUTH_FILENAME, GROK_BUILD_AUTH_FILENAME,
    InstallChannel, MAX_AUTH_FILE_BYTES, OLLAMA_AUTH_FILENAME, OPENCODE_GO_AUTH_FILENAME,
    OPENROUTER_AUTH_FILENAME, PROTOCOL_VERSION, ProxyHealthSummary, SemVer,
    auth_dir_for_config_path, is_placeholder_api_key, load_update_state, sanitize_base_url,
    sanitize_check_error, update_state_path,
};
use companion_providers::LoopbackProxyClient;
use companion_providers::agents::claude::resolve_claude_binary;
use companion_providers::agents::codex::resolve_codex_binary;
use companion_providers::agents::grok_build::{resolve_grok_sdk, resolve_node_binary};
use companion_providers::agents::probe::probe_agent_with_env;
use companion_providers::agents::{AgentHarnessRuntimeStatus, AgentRuntimeEnv};
use serde::{Deserialize, Serialize};

use crate::daemon::resolve_runtime_data_dir;
use crate::{CliError, MAX_CONFIG_FILE_BYTES, resolve_cli_config_path};

pub use companion_providers::{
    HealthEvaluation, MAX_PROBE_BODY_BYTES as MAX_HEALTH_BODY_BYTES,
    evaluate_health as evaluate_health_response,
};

pub const GEMINI_API_KEY_ENV: &str = "GEMINI_API_KEY";
pub const GOOGLE_GEMINI_BASE_URL_ENV: &str = "GOOGLE_GEMINI_BASE_URL";
pub const DEFAULT_HEALTH_TIMEOUT_SECS: u64 = 3;
pub const DEFAULT_HEALTH_CONNECT_TIMEOUT_SECS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvKeyState {
    Unset,
    Placeholder,
    Set,
    SetInvalidUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvUrlState {
    Unset,
    Set(String),
    SetInvalidUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorEnv {
    pub gemini_api_key: EnvKeyState,
    pub google_gemini_base_url: EnvUrlState,
}

impl DoctorEnv {
    pub fn from_process() -> Self {
        let gemini_api_key = match std::env::var_os(GEMINI_API_KEY_ENV) {
            None => EnvKeyState::Unset,
            Some(os_val) => match os_val.to_str() {
                Some(s) if s.trim().is_empty() => EnvKeyState::Unset,
                Some(s) if is_placeholder_api_key(s) => EnvKeyState::Placeholder,
                Some(_) => EnvKeyState::Set,
                None => EnvKeyState::SetInvalidUtf8,
            },
        };

        let google_gemini_base_url = match std::env::var_os(GOOGLE_GEMINI_BASE_URL_ENV) {
            None => EnvUrlState::Unset,
            Some(os_val) => match os_val.to_str() {
                Some(s) if s.trim().is_empty() => EnvUrlState::Unset,
                Some(s) => EnvUrlState::Set(s.trim().to_string()),
                None => EnvUrlState::SetInvalidUtf8,
            },
        };

        Self {
            gemini_api_key,
            google_gemini_base_url,
        }
    }

    pub fn from_raw_values(api_key: Option<&str>, base_url: Option<&str>) -> Self {
        let gemini_api_key = match api_key {
            Some(val) if val.trim().is_empty() => EnvKeyState::Unset,
            Some(val) if is_placeholder_api_key(val) => EnvKeyState::Placeholder,
            Some(_) => EnvKeyState::Set,
            None => EnvKeyState::Unset,
        };
        let google_gemini_base_url = match base_url {
            Some(val) if !val.trim().is_empty() => EnvUrlState::Set(val.trim().to_string()),
            _ => EnvUrlState::Unset,
        };

        Self {
            gemini_api_key,
            google_gemini_base_url,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Info,
    Fail,
    Skip,
}

impl CheckStatus {
    fn tag(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub critical: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSummary {
    pub gemini_api_key_set: bool,
    pub google_gemini_base_url_set: bool,
    pub google_gemini_base_url_matches_proxy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub binary_version: String,
    pub expected_protocol_version: u32,
    pub config_path: String,
    pub target_port: u16,
    pub proxy: ProxyHealthSummary,
    pub version_skew: bool,
    pub protocol_skew: bool,
    pub env: EnvSummary,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub config_override: Option<PathBuf>,
    pub port_override: Option<u16>,
    pub binary_version: String,
    pub expected_protocol_version: u32,
    pub health_timeout: Duration,
    pub health_connect_timeout: Duration,
}

impl Default for DoctorOptions {
    fn default() -> Self {
        Self {
            config_override: None,
            port_override: None,
            binary_version: env!("CARGO_PKG_VERSION").to_string(),
            expected_protocol_version: PROTOCOL_VERSION,
            health_timeout: Duration::from_secs(DEFAULT_HEALTH_TIMEOUT_SECS),
            health_connect_timeout: Duration::from_secs(DEFAULT_HEALTH_CONNECT_TIMEOUT_SECS),
        }
    }
}

enum AuthFileInspection {
    Missing,
    Present {
        #[cfg(unix)]
        mode: u32,
        perm_err: Option<String>,
    },
    Rejected {
        perm_err: String,
        file_err: String,
    },
}

fn inspect_auth_file(auth_dir: &Path, filename: &str, rel_label: &str) -> AuthFileInspection {
    let path = auth_dir.join(filename);
    match fs_safe::inspect_regular_file_if_exists(&path, Some(MAX_AUTH_FILE_BYTES)) {
        Ok(None) => AuthFileInspection::Missing,
        Ok(Some(file_meta)) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                let mode = file_meta.permissions().mode() & 0o7777;
                let perm_err = if (mode & 0o077) == 0 && (mode & 0o7000) == 0 {
                    None
                } else {
                    Some(format!(
                        "insecure {rel_label} permissions {mode:04o}; run `chmod 600` on {rel_label}"
                    ))
                };
                AuthFileInspection::Present { mode, perm_err }
            }
            #[cfg(not(unix))]
            {
                let _ = file_meta;
                AuthFileInspection::Present { perm_err: None }
            }
        }
        Err(FsError::SymlinkRejected { .. }) => AuthFileInspection::Rejected {
            perm_err: format!(
                "{rel_label} is a symlink (rejected for security); use a regular file with chmod 600"
            ),
            file_err: format!("refused to load symlinked {rel_label}"),
        },
        Err(FsError::NotRegularFile { .. }) => AuthFileInspection::Rejected {
            perm_err: format!("{rel_label} is not a regular file"),
            file_err: format!("refused to load non-regular {rel_label}"),
        },
        Err(FsError::SizeLimitExceeded { max_bytes, .. }) => AuthFileInspection::Rejected {
            perm_err: format!("{rel_label} exceeds maximum allowed size ({max_bytes} bytes)"),
            file_err: format!("refused to load oversized {rel_label}"),
        },
        Err(FsError::Io { source, .. }) => AuthFileInspection::Rejected {
            perm_err: format!("unable to inspect {rel_label} metadata: {}", source.kind()),
            file_err: format!("{rel_label} metadata unreadable"),
        },
        Err(err) => {
            let msg = err.to_string();
            AuthFileInspection::Rejected {
                perm_err: msg.clone(),
                file_err: msg,
            }
        }
    }
}

fn current_utc_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub async fn run_doctor(options: DoctorOptions, env: DoctorEnv) -> Result<DoctorReport, CliError> {
    let agent_env = AgentRuntimeEnv {
        timeout_override: Some(Duration::from_secs(2)),
        ..AgentRuntimeEnv::from_process()
    };
    run_doctor_with_agent_env(options, env, agent_env).await
}

pub async fn run_doctor_with_agent_env(
    options: DoctorOptions,
    env: DoctorEnv,
    agent_env: AgentRuntimeEnv,
) -> Result<DoctorReport, CliError> {
    if options.port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let mut checks = Vec::with_capacity(8);
    let mut loaded_config: Option<Config> = None;
    let mut resolved_config_path: Option<PathBuf> = None;

    let config_path_display = match resolve_cli_config_path(options.config_override.as_deref()) {
        Ok(config_path) => {
            resolved_config_path = Some(config_path.clone());
            let display = config_path.display().to_string();
            match fs_safe::inspect_regular_file_if_exists(&config_path, Some(MAX_CONFIG_FILE_BYTES))
            {
                Ok(None) => {
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "config file not present; using defaults".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "config file not present; using defaults".to_string(),
                    });
                }
                Err(FsError::SymlinkRejected { .. }) => {
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "config path is a symlink (rejected for security); use a regular file with chmod 600".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load symlinked config file".to_string(),
                    });
                }
                Err(FsError::NotRegularFile { .. }) => {
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "config path is not a regular file".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load non-regular config file".to_string(),
                    });
                }
                Err(FsError::SizeLimitExceeded { max_bytes, .. }) => {
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: format!(
                            "config file exceeds maximum allowed size ({max_bytes} bytes)"
                        ),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load oversized config file".to_string(),
                    });
                }
                Err(FsError::Io { source, .. }) => {
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: format!(
                            "unable to inspect config file metadata: {}",
                            source.kind()
                        ),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "config file metadata unreadable".to_string(),
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    checks.push(DoctorCheck {
                        name: "config_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "config".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg,
                    });
                }
                Ok(Some(meta)) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;

                        let mode = meta.permissions().mode() & 0o7777;
                        if (mode & 0o077) == 0 && (mode & 0o7000) == 0 {
                            checks.push(DoctorCheck {
                                name: "config_permissions".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: format!("permissions {mode:04o} are owner-only"),
                            });
                        } else {
                            checks.push(DoctorCheck {
                                name: "config_permissions".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: format!(
                                    "insecure config permissions {mode:04o}; run `chmod 600` on the config file"
                                ),
                            });
                        }
                    }

                    #[cfg(not(unix))]
                    {
                        let _ = meta;
                        checks.push(DoctorCheck {
                            name: "config_permissions".to_string(),
                            status: CheckStatus::Pass,
                            critical: true,
                            message: "Unix permission check not applicable on this platform"
                                .to_string(),
                        });
                    }

                    match Config::load_or_default(&config_path) {
                        Ok(cfg) => {
                            checks.push(DoctorCheck {
                                name: "config".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: format!(
                                    "valid config (schema_version {})",
                                    cfg.schema_version
                                ),
                            });
                            loaded_config = Some(cfg);
                        }
                        Err(err) => {
                            checks.push(DoctorCheck {
                                name: "config".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: err.to_string(),
                            });
                        }
                    }
                }
            }
            display
        }
        Err(err) => {
            checks.push(DoctorCheck {
                name: "config_permissions".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "config".to_string(),
                status: CheckStatus::Fail,
                critical: true,
                message: err.to_string(),
            });
            "<invalid>".to_string()
        }
    };

    let mut has_stored_gemini_key = false;
    let mut has_valid_codex_auth = false;
    let mut has_valid_ollama_auth = false;
    let mut has_valid_openrouter_auth = false;
    let mut has_valid_opencode_go_auth = false;
    let mut has_valid_grok_build_auth = false;
    match resolved_config_path.as_deref() {
        None => {
            checks.push(DoctorCheck {
                name: "auth_permissions".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_gemini".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_codex".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_opencode_go".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_ollama".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_openrouter".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
            checks.push(DoctorCheck {
                name: "auth_grok_build".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because config path is invalid".to_string(),
            });
        }
        Some(config_path) => match auth_dir_for_config_path(config_path) {
            Err(err) => {
                let msg = err.to_string();
                checks.push(DoctorCheck {
                    name: "auth_permissions".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_gemini".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_codex".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_opencode_go".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_ollama".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_openrouter".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg.clone(),
                });
                checks.push(DoctorCheck {
                    name: "auth_grok_build".to_string(),
                    status: CheckStatus::Fail,
                    critical: true,
                    message: msg,
                });
            }
            Ok(auth_dir) => match fs_safe::inspect_existing_dir(&auth_dir) {
                Ok(None) => {
                    checks.push(DoctorCheck {
                        name: "auth_permissions".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "auth directory not present; no stored provider credentials"
                            .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_gemini".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "Gemini credentials file not present".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_codex".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "OpenAI Codex credentials file not present".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_opencode_go".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "OpenCode Go credentials file not present".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_ollama".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "Ollama credentials file not present".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_openrouter".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "OpenRouter credentials file not present".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_grok_build".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "Grok Build credentials file not present".to_string(),
                    });
                }
                Err(FsError::SymlinkRejected { .. }) => {
                    checks.push(DoctorCheck {
                        name: "auth_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory is a symlink (rejected for security); use a real directory with chmod 700".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_gemini".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load Gemini credentials from symlinked auth directory"
                            .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_codex".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message:
                            "refused to load OpenAI Codex credentials from symlinked auth directory"
                                .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_opencode_go".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message:
                            "refused to load OpenCode Go credentials from symlinked auth directory"
                                .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_ollama".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load Ollama credentials from symlinked auth directory"
                            .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_openrouter".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message:
                            "refused to load OpenRouter credentials from symlinked auth directory"
                                .to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_grok_build".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message:
                            "refused to load Grok Build credentials from symlinked auth directory"
                                .to_string(),
                    });
                }
                Err(FsError::NotDirectory { .. }) => {
                    checks.push(DoctorCheck {
                        name: "auth_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_gemini".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load Gemini credentials because auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_codex".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load OpenAI Codex credentials because auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_opencode_go".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load OpenCode Go credentials because auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_ollama".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load Ollama credentials because auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_openrouter".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load OpenRouter credentials because auth path is not a directory".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_grok_build".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load Grok Build credentials because auth path is not a directory".to_string(),
                    });
                }
                Err(FsError::Io { source, .. }) => {
                    checks.push(DoctorCheck {
                        name: "auth_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: format!(
                            "unable to inspect auth directory metadata: {}",
                            source.kind()
                        ),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_gemini".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_codex".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_opencode_go".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_ollama".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_openrouter".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_grok_build".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "auth directory metadata unreadable".to_string(),
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    checks.push(DoctorCheck {
                        name: "auth_permissions".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_gemini".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_codex".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_opencode_go".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_ollama".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_openrouter".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg.clone(),
                    });
                    checks.push(DoctorCheck {
                        name: "auth_grok_build".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: msg,
                    });
                }
                Ok(Some(dir_meta)) => {
                    let mut perm_errors: Vec<String> = Vec::new();
                    #[cfg(unix)]
                    let dir_mode = {
                        use std::os::unix::fs::PermissionsExt;

                        let mode = dir_meta.permissions().mode() & 0o7777;
                        if (mode & 0o077) != 0 || (mode & 0o7000) != 0 {
                            perm_errors.push(format!(
                                "insecure auth directory permissions {mode:04o}; run `chmod 700` on the auth directory"
                            ));
                        }
                        mode
                    };
                    #[cfg(not(unix))]
                    let _ = dir_meta;

                    let gemini_insp =
                        inspect_auth_file(&auth_dir, GEMINI_AUTH_FILENAME, "auth/gemini.json");
                    let codex_insp =
                        inspect_auth_file(&auth_dir, CODEX_AUTH_FILENAME, "auth/codex.json");
                    let lock_insp = inspect_auth_file(
                        &auth_dir,
                        CODEX_REFRESH_LOCK_FILENAME,
                        "auth/.codex-refresh.lock",
                    );
                    let ollama_insp =
                        inspect_auth_file(&auth_dir, OLLAMA_AUTH_FILENAME, "auth/ollama.json");
                    let openrouter_insp = inspect_auth_file(
                        &auth_dir,
                        OPENROUTER_AUTH_FILENAME,
                        "auth/openrouter.json",
                    );
                    let opencode_go_insp = inspect_auth_file(
                        &auth_dir,
                        OPENCODE_GO_AUTH_FILENAME,
                        "auth/opencode-go.json",
                    );
                    let grok_build_insp = inspect_auth_file(
                        &auth_dir,
                        GROK_BUILD_AUTH_FILENAME,
                        "auth/grok-build.json",
                    );

                    #[cfg(unix)]
                    let mut ok_parts: Vec<String> =
                        vec![format!("auth directory ({dir_mode:04o})")];

                    for (label, insp) in [
                        ("auth/gemini.json", &gemini_insp),
                        ("auth/codex.json", &codex_insp),
                        ("auth/.codex-refresh.lock", &lock_insp),
                        ("auth/ollama.json", &ollama_insp),
                        ("auth/openrouter.json", &openrouter_insp),
                        ("auth/opencode-go.json", &opencode_go_insp),
                        ("auth/grok-build.json", &grok_build_insp),
                    ] {
                        match insp {
                            AuthFileInspection::Missing => {}
                            AuthFileInspection::Present {
                                #[cfg(unix)]
                                mode,
                                perm_err,
                            } => {
                                if let Some(err) = perm_err {
                                    perm_errors.push(err.clone());
                                } else {
                                    #[cfg(unix)]
                                    ok_parts.push(format!("{label} ({mode:04o})"));
                                    #[cfg(not(unix))]
                                    let _ = label;
                                }
                            }
                            AuthFileInspection::Rejected { perm_err, .. } => {
                                perm_errors.push(perm_err.clone());
                            }
                        }
                    }

                    if !perm_errors.is_empty() {
                        checks.push(DoctorCheck {
                            name: "auth_permissions".to_string(),
                            status: CheckStatus::Fail,
                            critical: true,
                            message: perm_errors.join("; "),
                        });
                    } else {
                        #[cfg(unix)]
                        let msg = format!("{} permissions are owner-only", ok_parts.join(" and "));
                        #[cfg(not(unix))]
                        let msg =
                            "Unix permission check not applicable on this platform".to_string();
                        checks.push(DoctorCheck {
                            name: "auth_permissions".to_string(),
                            status: CheckStatus::Pass,
                            critical: true,
                            message: msg,
                        });
                    }

                    // Gemini credentials check
                    match gemini_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_gemini".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "Gemini credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_gemini".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_gemini())
                            {
                                Ok(Some(_)) => {
                                    has_stored_gemini_key = true;
                                    checks.push(DoctorCheck {
                                        name: "auth_gemini".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Gemini credentials valid (stored in auth/gemini.json)"
                                                .to_string(),
                                    });
                                }
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_gemini".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Gemini credentials file contains no active API key"
                                                .to_string(),
                                    });
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_gemini".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // OpenAI Codex credentials check
                    match codex_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_codex".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "OpenAI Codex credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_codex".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_codex())
                            {
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_codex".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message: "OpenAI Codex credentials file not present"
                                            .to_string(),
                                    });
                                }
                                Ok(Some(creds)) => {
                                    let now_ms = current_utc_epoch_ms();
                                    if creds.expires_at_ms > now_ms {
                                        has_valid_codex_auth = true;
                                        let mut details: Vec<String> = Vec::new();
                                        if let Some(ref plan) = creds.plan_type {
                                            details.push(format!("plan: {plan}"));
                                        }
                                        if let Some(hint) = creds.account_hint() {
                                            details.push(format!("account: {hint}"));
                                        }
                                        if let Some(exp) = creds.expires_at_rfc3339() {
                                            details.push(format!("expires: {exp}"));
                                        }
                                        let suffix = if details.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" ({})", details.join(", "))
                                        };
                                        checks.push(DoctorCheck {
                                            name: "auth_codex".to_string(),
                                            status: CheckStatus::Pass,
                                            critical: true,
                                            message: format!(
                                                "OpenAI Codex credentials valid in auth/codex.json{suffix}"
                                            ),
                                        });
                                    } else {
                                        checks.push(DoctorCheck {
                                            name: "auth_codex".to_string(),
                                            status: CheckStatus::Warn,
                                            critical: false,
                                            message: "OpenAI Codex session expired (auth/codex.json) — will refresh on next request or sign in again in Antigravity Companion".to_string(),
                                        });
                                    }
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_codex".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // Ollama credentials check
                    match ollama_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_ollama".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "Ollama credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_ollama".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_ollama())
                            {
                                Ok(Some(_)) => {
                                    has_valid_ollama_auth = true;
                                    checks.push(DoctorCheck {
                                        name: "auth_ollama".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Ollama credentials valid (stored in auth/ollama.json)"
                                                .to_string(),
                                    });
                                }
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_ollama".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Ollama credentials file contains no active API key"
                                                .to_string(),
                                    });
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_ollama".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // OpenRouter credentials check
                    match openrouter_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_openrouter".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "OpenRouter credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_openrouter".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_openrouter())
                            {
                                Ok(Some(_)) => {
                                    has_valid_openrouter_auth = true;
                                    checks.push(DoctorCheck {
                                        name: "auth_openrouter".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "OpenRouter credentials valid (stored in auth/openrouter.json)"
                                                .to_string(),
                                    });
                                }
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_openrouter".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "OpenRouter credentials file contains no active API key"
                                                .to_string(),
                                    });
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_openrouter".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // OpenCode Go credentials check
                    match opencode_go_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_opencode_go".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "OpenCode Go credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_opencode_go".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_opencode_go())
                            {
                                Ok(Some(_)) => {
                                    has_valid_opencode_go_auth = true;
                                    checks.push(DoctorCheck {
                                        name: "auth_opencode_go".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "OpenCode Go credentials valid (stored in auth/opencode-go.json)"
                                                .to_string(),
                                    });
                                }
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_opencode_go".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "OpenCode Go credentials file contains no active API key"
                                                .to_string(),
                                    });
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_opencode_go".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // Grok Build credentials check
                    match grok_build_insp {
                        AuthFileInspection::Missing => {
                            checks.push(DoctorCheck {
                                name: "auth_grok_build".to_string(),
                                status: CheckStatus::Pass,
                                critical: true,
                                message: "Grok Build credentials file not present".to_string(),
                            });
                        }
                        AuthFileInspection::Rejected { file_err, .. } => {
                            checks.push(DoctorCheck {
                                name: "auth_grok_build".to_string(),
                                status: CheckStatus::Fail,
                                critical: true,
                                message: file_err,
                            });
                        }
                        AuthFileInspection::Present { .. } => {
                            match FileAuthStore::for_config_path(config_path)
                                .and_then(|store| store.load_grok_build())
                            {
                                Ok(Some(_)) => {
                                    has_valid_grok_build_auth = true;
                                    checks.push(DoctorCheck {
                                        name: "auth_grok_build".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Grok Build credentials valid (stored in auth/grok-build.json)"
                                                .to_string(),
                                    });
                                }
                                Ok(None) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_grok_build".to_string(),
                                        status: CheckStatus::Pass,
                                        critical: true,
                                        message:
                                            "Grok Build credentials file contains no active API key"
                                                .to_string(),
                                    });
                                }
                                Err(err) => {
                                    checks.push(DoctorCheck {
                                        name: "auth_grok_build".to_string(),
                                        status: CheckStatus::Fail,
                                        critical: true,
                                        message: err.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            },
        },
    }

    let target_port = options
        .port_override
        .or_else(|| loaded_config.as_ref().map(|c| c.proxy.port.get()))
        .unwrap_or(DEFAULT_LISTEN_PORT);

    let probe_result =
        match LoopbackProxyClient::new(options.health_timeout, options.health_connect_timeout) {
            Ok(client) => client
                .probe_health(target_port, None)
                .await
                .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        };

    let (proxy_summary, version_skew, protocol_skew) = match probe_result {
        Ok(health) => {
            let eval = evaluate_health_response(
                &health,
                &options.binary_version,
                options.expected_protocol_version,
            );
            checks.push(DoctorCheck {
                name: "proxy_health".to_string(),
                status: if eval.status_ok {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                critical: true,
                message: eval.health_message,
            });
            checks.push(DoctorCheck {
                name: "version_match".to_string(),
                status: if eval.version_skew || eval.protocol_skew {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Pass
                },
                critical: true,
                message: eval.version_message,
            });
            let summary = ProxyHealthSummary::from_health(&health);
            (summary, eval.version_skew, eval.protocol_skew)
        }
        Err(err_msg) => {
            checks.push(DoctorCheck {
                name: "proxy_health".to_string(),
                status: CheckStatus::Fail,
                critical: true,
                message: err_msg.clone(),
            });
            checks.push(DoctorCheck {
                name: "version_match".to_string(),
                status: CheckStatus::Skip,
                critical: true,
                message: "skipped because proxy /health did not return a valid response"
                    .to_string(),
            });
            let summary = ProxyHealthSummary::unreachable(err_msg);
            (summary, false, false)
        }
    };

    let gemini_api_key_set = matches!(
        env.gemini_api_key,
        EnvKeyState::Set | EnvKeyState::SetInvalidUtf8
    );
    let has_gemini_configured =
        has_stored_gemini_key || matches!(env.gemini_api_key, EnvKeyState::Set);
    let has_codex_configured = has_valid_codex_auth;
    let has_ollama_configured = has_valid_ollama_auth;
    let has_ollama_local_configured = loaded_config
        .as_ref()
        .is_some_and(|c| c.providers.ollama_local.enabled);
    let has_openrouter_configured = has_valid_openrouter_auth;
    let has_opencode_go_configured = has_valid_opencode_go_auth;
    let mut alt_parts: Vec<&str> = Vec::with_capacity(5);
    if has_codex_configured {
        alt_parts.push("OpenAI Codex in auth/codex.json");
    }
    if has_ollama_configured {
        alt_parts.push("Ollama in auth/ollama.json");
    }
    if has_ollama_local_configured {
        alt_parts.push("Ollama Local in config.json");
    }
    if has_openrouter_configured {
        alt_parts.push("OpenRouter in auth/openrouter.json");
    }
    if has_opencode_go_configured {
        alt_parts.push("OpenCode Go in auth/opencode-go.json");
    }
    let alt_provider_summary: Option<String> = match alt_parts.as_slice() {
        [] => None,
        [only] => Some(only.replacen(" in ", " is configured in ", 1)),
        [a, b] => Some(format!("{a} and {b}")),
        [head @ .., last] => Some(format!("{}, and {last}", head.join(", "))),
    };
    let (api_key_status, api_key_message) = match env.gemini_api_key {
        EnvKeyState::Set => (CheckStatus::Pass, "GEMINI_API_KEY is set".to_string()),
        EnvKeyState::SetInvalidUtf8 => (
            CheckStatus::Warn,
            "GEMINI_API_KEY is set (invalid UTF-8)".to_string(),
        ),
        EnvKeyState::Placeholder if has_stored_gemini_key => (
            CheckStatus::Pass,
            "GEMINI_API_KEY is set to the local proxy placeholder (using API key saved in auth/gemini.json)"
                .to_string(),
        ),
        EnvKeyState::Placeholder if alt_provider_summary.is_some() => (
            CheckStatus::Info,
            format!(
                "GEMINI_API_KEY is set to the local proxy placeholder ({})",
                alt_provider_summary.as_deref().unwrap_or_default()
            ),
        ),
        EnvKeyState::Placeholder => (
            CheckStatus::Warn,
            "GEMINI_API_KEY is set to the local proxy placeholder and no API key is saved in auth/gemini.json"
                .to_string(),
        ),
        EnvKeyState::Unset if has_stored_gemini_key => (
            CheckStatus::Pass,
            "GEMINI_API_KEY is unset (using API key saved in auth/gemini.json)".to_string(),
        ),
        EnvKeyState::Unset if alt_provider_summary.is_some() => (
            CheckStatus::Info,
            format!(
                "GEMINI_API_KEY is unset ({})",
                alt_provider_summary.as_deref().unwrap_or_default()
            ),
        ),
        EnvKeyState::Unset => (
            CheckStatus::Warn,
            "GEMINI_API_KEY is unset and no API key is saved in auth/gemini.json".to_string(),
        ),
    };
    checks.push(DoctorCheck {
        name: "env_gemini_api_key".to_string(),
        status: api_key_status,
        critical: false,
        message: api_key_message,
    });

    let mut active_providers = Vec::with_capacity(6);
    if has_gemini_configured {
        active_providers.push("Google AI Studio (Gemini)");
    }
    if has_codex_configured {
        active_providers.push("OpenAI Codex");
    }
    if has_ollama_configured {
        active_providers.push("Ollama");
    }
    if has_ollama_local_configured {
        active_providers.push("Ollama Local");
    }
    if has_openrouter_configured {
        active_providers.push("OpenRouter");
    }
    if has_opencode_go_configured {
        active_providers.push("OpenCode Go");
    }
    let (provider_auth_status, provider_auth_message) = if active_providers.is_empty() {
        (
            CheckStatus::Warn,
            "no active provider credentials configured (configure Google AI Studio, sign in with OpenAI Codex, or add an Ollama or OpenCode Go API key in Antigravity Companion)"
                .to_string(),
        )
    } else {
        (
            CheckStatus::Pass,
            format!("configured providers: {}", active_providers.join(", ")),
        )
    };
    checks.push(DoctorCheck {
        name: "provider_auth".to_string(),
        status: provider_auth_status,
        critical: false,
        message: provider_auth_message,
    });

    let (base_url_set, base_url_matches_proxy, base_url_status, base_url_message) = match env
        .google_gemini_base_url
    {
        EnvUrlState::Unset => (
            false,
            false,
            CheckStatus::Info,
            format!(
                "GOOGLE_GEMINI_BASE_URL is unset (set to http://127.0.0.1:{target_port} or use customModelsConfig)"
            ),
        ),
        EnvUrlState::SetInvalidUtf8 => (
            true,
            false,
            CheckStatus::Warn,
            "GOOGLE_GEMINI_BASE_URL is set (invalid UTF-8)".to_string(),
        ),
        EnvUrlState::Set(raw) => match sanitize_base_url(&raw, target_port) {
            Some((sanitized, true)) => (
                true,
                true,
                CheckStatus::Pass,
                format!("GOOGLE_GEMINI_BASE_URL targets local proxy ({sanitized})"),
            ),
            Some((sanitized, false)) => (
                true,
                false,
                CheckStatus::Warn,
                format!(
                    "GOOGLE_GEMINI_BASE_URL ({sanitized}) does not target http://127.0.0.1:{target_port}"
                ),
            ),
            None => (
                true,
                false,
                CheckStatus::Warn,
                "GOOGLE_GEMINI_BASE_URL is set but is not a valid http/https URL".to_string(),
            ),
        },
    };
    checks.push(DoctorCheck {
        name: "env_google_gemini_base_url".to_string(),
        status: base_url_status,
        critical: false,
        message: base_url_message,
    });

    let (update_status, update_status_message) = {
        let default_cfg = Config::default();
        let cfg_ref = loaded_config.as_ref().unwrap_or(&default_cfg);
        let auto_check_label = if crate::update_manager::is_update_check_disabled_by_env() {
            "auto-check: disabled by env"
        } else if cfg_ref.check_for_updates == Some(false) {
            "auto-check: off"
        } else {
            "auto-check: on"
        };
        let now_ms = current_utc_epoch_ms();
        match resolve_runtime_data_dir(cfg_ref) {
            Ok(data_dir) => {
                let state_path = update_state_path(&data_dir);
                match load_update_state(&state_path) {
                    Ok(Some(state)) => {
                        let channel = state.install_channel;
                        let checked_age = format_checked_age(state.checked_at_ms, now_ms);
                        let err_suffix = state
                            .last_check_error
                            .as_deref()
                            .map(sanitize_check_error)
                            .filter(|s| !s.is_empty())
                            .map(|e| format!("; last check error: {e}"))
                            .unwrap_or_default();
                        match state.latest_version.as_deref() {
                            Some(latest_raw) => match (
                                SemVer::parse(latest_raw),
                                SemVer::parse(&options.binary_version),
                            ) {
                                (Ok(latest), Ok(current))
                                    if !latest.is_prerelease() && latest > current =>
                                {
                                    (
                                        CheckStatus::Warn,
                                        format!(
                                            "channel: {channel}; {auto_check_label}; {checked_age}; update available: v{latest} (current v{}) — run `{}`{err_suffix}",
                                            options.binary_version,
                                            channel.fallback_command()
                                        ),
                                    )
                                }
                                (Ok(latest), _) => (
                                    CheckStatus::Info,
                                    format!(
                                        "channel: {channel}; {auto_check_label}; {checked_age}; up to date (cached latest v{latest}){err_suffix}"
                                    ),
                                ),
                                (Err(_), _) => (
                                    CheckStatus::Info,
                                    format!(
                                        "channel: {channel}; {auto_check_label}; {checked_age}; cached latest version '{latest_raw}' is not valid SemVer{err_suffix}"
                                    ),
                                ),
                            },
                            None => (
                                CheckStatus::Info,
                                format!(
                                    "channel: {channel}; {auto_check_label}; {checked_age}; no cached update check yet{err_suffix}"
                                ),
                            ),
                        }
                    }
                    Ok(None) => (
                        CheckStatus::Info,
                        format!(
                            "channel: {} (default); {auto_check_label}; no cached update check yet",
                            InstallChannel::default()
                        ),
                    ),
                    Err(err) => (
                        CheckStatus::Info,
                        format!("{auto_check_label}; cached update state unreadable: {err}"),
                    ),
                }
            }
            Err(err) => (
                CheckStatus::Info,
                format!("{auto_check_label}; unable to resolve update state directory: {err}"),
            ),
        }
    };
    checks.push(DoctorCheck {
        name: "update_status".to_string(),
        status: update_status,
        critical: false,
        message: update_status_message,
    });

    let agent_providers_check = evaluate_agent_providers_check(
        loaded_config.as_ref(),
        has_valid_grok_build_auth,
        &agent_env,
    )
    .await;
    checks.push(agent_providers_check);

    let ok = !checks
        .iter()
        .any(|check| check.critical && check.status == CheckStatus::Fail);

    Ok(DoctorReport {
        ok,
        binary_version: options.binary_version,
        expected_protocol_version: options.expected_protocol_version,
        config_path: config_path_display,
        target_port,
        proxy: proxy_summary,
        version_skew,
        protocol_skew,
        env: EnvSummary {
            gemini_api_key_set,
            google_gemini_base_url_set: base_url_set,
            google_gemini_base_url_matches_proxy: base_url_matches_proxy,
        },
        checks,
    })
}

fn format_agent_provider_summary(
    id: AgentProviderId,
    enabled: bool,
    status: &AgentHarnessRuntimeStatus,
) -> (bool, String) {
    let state_label = if enabled { "enabled" } else { "disabled" };
    let ready = if id == AgentProviderId::GrokBuild {
        status.runtime_ready && status.authenticated
    } else {
        status.runtime_ready
    };

    let detail = if ready {
        match status.cli_version.as_deref() {
            Some(ver) if !ver.trim().is_empty() => format!("ready {ver}"),
            _ => "ready".to_string(),
        }
    } else if !status.cli_found {
        match id {
            AgentProviderId::GrokBuild => "node missing".to_string(),
            AgentProviderId::Codex | AgentProviderId::Claude => "CLI not found".to_string(),
        }
    } else if id == AgentProviderId::GrokBuild && !status.runtime_ready {
        "runtime missing".to_string()
    } else if !status.authenticated {
        match id {
            AgentProviderId::GrokBuild => "API key missing".to_string(),
            AgentProviderId::Codex | AgentProviderId::Claude => "not signed in".to_string(),
        }
    } else {
        "not ready".to_string()
    };

    (ready, format!("{}: {state_label} ({detail})", id.as_str()))
}

fn format_disabled_agent_summary(
    id: AgentProviderId,
    runtime_dir: &Path,
    has_valid_grok_build_auth: bool,
    agent_env: &AgentRuntimeEnv,
) -> String {
    let detail = match id {
        AgentProviderId::Codex => {
            if resolve_codex_binary(agent_env).is_some() {
                "CLI found"
            } else {
                "CLI not found"
            }
        }
        AgentProviderId::Claude => {
            if resolve_claude_binary(agent_env).is_some() {
                "CLI found"
            } else {
                "CLI not found"
            }
        }
        AgentProviderId::GrokBuild => {
            let has_node = resolve_node_binary(agent_env).is_some();
            let has_sdk = resolve_grok_sdk(runtime_dir, agent_env).is_some();
            match (has_node, has_sdk, has_valid_grok_build_auth) {
                (false, _, _) => "node missing",
                (true, false, _) => "runtime missing",
                (true, true, false) => "API key missing",
                (true, true, true) => "ready",
            }
        }
    };
    format!("{}: disabled ({detail})", id.as_str())
}

async fn evaluate_agent_providers_check(
    loaded_config: Option<&Config>,
    has_valid_grok_build_auth: bool,
    agent_env: &AgentRuntimeEnv,
) -> DoctorCheck {
    let default_cfg = Config::default();
    let cfg_ref = loaded_config.unwrap_or(&default_cfg);
    let runtime_dir = resolve_runtime_data_dir(cfg_ref).unwrap_or_default();

    let codex_enabled = cfg_ref.agent_providers.codex.enabled;
    let claude_enabled = cfg_ref.agent_providers.claude.enabled;
    let grok_enabled = cfg_ref.agent_providers.grok_build.enabled;

    let (codex_status, claude_status, grok_status) = tokio::join!(
        async {
            if codex_enabled {
                Some(
                    probe_agent_with_env(AgentProviderId::Codex, None, &runtime_dir, agent_env)
                        .await,
                )
            } else {
                None
            }
        },
        async {
            if claude_enabled {
                Some(
                    probe_agent_with_env(AgentProviderId::Claude, None, &runtime_dir, agent_env)
                        .await,
                )
            } else {
                None
            }
        },
        async {
            if grok_enabled {
                let mut status =
                    probe_agent_with_env(AgentProviderId::GrokBuild, None, &runtime_dir, agent_env)
                        .await;
                status.authenticated = has_valid_grok_build_auth;
                Some(status)
            } else {
                None
            }
        }
    );

    let mut any_enabled = false;
    let mut any_enabled_unready = false;
    let mut summaries = Vec::with_capacity(AgentProviderId::ALL.len());

    for (id, enabled, opt_status) in [
        (AgentProviderId::Codex, codex_enabled, codex_status),
        (AgentProviderId::Claude, claude_enabled, claude_status),
        (AgentProviderId::GrokBuild, grok_enabled, grok_status),
    ] {
        if enabled {
            any_enabled = true;
            if let Some(ref status) = opt_status {
                let (ready, summary) = format_agent_provider_summary(id, true, status);
                if !ready {
                    any_enabled_unready = true;
                }
                summaries.push(summary);
            }
        } else {
            summaries.push(format_disabled_agent_summary(
                id,
                &runtime_dir,
                has_valid_grok_build_auth,
                agent_env,
            ));
        }
    }

    let check_status = if any_enabled_unready {
        CheckStatus::Warn
    } else if any_enabled {
        CheckStatus::Pass
    } else {
        CheckStatus::Info
    };

    DoctorCheck {
        name: "agent_providers".to_string(),
        status: check_status,
        critical: false,
        message: summaries.join("; "),
    }
}

fn format_checked_age(checked_at_ms: Option<u64>, now_ms: u64) -> String {
    let Some(ts) = checked_at_ms else {
        return "not checked yet".to_string();
    };
    if ts > now_ms {
        return "checked just now".to_string();
    }
    let elapsed_secs = now_ms.saturating_sub(ts) / 1_000;
    if elapsed_secs < 60 {
        "checked <1m ago".to_string()
    } else if elapsed_secs < 3_600 {
        format!("checked {}m ago", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("checked {}h ago", elapsed_secs / 3_600)
    } else {
        format!("checked {}d ago", elapsed_secs / 86_400)
    }
}

pub fn format_doctor_json(report: &DoctorReport) -> Result<String, CliError> {
    let pretty = serde_json::to_string_pretty(report)
        .map_err(|err| CliError::Serialization(err.to_string()))?;
    Ok(format!("{pretty}\n"))
}

pub fn format_doctor_human(report: &DoctorReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "agy-companion doctor (v{}, protocol v{})",
        report.binary_version, report.expected_protocol_version
    );
    let _ = writeln!(out, "Config path: {}", report.config_path);
    let _ = writeln!(out, "Proxy target: http://127.0.0.1:{}", report.target_port);
    for check in &report.checks {
        let _ = writeln!(
            out,
            "[{}] {}: {}",
            check.status.tag(),
            check.name,
            check.message
        );
    }
    let _ = writeln!(out, "Result: {}", if report.ok { "OK" } else { "FAILED" });
    out
}

pub async fn execute_doctor(
    config_override: Option<PathBuf>,
    port_override: Option<u16>,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, CliError> {
    let options = DoctorOptions {
        config_override,
        port_override,
        ..DoctorOptions::default()
    };
    let report = run_doctor(options, DoctorEnv::from_process()).await?;
    let rendered = if json {
        format_doctor_json(&report)?
    } else {
        format_doctor_human(&report)
    };
    out.write_all(rendered.as_bytes())?;
    out.flush()?;
    Ok(report.ok)
}

#[cfg(test)]
mod tests;
