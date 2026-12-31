mod checks_auth;
mod checks_cli_hub;
mod checks_runtime;
mod format;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::{
    DEFAULT_LISTEN_PORT, PROTOCOL_VERSION, ProxyHealthSummary, is_placeholder_api_key,
};
use serde::{Deserialize, Serialize};

use crate::CliError;

pub use companion_providers::{
    HealthEvaluation, MAX_PROBE_BODY_BYTES as MAX_HEALTH_BODY_BYTES,
    evaluate_health as evaluate_health_response,
};
pub use format::{format_doctor_human, format_doctor_json};

pub const GEMINI_API_KEY_ENV: &str = "GEMINI_API_KEY";
pub const GOOGLE_GEMINI_BASE_URL_ENV: &str = "GOOGLE_GEMINI_BASE_URL";
pub const CLOUD_CODE_URL_ENV: &str = "CLOUD_CODE_URL";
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

#[derive(Debug, Clone)]
pub struct DoctorEnv {
    pub gemini_api_key: EnvKeyState,
    pub google_gemini_base_url: EnvUrlState,
    pub cloud_code_url: EnvUrlState,
    pub home_dir: Option<PathBuf>,
    pub app_data_dir: Option<PathBuf>,
    pub data_dir_override: Option<PathBuf>,
    pub(crate) cli_discovery: crate::launch::CliBinaryDiscoveryEnv,
    pub(crate) target_os: crate::launch::TargetOs,
    pub is_wsl: bool,
    pub allow_process_runtime_data: bool,
}

fn parse_env_url_var(name: &str) -> EnvUrlState {
    match std::env::var_os(name) {
        None => EnvUrlState::Unset,
        Some(os_val) => match os_val.to_str() {
            Some(s) if s.trim().is_empty() => EnvUrlState::Unset,
            Some(s) => EnvUrlState::Set(s.trim().to_string()),
            None => EnvUrlState::SetInvalidUtf8,
        },
    }
}

fn detect_wsl_from_process() -> bool {
    let has_wsl_env = ["WSL_DISTRO_NAME", "WSL_INTEROP"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.to_string_lossy().trim().is_empty()));
    #[cfg(target_os = "linux")]
    {
        has_wsl_env
            || std::fs::read_to_string("/proc/version")
                .is_ok_and(|proc_ver| proc_ver.to_ascii_lowercase().contains("microsoft"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        has_wsl_env
    }
}

impl Default for DoctorEnv {
    fn default() -> Self {
        Self::from_raw_values(None, None)
    }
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

        let google_gemini_base_url = parse_env_url_var(GOOGLE_GEMINI_BASE_URL_ENV);
        let cloud_code_url = parse_env_url_var(CLOUD_CODE_URL_ENV);
        let app_data_dir = std::env::var_os(companion_core::ANTIGRAVITY_APP_DATA_DIR_ENV)
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        let cli_discovery = crate::launch::CliBinaryDiscoveryEnv::from_process();

        Self {
            gemini_api_key,
            google_gemini_base_url,
            cloud_code_url,
            home_dir: cli_discovery.home_dir.clone(),
            app_data_dir,
            data_dir_override: None,
            cli_discovery,
            target_os: crate::launch::TargetOs::current(),
            is_wsl: detect_wsl_from_process(),
            allow_process_runtime_data: true,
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
            cloud_code_url: EnvUrlState::Unset,
            home_dir: None,
            app_data_dir: None,
            data_dir_override: None,
            cli_discovery: crate::launch::CliBinaryDiscoveryEnv {
                skip_system_defaults: true,
                ..Default::default()
            },
            target_os: crate::launch::TargetOs::current(),
            is_wsl: false,
            allow_process_runtime_data: false,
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
    pub(super) fn tag(self) -> &'static str {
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

pub(super) fn current_utc_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub async fn run_doctor(options: DoctorOptions, env: DoctorEnv) -> Result<DoctorReport, CliError> {
    if options.port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let mut checks = Vec::with_capacity(14);

    let (config_path_display, resolved_config_path, loaded_config) =
        checks_runtime::check_config(options.config_override.as_deref(), &mut checks);

    let auth_summary = checks_auth::check_auth_checks(
        resolved_config_path.as_deref(),
        loaded_config.as_ref(),
        &mut checks,
    );

    let target_port = options
        .port_override
        .or_else(|| loaded_config.as_ref().map(|c| c.proxy.port.get()))
        .unwrap_or(DEFAULT_LISTEN_PORT);

    let (proxy_summary, version_skew, protocol_skew) =
        checks_runtime::check_proxy_health(target_port, &options, &mut checks).await;

    let (gemini_api_key_set, base_url_set, base_url_matches_proxy) =
        checks_runtime::check_env_checks(
            &env,
            &auth_summary,
            loaded_config.as_ref(),
            target_port,
            &mut checks,
        );

    let any_provider_configured = auth_summary.has_stored_gemini_key
        || matches!(env.gemini_api_key, EnvKeyState::Set)
        || auth_summary.has_valid_codex_auth
        || auth_summary.has_valid_ollama_auth
        || loaded_config
            .as_ref()
            .is_some_and(|c| c.providers.ollama_local.enabled)
        || auth_summary.has_valid_openrouter_auth
        || auth_summary.has_valid_opencode_go_auth
        || loaded_config
            .as_ref()
            .is_some_and(|c| c.providers.custom_endpoints.iter().any(|e| e.enabled));

    checks_cli_hub::check_cli_hub_checks(
        checks_cli_hub::CliHubCheckContext {
            env: &env,
            options: &options,
            loaded_config: loaded_config.as_ref(),
            target_port,
            proxy_summary: &proxy_summary,
            base_url_matches_proxy,
            any_provider_configured,
        },
        &mut checks,
    )
    .await;

    checks_runtime::check_update_status(
        loaded_config.as_ref(),
        &options.binary_version,
        &mut checks,
    );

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
