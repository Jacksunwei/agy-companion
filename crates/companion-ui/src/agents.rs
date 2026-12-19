use std::path::PathBuf;
use std::sync::Arc;

use companion_core::{
    AgentHarnessConfigPatch, AgentMode, AgentProviderId, AgentProvidersConfigPatch, Config,
    CoreError, GrokBuildCredentials,
};
use companion_providers::agents::probe::{
    login_agent_cli_with_env, probe_agent_with_env, probe_all_agents_with_env,
    setup_grok_build_runtime_with_env,
};
use companion_providers::agents::{
    AgentHarnessRuntimeStatus, AgentProvidersStatus, AgentRuntimeEnv,
};
use serde::{Deserialize, Serialize};

use crate::server::CompanionUiServer;
use crate::types::ApiKeyPatch;

fn deserialize_double_option_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentHarnessSettingsPatch {
    pub enabled: Option<bool>,
    pub default_mode: Option<AgentMode>,
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    pub default_model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    pub default_effort: Option<Option<String>>,
}

impl From<AgentHarnessSettingsPatch> for AgentHarnessConfigPatch {
    fn from(patch: AgentHarnessSettingsPatch) -> Self {
        Self {
            enabled: patch.enabled,
            default_mode: patch.default_mode,
            default_model: patch.default_model,
            default_effort: patch.default_effort,
        }
    }
}

impl AgentHarnessSettingsPatch {
    fn has_config_changes(&self) -> bool {
        self.enabled.is_some()
            || self.default_mode.is_some()
            || self.default_model.is_some()
            || self.default_effort.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GrokBuildSettingsPatch {
    pub api_key: Option<ApiKeyPatch>,
    pub enabled: Option<bool>,
    pub default_mode: Option<AgentMode>,
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    pub default_model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    pub default_effort: Option<Option<String>>,
}

impl GrokBuildSettingsPatch {
    fn into_config_and_key(self) -> (AgentHarnessConfigPatch, Option<ApiKeyPatch>, bool) {
        let has_config_changes = self.enabled.is_some()
            || self.default_mode.is_some()
            || self.default_model.is_some()
            || self.default_effort.is_some();
        let cfg_patch = AgentHarnessConfigPatch {
            enabled: self.enabled,
            default_mode: self.default_mode,
            default_model: self.default_model,
            default_effort: self.default_effort,
        };
        (cfg_patch, self.api_key, has_config_changes)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentProvidersSettingsPatch {
    pub codex: Option<AgentHarnessSettingsPatch>,
    pub claude: Option<AgentHarnessSettingsPatch>,
    pub grok_build: Option<GrokBuildSettingsPatch>,
}

impl AgentProvidersSettingsPatch {
    pub(crate) fn into_config_and_key(
        self,
    ) -> (Option<AgentProvidersConfigPatch>, Option<ApiKeyPatch>, bool) {
        let codex_changed = self
            .codex
            .as_ref()
            .is_some_and(AgentHarnessSettingsPatch::has_config_changes);
        let claude_changed = self
            .claude
            .as_ref()
            .is_some_and(AgentHarnessSettingsPatch::has_config_changes);
        let (grok_cfg, grok_api_key, grok_changed) = match self.grok_build {
            Some(gb) => {
                let (patch, key, changed) = gb.into_config_and_key();
                (Some(patch), key, changed)
            }
            None => (None, None, false),
        };
        let has_config_changes = codex_changed || claude_changed || grok_changed;
        let config_patch = if has_config_changes {
            Some(AgentProvidersConfigPatch {
                codex: self.codex.map(Into::into),
                claude: self.claude.map(Into::into),
                grok_build: grok_cfg,
            })
        } else {
            None
        };
        (config_patch, grok_api_key, has_config_changes)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestAgentProviderArgs {
    pub provider: Option<AgentProviderId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestAgentProviderPayload {
    pub ok: bool,
    pub message: String,
    pub provider: AgentProviderId,
    pub status: AgentHarnessRuntimeStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoginAgentProviderArgs {
    pub provider: Option<AgentProviderId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginAgentProviderPayload {
    pub ok: bool,
    pub message: String,
    pub provider: AgentProviderId,
    pub status: AgentHarnessRuntimeStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SetupGrokBuildRuntimeArgs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupGrokBuildRuntimePayload {
    pub ok: bool,
    pub message: String,
    pub status: AgentHarnessRuntimeStatus,
}

pub(crate) fn resolve_agent_runtime_data_dir(config: &Config) -> Result<PathBuf, String> {
    if let Some(ref usage_dir) = config.usage_dir {
        companion_core::validate_path(usage_dir).map_err(|err| err.to_string())?;
        let normalized: PathBuf = usage_dir.components().collect();
        if normalized.file_name().and_then(|n| n.to_str()) == Some("usage")
            && let Some(parent) = normalized.parent()
            && parent.file_name().is_some()
        {
            return Ok(parent.to_path_buf());
        }
        return Ok(normalized);
    }
    companion_core::default_data_dir().map_err(|err| err.to_string())
}

pub(crate) fn apply_grok_creds_to_status(
    status: &mut AgentHarnessRuntimeStatus,
    creds: Option<&GrokBuildCredentials>,
) {
    if let Some(c) = creds {
        status.authenticated = true;
        if status.auth_source.is_none() {
            status.auth_source = Some("grok_build_key".to_string());
        }
        if status.account_hint.is_none() {
            status.account_hint = c.api_key_hint();
        }
        if status.plan_hint.is_none() {
            status.plan_hint = Some("grok-build".to_string());
        }
    } else {
        status.authenticated = false;
        status.auth_source = None;
        status.account_hint = None;
        status.plan_hint = None;
    }
}

fn format_agent_test_outcome(
    provider: AgentProviderId,
    status: &AgentHarnessRuntimeStatus,
) -> (bool, String) {
    match provider {
        AgentProviderId::Codex => {
            let ok = status.cli_found && status.authenticated;
            let message = if ok {
                match status.cli_version.as_deref() {
                    Some(ver) => format!("Ready \u{00b7} Codex CLI {ver}"),
                    None => "Ready \u{00b7} Codex CLI".to_string(),
                }
            } else if !status.cli_found {
                status
                    .error
                    .clone()
                    .unwrap_or_else(|| "Codex CLI not found on PATH".to_string())
            } else {
                status
                    .error
                    .clone()
                    .unwrap_or_else(|| "Not signed in \u{2014} run codex login".to_string())
            };
            (ok, message)
        }
        AgentProviderId::Claude => {
            let ok = status.cli_found && status.authenticated;
            let message = if ok {
                match status.cli_version.as_deref() {
                    Some(ver) => format!("Ready \u{00b7} Claude Code {ver}"),
                    None => "Ready \u{00b7} Claude Code".to_string(),
                }
            } else if !status.cli_found {
                status
                    .error
                    .clone()
                    .unwrap_or_else(|| "Claude CLI not found on PATH".to_string())
            } else {
                status
                    .error
                    .clone()
                    .unwrap_or_else(|| "Not signed in \u{2014} run claude auth login".to_string())
            };
            (ok, message)
        }
        AgentProviderId::GrokBuild => {
            let ok = status.runtime_ready && status.authenticated;
            let message = if ok {
                "Ready \u{00b7} Grok Build".to_string()
            } else if let Some(ref err) = status.error {
                err.clone()
            } else if !status.runtime_ready {
                "Grok Build runtime is not ready".to_string()
            } else {
                "Grok Build API key is not configured".to_string()
            };
            (ok, message)
        }
    }
}

impl CompanionUiServer {
    async fn load_agent_runtime_context(
        &self,
    ) -> Result<(PathBuf, Option<GrokBuildCredentials>), String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|err| err.to_string())?;
            let data_dir = resolve_agent_runtime_data_dir(&cfg)?;
            let grok_creds = auth_store
                .load_grok_build()
                .map_err(|err: CoreError| err.to_string())?;
            Ok::<_, String>((data_dir, grok_creds))
        })
        .await
        .map_err(|err| format!("agent runtime context load failed: {err}"))?
    }

    pub async fn probe_agent_providers_status_with_env(
        &self,
        env: &AgentRuntimeEnv,
    ) -> Result<AgentProvidersStatus, String> {
        let (data_dir, grok_creds) = self.load_agent_runtime_context().await?;
        let grok_hint = grok_creds
            .as_ref()
            .and_then(GrokBuildCredentials::api_key_hint);
        Ok(
            probe_all_agents_with_env(grok_creds.is_some(), grok_hint.as_deref(), &data_dir, env)
                .await,
        )
    }

    pub async fn probe_agent_providers_status(&self) -> Result<AgentProvidersStatus, String> {
        let env = AgentRuntimeEnv::from_process();
        self.probe_agent_providers_status_with_env(&env).await
    }

    pub async fn test_agent_provider(
        &self,
        provider: AgentProviderId,
    ) -> Result<TestAgentProviderPayload, String> {
        let env = AgentRuntimeEnv::from_process();
        self.test_agent_provider_with_env(provider, &env).await
    }

    pub async fn test_agent_provider_with_env(
        &self,
        provider: AgentProviderId,
        env: &AgentRuntimeEnv,
    ) -> Result<TestAgentProviderPayload, String> {
        let (data_dir, grok_creds) = self.load_agent_runtime_context().await?;
        let raw_key = grok_creds.as_ref().map(|c| c.api_key.expose());
        let status = probe_agent_with_env(provider, raw_key, &data_dir, env).await;
        let (ok, message) = format_agent_test_outcome(provider, &status);
        Ok(TestAgentProviderPayload {
            ok,
            message,
            provider,
            status,
        })
    }

    pub async fn login_agent_provider(
        &self,
        provider: AgentProviderId,
    ) -> Result<LoginAgentProviderPayload, String> {
        let env = AgentRuntimeEnv::from_process();
        self.login_agent_provider_with_env(provider, &env).await
    }

    pub async fn login_agent_provider_with_env(
        &self,
        provider: AgentProviderId,
        env: &AgentRuntimeEnv,
    ) -> Result<LoginAgentProviderPayload, String> {
        if provider == AgentProviderId::GrokBuild {
            return Err("Grok Build uses an API key rather than CLI sign-in.".to_string());
        }
        let (data_dir, _) = self.load_agent_runtime_context().await?;
        let status = login_agent_cli_with_env(provider, &data_dir, env)
            .await
            .map_err(|err| err.to_string())?;
        let ok = status.cli_found && status.authenticated;
        let message = if ok {
            match (provider, status.cli_version.as_deref()) {
                (AgentProviderId::Codex, Some(ver)) => {
                    format!("Signed in \u{00b7} Codex CLI {ver}")
                }
                (AgentProviderId::Codex, None) => "Signed in \u{00b7} Codex CLI".to_string(),
                (AgentProviderId::Claude, Some(ver)) => {
                    format!("Signed in \u{00b7} Claude Code {ver}")
                }
                (AgentProviderId::Claude, None) => "Signed in \u{00b7} Claude Code".to_string(),
                (AgentProviderId::GrokBuild, _) => unreachable!(),
            }
        } else {
            let (_, fallback) = format_agent_test_outcome(provider, &status);
            fallback
        };
        Ok(LoginAgentProviderPayload {
            ok,
            message,
            provider,
            status,
        })
    }

    pub async fn setup_grok_build_runtime(&self) -> Result<SetupGrokBuildRuntimePayload, String> {
        let env = AgentRuntimeEnv::from_process();
        self.setup_grok_build_runtime_with_env(&env).await
    }

    pub async fn setup_grok_build_runtime_with_env(
        &self,
        env: &AgentRuntimeEnv,
    ) -> Result<SetupGrokBuildRuntimePayload, String> {
        let (data_dir, grok_creds) = self.load_agent_runtime_context().await?;
        let mut status = setup_grok_build_runtime_with_env(&data_dir, env)
            .await
            .map_err(|err| err.to_string())?;
        apply_grok_creds_to_status(&mut status, grok_creds.as_ref());
        let message = if status.runtime_ready {
            match status.cli_version.as_deref() {
                Some(ver) => format!("Grok Build runtime ready ({ver} \u{00b7} @cursor/sdk)"),
                None => "Grok Build runtime ready (@cursor/sdk)".to_string(),
            }
        } else {
            status.error.clone().unwrap_or_else(|| {
                "Grok Build runtime is not ready after installation.".to_string()
            })
        };
        Ok(SetupGrokBuildRuntimePayload {
            ok: status.runtime_ready,
            message,
            status,
        })
    }
}
