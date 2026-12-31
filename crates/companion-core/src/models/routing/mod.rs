use std::borrow::Cow;
use std::fmt;

use crate::custom_endpoints::{validate_custom_endpoint_id, validate_custom_model_syntax};
use crate::opencode_go::{
    opencode_go_upstream_model, split_opencode_go_effort_suffix, validate_opencode_go_model,
};

use super::{
    MAX_GEMINI_MODEL_LEN, OpenRouterReasoningEffort, is_codex_model, is_ollama_model,
    is_supported_gemini_model, validate_codex_model_syntax, validate_ollama_local_model_id,
    validate_ollama_model_syntax, validate_openrouter_config_model_id,
};

pub const MAX_ROUTING_SLUG_LEN: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderId {
    Gemini,
    OpenAiCodex,
    Ollama,
    OllamaLocal,
    OpenRouter,
    OpenCodeGo,
    CustomOpenAi,
}

impl ProviderId {
    pub const fn wire_prefix(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAiCodex => "codex",
            Self::Ollama => "ollama",
            Self::OllamaLocal => "olocal",
            Self::OpenRouter => "or",
            Self::OpenCodeGo => "ocgo",
            Self::CustomOpenAi => "custom",
        }
    }

    pub fn from_wire_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "gemini" => Some(Self::Gemini),
            "codex" => Some(Self::OpenAiCodex),
            "ollama" => Some(Self::Ollama),
            "olocal" => Some(Self::OllamaLocal),
            "or" => Some(Self::OpenRouter),
            "ocgo" => Some(Self::OpenCodeGo),
            "custom" => Some(Self::CustomOpenAi),
            _ => None,
        }
    }

    pub const fn db_provider(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAiCodex => "openai-codex",
            Self::Ollama => "ollama",
            Self::OllamaLocal => "ollama-local",
            Self::OpenRouter => "openrouter",
            Self::OpenCodeGo => "opencode-go",
            Self::CustomOpenAi => "custom",
        }
    }

    pub fn from_db_provider(provider: &str) -> Option<Self> {
        match provider {
            "gemini" => Some(Self::Gemini),
            "openai-codex" | "codex" => Some(Self::OpenAiCodex),
            "ollama" => Some(Self::Ollama),
            "ollama-local" => Some(Self::OllamaLocal),
            "openrouter" => Some(Self::OpenRouter),
            "opencode-go" => Some(Self::OpenCodeGo),
            p if p == "custom" || p.starts_with("custom:") => Some(Self::CustomOpenAi),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CanonicalModelRef {
    pub provider: ProviderId,
    pub upstream_model: String,
    pub endpoint_id: Option<String>,
}

impl CanonicalModelRef {
    pub fn new(provider: ProviderId, upstream_model: impl Into<String>) -> Self {
        Self {
            provider,
            upstream_model: upstream_model.into(),
            endpoint_id: None,
        }
    }

    pub fn custom(endpoint_id: impl Into<String>, upstream_model: impl Into<String>) -> Self {
        Self {
            provider: ProviderId::CustomOpenAi,
            upstream_model: upstream_model.into(),
            endpoint_id: Some(endpoint_id.into()),
        }
    }

    pub fn db_provider_key(&self) -> Cow<'static, str> {
        match (self.provider, self.endpoint_id.as_deref()) {
            (ProviderId::CustomOpenAi, Some(id)) => Cow::Owned(format!("custom:{id}")),
            _ => Cow::Borrowed(self.provider.db_provider()),
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum RoutingEffort {
    Off,
    On,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl RoutingEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse_wire(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn parse_ci(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("off") {
            Some(Self::Off)
        } else if raw.eq_ignore_ascii_case("on") {
            Some(Self::On)
        } else if raw.eq_ignore_ascii_case("minimal") {
            Some(Self::Minimal)
        } else if raw.eq_ignore_ascii_case("low") {
            Some(Self::Low)
        } else if raw.eq_ignore_ascii_case("medium") {
            Some(Self::Medium)
        } else if raw.eq_ignore_ascii_case("high") {
            Some(Self::High)
        } else if raw.eq_ignore_ascii_case("xhigh") {
            Some(Self::XHigh)
        } else if raw.eq_ignore_ascii_case("max") {
            Some(Self::Max)
        } else {
            None
        }
    }
}

impl From<OpenRouterReasoningEffort> for RoutingEffort {
    fn from(value: OpenRouterReasoningEffort) -> Self {
        match value {
            OpenRouterReasoningEffort::Minimal => Self::Minimal,
            OpenRouterReasoningEffort::Low => Self::Low,
            OpenRouterReasoningEffort::Medium => Self::Medium,
            OpenRouterReasoningEffort::High => Self::High,
            OpenRouterReasoningEffort::XHigh => Self::XHigh,
        }
    }
}

impl TryFrom<RoutingEffort> for OpenRouterReasoningEffort {
    type Error = ();

    fn try_from(value: RoutingEffort) -> Result<Self, Self::Error> {
        match value {
            RoutingEffort::Minimal => Ok(Self::Minimal),
            RoutingEffort::Low => Ok(Self::Low),
            RoutingEffort::Medium => Ok(Self::Medium),
            RoutingEffort::High => Ok(Self::High),
            RoutingEffort::XHigh => Ok(Self::XHigh),
            RoutingEffort::Off | RoutingEffort::On | RoutingEffort::Max => Err(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedModel {
    pub target: CanonicalModelRef,
    pub effort: Option<RoutingEffort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingSlugError {
    Empty,
    TooLong { len: usize, max: usize },
    InvalidChar,
    PathTraversal,
    UnknownProvider(String),
    InvalidEscape(String),
    DuplicateEffort,
    InvalidEffort(String),
    EmptyUpstreamModel,
    InvalidUpstreamModel(String),
}

impl fmt::Display for RoutingSlugError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("routing slug must not be empty"),
            Self::TooLong { len, max } => {
                write!(f, "routing slug length {len} exceeds maximum of {max}")
            }
            Self::InvalidChar => f.write_str("routing slug contains invalid characters"),
            Self::PathTraversal => f.write_str("routing slug must not contain path traversal"),
            Self::UnknownProvider(slug) => {
                write!(f, "unknown model provider for routing slug '{slug}'")
            }
            Self::InvalidEscape(esc) => {
                write!(f, "invalid escape sequence '{esc}' in routing slug")
            }
            Self::DuplicateEffort => f.write_str("routing slug contains duplicate effort suffix"),
            Self::InvalidEffort(eff) => write!(f, "invalid effort suffix '{eff}' in routing slug"),
            Self::EmptyUpstreamModel => f.write_str("routing slug has an empty upstream model"),
            Self::InvalidUpstreamModel(reason) => {
                write!(f, "invalid upstream model in routing slug: {reason}")
            }
        }
    }
}

impl std::error::Error for RoutingSlugError {}

fn validate_raw_slug(slug: &str) -> Result<(), RoutingSlugError> {
    if slug.is_empty() {
        return Err(RoutingSlugError::Empty);
    }
    if slug.len() > MAX_ROUTING_SLUG_LEN {
        return Err(RoutingSlugError::TooLong {
            len: slug.len(),
            max: MAX_ROUTING_SLUG_LEN,
        });
    }
    if !slug.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(RoutingSlugError::InvalidChar);
    }
    if slug == "." || slug.contains("..") {
        return Err(RoutingSlugError::PathTraversal);
    }
    if slug.contains(['?', '#', '\\', '%', ';', '/']) {
        return Err(RoutingSlugError::InvalidChar);
    }
    Ok(())
}

fn validate_routing_upstream(provider: ProviderId, upstream: &str) -> Result<(), RoutingSlugError> {
    if upstream.is_empty() {
        return Err(RoutingSlugError::EmptyUpstreamModel);
    }
    if upstream == "." || upstream.contains("..") {
        return Err(RoutingSlugError::PathTraversal);
    }
    if !upstream.bytes().all(|b| (0x21..=0x7E).contains(&b))
        || upstream.contains(['?', '#', '\\', '%', ';'])
    {
        return Err(RoutingSlugError::InvalidChar);
    }

    match provider {
        ProviderId::OpenRouter => validate_openrouter_config_model_id(upstream)
            .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string())),
        ProviderId::OpenCodeGo => validate_opencode_go_model(upstream)
            .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string())),
        ProviderId::OpenAiCodex => {
            if upstream.contains('/') {
                return Err(RoutingSlugError::InvalidUpstreamModel(
                    "codex model ID must not contain '/'".to_string(),
                ));
            }
            validate_codex_model_syntax(upstream)
                .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string()))
        }
        ProviderId::Ollama => {
            if upstream.contains('/') {
                return Err(RoutingSlugError::InvalidUpstreamModel(
                    "ollama model ID must not contain '/'".to_string(),
                ));
            }
            validate_ollama_model_syntax(upstream)
                .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string()))
        }
        ProviderId::OllamaLocal => validate_ollama_local_model_id(upstream)
            .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string())),
        ProviderId::Gemini => {
            if upstream.contains('/') {
                return Err(RoutingSlugError::InvalidUpstreamModel(
                    "gemini model ID must not contain '/'".to_string(),
                ));
            }
            if upstream.len() > MAX_GEMINI_MODEL_LEN {
                return Err(RoutingSlugError::InvalidUpstreamModel(format!(
                    "gemini model ID exceeds maximum length of {MAX_GEMINI_MODEL_LEN} characters"
                )));
            }
            Ok(())
        }
        ProviderId::CustomOpenAi => validate_custom_model_syntax(upstream)
            .map(|_| ())
            .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string())),
    }
}

pub fn encode_routing_slug(target: &CanonicalModelRef, effort: Option<RoutingEffort>) -> String {
    let prefix = target.provider.wire_prefix();
    let eid_extra = match (target.provider, target.endpoint_id.as_deref()) {
        (ProviderId::CustomOpenAi, Some(eid)) => eid.len() + 2,
        _ => 0,
    };
    let effort_len = effort.map_or(0, |e| 2 + e.as_str().len());
    let mut slug = String::with_capacity(
        prefix.len() + 2 + eid_extra + target.upstream_model.len() + 4 + effort_len,
    );
    slug.push_str(prefix);
    slug.push_str("--");
    if target.provider == ProviderId::CustomOpenAi
        && let Some(eid) = target.endpoint_id.as_deref()
    {
        slug.push_str(eid);
        slug.push_str("--");
    }
    for ch in target.upstream_model.chars() {
        match ch {
            '~' => slug.push_str("~0"),
            '/' => slug.push_str("~s"),
            ':' => slug.push_str("~c"),
            other => slug.push(other),
        }
    }
    if let Some(eff) = effort {
        slug.push_str("~e");
        slug.push_str(eff.as_str());
    }
    slug
}

pub fn try_encode_routing_slug(
    target: &CanonicalModelRef,
    effort: Option<RoutingEffort>,
) -> Result<String, RoutingSlugError> {
    if target.provider == ProviderId::CustomOpenAi {
        let Some(eid) = target.endpoint_id.as_deref() else {
            return Err(RoutingSlugError::InvalidUpstreamModel(
                "custom endpoint routing ref requires endpoint_id".to_string(),
            ));
        };
        validate_custom_endpoint_id(eid)
            .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string()))?;
    } else if target.endpoint_id.is_some() {
        return Err(RoutingSlugError::InvalidUpstreamModel(
            "endpoint_id is only valid for custom endpoints".to_string(),
        ));
    }
    validate_routing_upstream(target.provider, &target.upstream_model)?;
    let encoded = encode_routing_slug(target, effort);
    if encoded.len() > MAX_ROUTING_SLUG_LEN {
        return Err(RoutingSlugError::TooLong {
            len: encoded.len(),
            max: MAX_ROUTING_SLUG_LEN,
        });
    }
    Ok(encoded)
}

fn decode_canonical_body(rest: &str) -> Result<(String, Option<RoutingEffort>), RoutingSlugError> {
    if rest.is_empty() {
        return Err(RoutingSlugError::EmptyUpstreamModel);
    }
    if rest.contains(':') {
        return Err(RoutingSlugError::InvalidChar);
    }

    let bytes = rest.as_bytes();
    let mut decoded = String::with_capacity(rest.len());
    let mut effort: Option<RoutingEffort> = None;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'~' {
            let Some(&next) = bytes.get(i + 1) else {
                return Err(RoutingSlugError::InvalidEscape("~".to_string()));
            };
            match next {
                b'0' => {
                    decoded.push('~');
                    i += 2;
                }
                b's' => {
                    decoded.push('/');
                    i += 2;
                }
                b'c' => {
                    decoded.push(':');
                    i += 2;
                }
                b'e' => {
                    let eff_str = &rest[i + 2..];
                    if eff_str.contains("~e") {
                        return Err(RoutingSlugError::DuplicateEffort);
                    }
                    if let Some(tilde_pos) = eff_str.find('~') {
                        let esc: String = eff_str[tilde_pos..].chars().take(2).collect();
                        return Err(RoutingSlugError::InvalidEscape(esc));
                    }
                    let parsed = RoutingEffort::parse_wire(eff_str)
                        .ok_or_else(|| RoutingSlugError::InvalidEffort(eff_str.to_string()))?;
                    effort = Some(parsed);
                    break;
                }
                other => {
                    return Err(RoutingSlugError::InvalidEscape(format!(
                        "~{}",
                        other as char
                    )));
                }
            }
        } else {
            decoded.push(b as char);
            i += 1;
        }
    }

    Ok((decoded, effort))
}

pub fn parse_routing_slug(slug: &str) -> Result<RoutedModel, RoutingSlugError> {
    validate_raw_slug(slug)?;

    if let Some((prefix, rest)) = slug.split_once("--")
        && let Some(provider) = ProviderId::from_wire_prefix(prefix)
    {
        if provider == ProviderId::CustomOpenAi {
            let Some((endpoint_id, model_rest)) = rest.split_once("--") else {
                return Err(RoutingSlugError::InvalidUpstreamModel(
                    "custom routing slug must include '<endpoint_id>--<model>'".to_string(),
                ));
            };
            validate_custom_endpoint_id(endpoint_id)
                .map_err(|e| RoutingSlugError::InvalidUpstreamModel(e.to_string()))?;
            let (upstream_model, effort) = decode_canonical_body(model_rest)?;
            validate_routing_upstream(provider, &upstream_model)?;
            return Ok(RoutedModel {
                target: CanonicalModelRef::custom(endpoint_id, upstream_model),
                effort,
            });
        }
        let (upstream_model, effort) = decode_canonical_body(rest)?;
        validate_routing_upstream(provider, &upstream_model)?;
        return Ok(RoutedModel {
            target: CanonicalModelRef::new(provider, upstream_model),
            effort,
        });
    }

    parse_legacy_slug(slug)
}

pub fn parse_legacy_slug(slug: &str) -> Result<RoutedModel, RoutingSlugError> {
    validate_raw_slug(slug)?;

    if is_supported_gemini_model(slug) {
        return Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::Gemini, slug),
            effort: None,
        });
    }

    if let Some(requested) = opencode_go_upstream_model(slug) {
        let (upstream, suffix) = split_opencode_go_effort_suffix(requested);
        return Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenCodeGo, upstream),
            effort: suffix.and_then(RoutingEffort::parse_wire),
        });
    }

    if is_ollama_model(slug) {
        return Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::Ollama, slug),
            effort: None,
        });
    }

    if is_codex_model(slug) {
        return Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenAiCodex, slug),
            effort: None,
        });
    }

    Err(RoutingSlugError::UnknownProvider(slug.to_string()))
}

#[cfg(test)]
mod tests;
