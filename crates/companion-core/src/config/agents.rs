use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::CoreError;
use crate::validation::validate_trimmed_ascii_field;

pub const MAX_AGENT_MODEL_LEN: usize = 128;
pub const MAX_AGENT_EFFORT_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum AgentProviderId {
    Codex,
    Claude,
    GrokBuild,
}

impl AgentProviderId {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::GrokBuild];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::GrokBuild => "grok-build",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI",
            Self::Claude => "Claude Code",
            Self::GrokBuild => "Grok Build",
        }
    }
}

impl fmt::Display for AgentProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentProviderId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "codex" => Ok(Self::Codex),
            "claude" => Ok(Self::Claude),
            "grok-build" => Ok(Self::GrokBuild),
            _ => Err(CoreError::InvalidField {
                field: "agent".to_string(),
                reason: format!(
                    "unsupported agent provider '{s}' (expected codex, claude, or grok-build)"
                ),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    #[default]
    Plan,
    Agent,
}

impl AgentMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for AgentMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "plan" => Ok(Self::Plan),
            "agent" => Ok(Self::Agent),
            _ => Err(CoreError::InvalidField {
                field: "mode".to_string(),
                reason: format!("unsupported agent mode '{s}' (expected plan or agent)"),
            }),
        }
    }
}

pub(crate) fn validate_agent_token(
    raw: &str,
    field: &str,
    max_len: usize,
) -> Result<(), CoreError> {
    if raw.is_empty() {
        return Err(CoreError::InvalidField {
            field: field.to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    if raw.len() > max_len {
        return Err(CoreError::InvalidField {
            field: field.to_string(),
            reason: format!("exceeds maximum length of {max_len} bytes"),
        });
    }
    if raw.starts_with('-') {
        return Err(CoreError::InvalidField {
            field: field.to_string(),
            reason: "must not start with '-'".to_string(),
        });
    }
    if !raw.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(CoreError::InvalidField {
            field: field.to_string(),
            reason: "must contain only printable ASCII characters without whitespace or control characters"
                .to_string(),
        });
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentHarnessConfig {
    pub enabled: bool,
    pub default_mode: AgentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

impl AgentHarnessConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self, provider: AgentProviderId) -> Result<(), CoreError> {
        let prefix = provider.as_str();
        if let Some(ref model) = self.default_model {
            validate_agent_token(
                model,
                &format!("agent_providers.{prefix}.default_model"),
                MAX_AGENT_MODEL_LEN,
            )?;
        }
        if let Some(ref effort) = self.default_effort {
            validate_agent_token(
                effort,
                &format!("agent_providers.{prefix}.default_effort"),
                MAX_AGENT_EFFORT_LEN,
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProvidersConfig {
    #[serde(default, skip_serializing_if = "AgentHarnessConfig::is_default")]
    pub codex: AgentHarnessConfig,
    #[serde(default, skip_serializing_if = "AgentHarnessConfig::is_default")]
    pub claude: AgentHarnessConfig,
    #[serde(default, skip_serializing_if = "AgentHarnessConfig::is_default")]
    pub grok_build: AgentHarnessConfig,
}

impl AgentProvidersConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn get(&self, id: AgentProviderId) -> &AgentHarnessConfig {
        match id {
            AgentProviderId::Codex => &self.codex,
            AgentProviderId::Claude => &self.claude,
            AgentProviderId::GrokBuild => &self.grok_build,
        }
    }

    pub fn get_mut(&mut self, id: AgentProviderId) -> &mut AgentHarnessConfig {
        match id {
            AgentProviderId::Codex => &mut self.codex,
            AgentProviderId::Claude => &mut self.claude,
            AgentProviderId::GrokBuild => &mut self.grok_build,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        self.codex.validate(AgentProviderId::Codex)?;
        self.claude.validate(AgentProviderId::Claude)?;
        self.grok_build.validate(AgentProviderId::GrokBuild)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentHarnessConfigPatch {
    pub enabled: Option<bool>,
    pub default_mode: Option<AgentMode>,
    pub default_model: Option<Option<String>>,
    pub default_effort: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProvidersConfigPatch {
    pub codex: Option<AgentHarnessConfigPatch>,
    pub claude: Option<AgentHarnessConfigPatch>,
    pub grok_build: Option<AgentHarnessConfigPatch>,
}

pub(super) fn apply_agent_providers_patch(
    target: &mut AgentProvidersConfig,
    patch: AgentProvidersConfigPatch,
) -> Result<(), CoreError> {
    if let Some(codex) = patch.codex {
        apply_harness_patch(&mut target.codex, codex, AgentProviderId::Codex)?;
    }
    if let Some(claude) = patch.claude {
        apply_harness_patch(&mut target.claude, claude, AgentProviderId::Claude)?;
    }
    if let Some(grok_build) = patch.grok_build {
        apply_harness_patch(
            &mut target.grok_build,
            grok_build,
            AgentProviderId::GrokBuild,
        )?;
    }
    Ok(())
}

fn apply_harness_patch(
    target: &mut AgentHarnessConfig,
    patch: AgentHarnessConfigPatch,
    provider: AgentProviderId,
) -> Result<(), CoreError> {
    let prefix = provider.as_str();
    if let Some(enabled) = patch.enabled {
        target.enabled = enabled;
    }
    if let Some(default_mode) = patch.default_mode {
        target.default_mode = default_mode;
    }
    if let Some(default_model_opt) = patch.default_model {
        target.default_model = match default_model_opt {
            None => None,
            Some(raw) => {
                let field = format!("agent_providers.{prefix}.default_model");
                let trimmed = validate_trimmed_ascii_field(&raw, &field)?;
                if trimmed.is_empty() {
                    None
                } else {
                    validate_agent_token(&trimmed, &field, MAX_AGENT_MODEL_LEN)?;
                    Some(trimmed)
                }
            }
        };
    }
    if let Some(default_effort_opt) = patch.default_effort {
        target.default_effort = match default_effort_opt {
            None => None,
            Some(raw) => {
                let field = format!("agent_providers.{prefix}.default_effort");
                let trimmed = validate_trimmed_ascii_field(&raw, &field)?;
                if trimmed.is_empty() {
                    None
                } else {
                    validate_agent_token(&trimmed, &field, MAX_AGENT_EFFORT_LEN)?;
                    Some(trimmed)
                }
            }
        };
    }
    Ok(())
}
