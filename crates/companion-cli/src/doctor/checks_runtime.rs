use std::path::{Path, PathBuf};

use companion_core::fs_safe::{self, FsError};
use companion_core::{
    Config, InstallChannel, ProxyHealthSummary, SemVer, load_update_state, sanitize_base_url,
    sanitize_check_error, update_state_path,
};
use companion_providers::LoopbackProxyClient;

use crate::daemon::resolve_runtime_data_dir;
use crate::{MAX_CONFIG_FILE_BYTES, resolve_cli_config_path};

use super::checks_auth::AuthSummary;
use super::format::format_checked_age;
use super::{
    CheckStatus, DoctorCheck, DoctorEnv, DoctorOptions, EnvKeyState, EnvUrlState,
    current_utc_epoch_ms, evaluate_health_response,
};

pub(super) fn check_config(
    config_override: Option<&Path>,
    checks: &mut Vec<DoctorCheck>,
) -> (String, Option<PathBuf>, Option<Config>) {
    let mut loaded_config: Option<Config> = None;
    let mut resolved_config_path: Option<PathBuf> = None;

    let config_path_display = match resolve_cli_config_path(config_override) {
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

    (config_path_display, resolved_config_path, loaded_config)
}

pub(super) async fn check_proxy_health(
    target_port: u16,
    options: &DoctorOptions,
    checks: &mut Vec<DoctorCheck>,
) -> (ProxyHealthSummary, bool, bool) {
    let probe_result =
        match LoopbackProxyClient::new(options.health_timeout, options.health_connect_timeout) {
            Ok(client) => client
                .probe_health(target_port, None)
                .await
                .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        };

    match probe_result {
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
    }
}

pub(super) fn check_env_checks(
    env: &DoctorEnv,
    auth: &AuthSummary,
    loaded_config: Option<&Config>,
    target_port: u16,
    checks: &mut Vec<DoctorCheck>,
) -> (bool, bool, bool) {
    let gemini_api_key_set = matches!(
        env.gemini_api_key,
        EnvKeyState::Set | EnvKeyState::SetInvalidUtf8
    );
    let has_gemini_configured =
        auth.has_stored_gemini_key || matches!(env.gemini_api_key, EnvKeyState::Set);
    let has_codex_configured = auth.has_valid_codex_auth;
    let has_ollama_configured = auth.has_valid_ollama_auth;
    let has_ollama_local_configured =
        loaded_config.is_some_and(|c| c.providers.ollama_local.enabled);
    let has_openrouter_configured = auth.has_valid_openrouter_auth;
    let has_opencode_go_configured = auth.has_valid_opencode_go_auth;
    let has_custom_endpoints_configured =
        loaded_config.is_some_and(|c| c.providers.custom_endpoints.iter().any(|e| e.enabled));
    let mut alt_parts: Vec<&str> = Vec::with_capacity(6);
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
    if has_custom_endpoints_configured {
        alt_parts.push("Custom Endpoints in config.json");
    }
    let alt_provider_summary: Option<String> = match alt_parts.as_slice() {
        [] => None,
        [only] => Some(only.replacen(" in ", " is configured in ", 1)),
        [a, b] => Some(format!("{a} and {b}")),
        [head @ .., last] => Some(format!("{}, and {last}", head.join(", "))),
    };
    let (api_key_status, api_key_message) = match &env.gemini_api_key {
        EnvKeyState::Set => (CheckStatus::Pass, "GEMINI_API_KEY is set".to_string()),
        EnvKeyState::SetInvalidUtf8 => (
            CheckStatus::Warn,
            "GEMINI_API_KEY is set (invalid UTF-8)".to_string(),
        ),
        EnvKeyState::Placeholder if auth.has_stored_gemini_key => (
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
        EnvKeyState::Unset if auth.has_stored_gemini_key => (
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

    let mut active_providers = Vec::with_capacity(7);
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
    if has_custom_endpoints_configured {
        active_providers.push("Custom Endpoints");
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

    let (base_url_set, base_url_matches_proxy, base_url_status, base_url_message) = match &env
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
        EnvUrlState::Set(raw) => match sanitize_base_url(raw, target_port) {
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

    (gemini_api_key_set, base_url_set, base_url_matches_proxy)
}

pub(super) fn check_update_status(
    loaded_config: Option<&Config>,
    binary_version: &str,
    checks: &mut Vec<DoctorCheck>,
) {
    let (update_status, update_status_message) = {
        let default_cfg = Config::default();
        let cfg_ref = loaded_config.unwrap_or(&default_cfg);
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
                            Some(latest_raw) => {
                                match (SemVer::parse(latest_raw), SemVer::parse(binary_version)) {
                                    (Ok(latest), Ok(current))
                                        if !latest.is_prerelease() && latest > current =>
                                    {
                                        (
                                            CheckStatus::Warn,
                                            format!(
                                                "channel: {channel}; {auto_check_label}; {checked_age}; update available: v{latest} (current v{binary_version}) — run `{}`{err_suffix}",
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
                                }
                            }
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
}
