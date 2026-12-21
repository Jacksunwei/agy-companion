use std::fmt;
use std::time::Duration;

use companion_core::{
    ProviderId, RoutingEffort, api_key_hint, canonicalize_model_id, parse_routing_slug,
};
use http::header::HeaderValue;

use super::GEMINI_API_KEY_HEADER;
use super::reasoning::{AISTUDIO_THOUGHT_SIGNATURE_PREFIX, supports_xhigh_thinking};
use super::url::{EnvKeySource, build_api_key_header, validate_api_key_string};
use crate::http_client::{OUTBOUND_H2_KEEPALIVE_INTERVAL, OUTBOUND_H2_KEEPALIVE_TIMEOUT};
use crate::responses::PreparedRequestAuth;
use crate::{BoxFuture, ProviderError};

/// Resolved upstream and canonical model identifiers decoded from an incoming Gemini URL segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGeminiModel {
    pub upstream_model: String,
    pub canonical_model: String,
    pub effort_override: Option<RoutingEffort>,
}

/// Provider-specific dialect parameterizing [`super::GeminiAdapter`].
pub trait GeminiDialect: Send + Sync {
    type AuthContext: Send + Sync;

    fn provider_name(&self) -> &'static str;
    fn provider_display_name(&self) -> &'static str;

    fn thought_signature_prefix(&self) -> &'static str {
        AISTUDIO_THOUGHT_SIGNATURE_PREFIX
    }

    fn supports_xhigh_thinking(&self, upstream_model: &str) -> bool;

    /// Receives the extracted `raw_slug` (e.g. `gemini--gemini-4-hydrogen~ehigh` or `gemini-4-hydrogen`).
    fn resolve_model(&self, slug_or_model: &str) -> Result<ResolvedGeminiModel, ProviderError>;

    fn prepare_auth<'a>(
        &'a self,
        api_key_override: Option<&'a str>,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>>;

    fn http2_keep_alive(&self) -> Option<(Duration, Duration)> {
        None
    }
}

/// Google AI Studio (`generativelanguage.googleapis.com`) [`GeminiDialect`] composing
/// [`super::GeminiAdapter`].
#[derive(Clone)]
pub struct AiStudioDialect {
    api_key: Option<String>,
    env_key_source: EnvKeySource,
}

impl fmt::Debug for AiStudioDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiStudioDialect")
            .field("api_key", &api_key_hint(self.api_key.as_deref()))
            .finish_non_exhaustive()
    }
}

impl AiStudioDialect {
    pub fn new(api_key: Option<String>) -> Result<Self, ProviderError> {
        let validated = match api_key {
            Some(raw) => validate_api_key_string(&raw)?,
            None => None,
        };
        Ok(Self {
            api_key: validated,
            env_key_source: EnvKeySource::ProcessEnv,
        })
    }

    pub fn with_env_fallback(mut self, enabled: bool) -> Self {
        self.env_key_source = if enabled {
            EnvKeySource::ProcessEnv
        } else {
            EnvKeySource::Disabled
        };
        self
    }

    #[cfg(test)]
    pub(super) fn with_env_key_source(mut self, source: EnvKeySource) -> Self {
        self.env_key_source = source;
        self
    }

    pub fn api_key_hint(&self) -> Option<String> {
        api_key_hint(self.api_key.as_deref())
    }

    fn resolve_api_key_header(
        &self,
        override_key: Option<&str>,
    ) -> Result<HeaderValue, ProviderError> {
        if let Some(raw_override) = override_key
            && let Some(header_val) = build_api_key_header(raw_override)?
        {
            return Ok(header_val);
        }

        if let Some(configured) = self.api_key.as_deref()
            && let Some(header_val) = build_api_key_header(configured)?
        {
            return Ok(header_val);
        }

        if let Some(env_raw) = self.env_key_source.read()?
            && let Some(header_val) = build_api_key_header(&env_raw)?
        {
            return Ok(header_val);
        }

        Err(ProviderError::MissingApiKey)
    }
}

impl GeminiDialect for AiStudioDialect {
    type AuthContext = ();

    fn provider_name(&self) -> &'static str {
        "gemini"
    }

    fn provider_display_name(&self) -> &'static str {
        "Gemini"
    }

    fn supports_xhigh_thinking(&self, upstream_model: &str) -> bool {
        supports_xhigh_thinking(upstream_model)
    }

    fn resolve_model(&self, slug_or_model: &str) -> Result<ResolvedGeminiModel, ProviderError> {
        if slug_or_model.is_empty() {
            return Err(ProviderError::InvalidPath(
                "request path must include a model target".to_string(),
            ));
        }
        if slug_or_model.starts_with("gemini--") {
            let routed = parse_routing_slug(slug_or_model).map_err(|_| {
                ProviderError::InvalidPath("unsupported or invalid Gemini model".to_string())
            })?;
            if routed.target.provider != ProviderId::Gemini {
                return Err(ProviderError::InvalidPath(
                    "unsupported or invalid Gemini model".to_string(),
                ));
            }
            let canonical_model = canonicalize_model_id(&routed.target.upstream_model);
            return Ok(ResolvedGeminiModel {
                upstream_model: routed.target.upstream_model,
                canonical_model,
                effort_override: routed.effort,
            });
        }
        if slug_or_model.starts_with("codex--")
            || slug_or_model.starts_with("ollama--")
            || slug_or_model.starts_with("olocal--")
            || slug_or_model.starts_with("or--")
            || slug_or_model.starts_with("ocgo--")
        {
            return Err(ProviderError::InvalidPath(
                "unsupported or invalid Gemini model".to_string(),
            ));
        }

        Ok(ResolvedGeminiModel {
            upstream_model: slug_or_model.to_string(),
            canonical_model: canonicalize_model_id(slug_or_model),
            effort_override: None,
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        api_key_override: Option<&'a str>,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        Box::pin(async move {
            let header_val = self.resolve_api_key_header(api_key_override)?;
            Ok(PreparedRequestAuth {
                headers: vec![(GEMINI_API_KEY_HEADER, header_val)],
                context: (),
            })
        })
    }

    fn http2_keep_alive(&self) -> Option<(Duration, Duration)> {
        Some((
            OUTBOUND_H2_KEEPALIVE_INTERVAL,
            OUTBOUND_H2_KEEPALIVE_TIMEOUT,
        ))
    }
}
