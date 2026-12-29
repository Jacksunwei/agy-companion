use std::collections::BTreeSet;
use std::path::Path;

use companion_core::fs_safe::{self, FsError};
use companion_core::{
    AuthStore, CODEX_AUTH_FILENAME, CODEX_REFRESH_LOCK_FILENAME, Config, FileAuthStore,
    GEMINI_AUTH_FILENAME, MAX_AUTH_FILE_BYTES, OLLAMA_AUTH_FILENAME, OPENCODE_GO_AUTH_FILENAME,
    OPENROUTER_AUTH_FILENAME, auth_dir_for_config_path,
};

use super::{CheckStatus, DoctorCheck, current_utc_epoch_ms};

pub(super) struct AuthSummary {
    pub(super) has_stored_gemini_key: bool,
    pub(super) has_valid_codex_auth: bool,
    pub(super) has_valid_ollama_auth: bool,
    pub(super) has_valid_openrouter_auth: bool,
    pub(super) has_valid_opencode_go_auth: bool,
}

fn is_remote_https_custom_endpoint(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("https")
        && !matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]")
        )
}

fn missing_remote_custom_endpoint_keys(
    loaded_config: Option<&Config>,
    key_ids: &BTreeSet<String>,
) -> Vec<String> {
    let Some(cfg) = loaded_config else {
        return Vec::new();
    };
    cfg.providers
        .custom_endpoints
        .iter()
        .filter(|ep| {
            ep.enabled && is_remote_https_custom_endpoint(&ep.base_url) && !key_ids.contains(&ep.id)
        })
        .map(|ep| ep.id.clone())
        .collect()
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

pub(super) fn check_auth_checks(
    resolved_config_path: Option<&Path>,
    loaded_config: Option<&Config>,
    checks: &mut Vec<DoctorCheck>,
) -> AuthSummary {
    let mut has_stored_gemini_key = false;
    let mut has_valid_codex_auth = false;
    let mut has_valid_ollama_auth = false;
    let mut has_valid_openrouter_auth = false;
    let mut has_valid_opencode_go_auth = false;
    let mut custom_endpoint_key_ids = BTreeSet::new();
    let mut custom_endpoints_file_checked_ok = false;

    match resolved_config_path {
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
                name: "auth_custom_endpoints".to_string(),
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
                    name: "auth_custom_endpoints".to_string(),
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
                    custom_endpoints_file_checked_ok = true;
                    checks.push(DoctorCheck {
                        name: "auth_custom_endpoints".to_string(),
                        status: CheckStatus::Pass,
                        critical: true,
                        message: "Custom endpoints credentials file not present".to_string(),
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
                        name: "auth_custom_endpoints".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message:
                            "refused to load custom endpoint credentials from symlinked auth directory"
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
                        name: "auth_custom_endpoints".to_string(),
                        status: CheckStatus::Fail,
                        critical: true,
                        message: "refused to load custom endpoint credentials because auth path is not a directory".to_string(),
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
                        name: "auth_custom_endpoints".to_string(),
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
                        name: "auth_custom_endpoints".to_string(),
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
                    let custom_auth_files: Vec<(String, AuthFileInspection)> = {
                        let mut found = Vec::new();
                        if let Ok(entries) = std::fs::read_dir(&auth_dir) {
                            let mut names: Vec<String> = entries
                                .flatten()
                                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                                .filter(|name| {
                                    companion_core::parse_custom_endpoint_auth_filename(name)
                                        .is_some()
                                })
                                .collect();
                            names.sort();
                            for name in names {
                                let label = format!("auth/{name}");
                                let insp = inspect_auth_file(&auth_dir, &name, &label);
                                found.push((label, insp));
                            }
                        }
                        found
                    };

                    #[cfg(unix)]
                    let mut ok_parts: Vec<String> =
                        vec![format!("auth directory ({dir_mode:04o})")];

                    let mut all_auth_checks: Vec<(String, &AuthFileInspection)> = vec![
                        ("auth/gemini.json".to_string(), &gemini_insp),
                        ("auth/codex.json".to_string(), &codex_insp),
                        ("auth/.codex-refresh.lock".to_string(), &lock_insp),
                        ("auth/ollama.json".to_string(), &ollama_insp),
                        ("auth/openrouter.json".to_string(), &openrouter_insp),
                        ("auth/opencode-go.json".to_string(), &opencode_go_insp),
                    ];
                    for (label, insp) in &custom_auth_files {
                        all_auth_checks.push((label.clone(), insp));
                    }

                    for (label, insp) in all_auth_checks {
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

                    // Custom endpoints credentials check (per-endpoint auth/custom-<id>.json files)
                    let rejected_custom: Vec<&str> = custom_auth_files
                        .iter()
                        .filter_map(|(_, insp)| match insp {
                            AuthFileInspection::Rejected { file_err, .. } => {
                                Some(file_err.as_str())
                            }
                            _ => None,
                        })
                        .collect();
                    if !rejected_custom.is_empty() {
                        checks.push(DoctorCheck {
                            name: "auth_custom_endpoints".to_string(),
                            status: CheckStatus::Fail,
                            critical: true,
                            message: rejected_custom.join("; "),
                        });
                    } else if custom_auth_files.is_empty() {
                        custom_endpoints_file_checked_ok = true;
                        checks.push(DoctorCheck {
                            name: "auth_custom_endpoints".to_string(),
                            status: CheckStatus::Pass,
                            critical: true,
                            message: "No custom endpoint credential files present".to_string(),
                        });
                    } else {
                        match FileAuthStore::for_config_path(config_path)
                            .and_then(|store| store.load_custom_endpoints_credentials())
                        {
                            Ok(Some(creds)) => {
                                custom_endpoints_file_checked_ok = true;
                                custom_endpoint_key_ids.extend(creds.keys.keys().cloned());
                                let count = creds.keys.len();
                                let noun = if count == 1 { "key" } else { "keys" };
                                checks.push(DoctorCheck {
                                    name: "auth_custom_endpoints".to_string(),
                                    status: CheckStatus::Pass,
                                    critical: true,
                                    message: format!(
                                        "Custom endpoint credentials valid ({count} {noun} stored in auth/custom-*.json)"
                                    ),
                                });
                            }
                            Ok(None) => {
                                custom_endpoints_file_checked_ok = true;
                                checks.push(DoctorCheck {
                                    name: "auth_custom_endpoints".to_string(),
                                    status: CheckStatus::Pass,
                                    critical: true,
                                    message:
                                        "Custom endpoint credential files contain no active API keys"
                                            .to_string(),
                                });
                            }
                            Err(err) => {
                                checks.push(DoctorCheck {
                                    name: "auth_custom_endpoints".to_string(),
                                    status: CheckStatus::Fail,
                                    critical: true,
                                    message: err.to_string(),
                                });
                            }
                        }
                    }
                }
            },
        },
    }

    if custom_endpoints_file_checked_ok {
        let missing_remote =
            missing_remote_custom_endpoint_keys(loaded_config, &custom_endpoint_key_ids);
        if !missing_remote.is_empty()
            && let Some(check) = checks
                .iter_mut()
                .find(|c| c.name == "auth_custom_endpoints")
        {
            check.status = CheckStatus::Warn;
            check.critical = false;
            check.message = format!(
                "enabled remote https:// custom endpoint(s) without an API key in auth/custom-<id>.json: {}",
                missing_remote.join(", ")
            );
        }
    }

    AuthSummary {
        has_stored_gemini_key,
        has_valid_codex_auth,
        has_valid_ollama_auth,
        has_valid_openrouter_auth,
        has_valid_opencode_go_auth,
    }
}
