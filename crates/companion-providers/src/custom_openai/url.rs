use companion_core::validate_upstream_url;
use url::{Origin, Url};

use crate::ProviderError;

const DEFAULT_CUSTOM_OPENAI_BASE_PATH: &str = "/v1";
const CHAT_COMPLETIONS_SUFFIX: &str = "/chat/completions";
const MODELS_SUFFIX: &str = "/models";

/// Normalizes a user-supplied OpenAI-compatible base URL using S3/C4 enforcement while
/// preserving non-empty API version/gateway paths verbatim (e.g. `/v1`, `/api/v1`, `/api/v3`,
/// `/api/paas/v4`, `/openai/v1`, `/v1beta/openai`) and defaulting empty paths to `/v1`.
///
/// Returns `(normalized_url, normalized_base_url, normalized_base_path)`.
pub fn normalize_custom_openai_base_url(raw: &str) -> Result<(Url, String, String), ProviderError> {
    validate_upstream_url(raw).map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

    let parsed = Url::parse(raw).map_err(|err| {
        ProviderError::InvalidConfig(format!("malformed Custom OpenAI base URL: {err}"))
    })?;
    if !matches!(parsed.origin(), Origin::Tuple(..)) {
        return Err(ProviderError::InvalidConfig(
            "Custom OpenAI base URL must have a tuple origin".to_string(),
        ));
    }

    let origin = parsed.origin().ascii_serialization();
    let mut base_path = parsed.path().trim_end_matches('/');
    if let Some(stripped) = base_path.strip_suffix(CHAT_COMPLETIONS_SUFFIX) {
        base_path = stripped.trim_end_matches('/');
    } else if let Some(stripped) = base_path.strip_suffix(MODELS_SUFFIX) {
        base_path = stripped.trim_end_matches('/');
    }

    let effective_base_path = if base_path.is_empty() {
        DEFAULT_CUSTOM_OPENAI_BASE_PATH
    } else {
        base_path
    };

    let normalized_str = format!("{origin}{effective_base_path}");
    let normalized = Url::parse(&normalized_str).map_err(|_| {
        ProviderError::InvalidConfig(
            "normalized Custom OpenAI base URL failed re-parse".to_string(),
        )
    })?;

    if !matches!(normalized.origin(), Origin::Tuple(..))
        || normalized.scheme() != parsed.scheme()
        || normalized.host_str() != parsed.host_str()
        || normalized.port_or_known_default() != parsed.port_or_known_default()
        || !normalized.username().is_empty()
        || normalized.password().is_some()
        || normalized.query().is_some()
        || normalized.fragment().is_some()
        || normalized.path() != effective_base_path
    {
        return Err(ProviderError::InvalidConfig(
            "Custom OpenAI base URL normalization invariant failed".to_string(),
        ));
    }

    Ok((normalized, normalized_str, effective_base_path.to_string()))
}

/// Normalizes a user-supplied OpenAI-compatible base URL into its canonical string form.
pub fn normalize_custom_openai_base_url_str(raw: &str) -> Result<String, ProviderError> {
    let (_, normalized, _) = normalize_custom_openai_base_url(raw)?;
    Ok(normalized)
}

/// Builds an S3-validated endpoint URL under a normalized custom OpenAI base URL.
pub(crate) fn build_custom_openai_endpoint_url(
    base_url: &Url,
    normalized_base_url: &str,
    normalized_base_path: &str,
    suffix: &str,
) -> Result<Url, ProviderError> {
    let expected_path = format!("{normalized_base_path}{suffix}");
    let candidate = format!("{normalized_base_url}{suffix}");
    let parsed = Url::parse(&candidate).map_err(|_| {
        ProviderError::InvalidConfig(
            "Custom OpenAI endpoint URL failed canonical parse".to_string(),
        )
    })?;

    if parsed.scheme() != base_url.scheme()
        || parsed.host_str() != base_url.host_str()
        || parsed.port_or_known_default() != base_url.port_or_known_default()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query().is_some()
        || parsed.path() != expected_path
    {
        return Err(ProviderError::InvalidConfig(
            "Custom OpenAI endpoint URL failed post-parse equivalence check".to_string(),
        ));
    }

    Ok(parsed)
}
