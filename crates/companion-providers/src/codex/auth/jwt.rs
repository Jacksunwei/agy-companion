use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{SecondsFormat, Utc};
use companion_core::{
    AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, CodexSignInBinding, SecretString,
};
use serde::Deserialize;

use crate::ProviderError;

const MAX_JWT_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_ACCOUNT_ID_LEN: usize = 128;
const MAX_PLAN_TYPE_LEN: usize = 32;
const MAX_EMAIL_LEN: usize = 254;

#[derive(Deserialize)]
pub(super) struct OAuthTokenResponse {
    pub(super) access_token: String,
    #[serde(default)]
    pub(super) refresh_token: Option<String>,
    #[serde(default)]
    pub(super) id_token: Option<String>,
    #[serde(default)]
    pub(super) expires_in: Option<u64>,
}

pub(super) struct DecodedJwtClaims {
    account_id: Option<String>,
    plan_type: Option<String>,
    email_hint: Option<String>,
    exp_secs: Option<u64>,
}

pub(super) fn decode_jwt_payload_claims(token: &str) -> Result<DecodedJwtClaims, ProviderError> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ProviderError::OAuth(
            "OAuth token is not a valid 3-segment JWT".to_string(),
        ));
    };
    if header.is_empty() || payload.is_empty() || signature.is_empty() {
        return Err(ProviderError::OAuth(
            "OAuth token contains an empty JWT segment".to_string(),
        ));
    }

    let max_encoded_len = (MAX_JWT_PAYLOAD_BYTES * 4) / 3 + 4;
    if payload.len() > max_encoded_len {
        return Err(ProviderError::OAuth(
            "OAuth JWT payload exceeds maximum allowed size".to_string(),
        ));
    }

    let decoded = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .map_err(|_| {
            ProviderError::OAuth("OAuth JWT payload is not valid Base64URL".to_string())
        })?;
    if decoded.len() > MAX_JWT_PAYLOAD_BYTES {
        return Err(ProviderError::OAuth(
            "OAuth JWT payload exceeds maximum decoded size".to_string(),
        ));
    }

    let value: serde_json::Value = serde_json::from_slice(&decoded)
        .map_err(|_| ProviderError::OAuth("OAuth JWT payload is not valid JSON".to_string()))?;
    let Some(obj) = value.as_object() else {
        return Err(ProviderError::OAuth(
            "OAuth JWT payload must be a JSON object".to_string(),
        ));
    };

    let auth_ns = obj
        .get("https://api.openai.com/auth")
        .and_then(serde_json::Value::as_object);
    let profile_ns = obj
        .get("https://api.openai.com/profile")
        .and_then(serde_json::Value::as_object);

    let raw_account_id = auth_ns
        .and_then(|ns| ns.get("chatgpt_account_id"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            obj.get("chatgpt_account_id")
                .and_then(serde_json::Value::as_str)
        });
    let account_id = match raw_account_id {
        Some(raw) => Some(validate_account_id(raw)?),
        None => None,
    };

    let raw_plan_type = auth_ns
        .and_then(|ns| ns.get("chatgpt_plan_type"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            obj.get("chatgpt_plan_type")
                .and_then(serde_json::Value::as_str)
        });
    let plan_type = raw_plan_type.and_then(sanitize_plan_type);

    let raw_email = obj
        .get("email")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            profile_ns
                .and_then(|ns| ns.get("email"))
                .and_then(serde_json::Value::as_str)
        });
    let email_hint = raw_email.and_then(sanitize_email_hint);

    let exp_secs = obj.get("exp").and_then(serde_json::Value::as_u64);

    Ok(DecodedJwtClaims {
        account_id,
        plan_type,
        email_hint,
        exp_secs,
    })
}

fn validate_account_id(raw: &str) -> Result<String, ProviderError> {
    if !is_header_safe_ascii(raw) || raw.len() > MAX_ACCOUNT_ID_LEN {
        return Err(ProviderError::OAuth(
            "OAuth JWT chatgpt_account_id is invalid or unsafe for HTTP headers".to_string(),
        ));
    }
    Ok(raw.to_string())
}

fn sanitize_plan_type(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PLAN_TYPE_LEN
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Validates and returns the full ChatGPT account email for UI display:
/// - `"jack@example.com"` → `Some("jack@example.com")`
/// - `"élan@example.com"` → `Some("élan@example.com")`
/// - malformed / control / whitespace → `None`
pub(super) fn sanitize_email_hint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_EMAIL_LEN
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    Some(trimmed.to_string())
}

pub(super) fn build_credentials_from_token_response(
    resp: OAuthTokenResponse,
    previous: Option<&CodexCredentials>,
    now_ms: u64,
) -> Result<CodexCredentials, ProviderError> {
    if !is_header_safe_ascii(&resp.access_token) {
        return Err(ProviderError::OAuth(
            "OAuth token response contained an invalid access_token".to_string(),
        ));
    }

    let access_claims = decode_jwt_payload_claims(&resp.access_token)?;

    let id_token = match resp.id_token {
        Some(tok) if !tok.is_empty() => {
            if !is_header_safe_ascii(&tok) {
                return Err(ProviderError::OAuth(
                    "OAuth token response contained an invalid id_token".to_string(),
                ));
            }
            Some(SecretString::new(tok))
        }
        _ => previous.and_then(|p| p.id_token.clone()),
    };

    let id_claims = match id_token.as_ref() {
        Some(tok) => decode_jwt_payload_claims(tok.expose()).ok(),
        None => None,
    };

    let refresh_token = match resp.refresh_token {
        Some(tok) if !tok.is_empty() => {
            if !is_header_safe_ascii(&tok) {
                return Err(ProviderError::OAuth(
                    "OAuth token response contained an invalid refresh_token".to_string(),
                ));
            }
            SecretString::new(tok)
        }
        _ => previous.map(|p| p.refresh_token.clone()).ok_or_else(|| {
            ProviderError::OAuth("OAuth token response missing required refresh_token".to_string())
        })?,
    };

    let account_id = access_claims
        .account_id
        .or_else(|| id_claims.as_ref().and_then(|c| c.account_id.clone()))
        .or_else(|| previous.map(|p| p.account_id.clone()))
        .ok_or_else(|| {
            ProviderError::OAuth("OAuth JWT missing required chatgpt_account_id claim".to_string())
        })?;

    let plan_type = access_claims
        .plan_type
        .or_else(|| id_claims.as_ref().and_then(|c| c.plan_type.clone()))
        .or_else(|| previous.and_then(|p| p.plan_type.clone()));

    let email_hint = id_claims
        .as_ref()
        .and_then(|c| c.email_hint.clone())
        .or(access_claims.email_hint)
        .or_else(|| previous.and_then(|p| p.email_hint.clone()));

    let expires_at_ms = match access_claims.exp_secs {
        Some(exp) if exp > 0 => exp.checked_mul(1000).ok_or_else(|| {
            ProviderError::OAuth("OAuth JWT exp timestamp overflowed".to_string())
        })?,
        _ => match resp.expires_in {
            Some(secs) if secs > 0 => secs
                .checked_mul(1000)
                .and_then(|delta| now_ms.checked_add(delta))
                .ok_or_else(|| {
                    ProviderError::OAuth("OAuth expires_in timestamp overflowed".to_string())
                })?,
            _ => {
                return Err(ProviderError::OAuth(
                    "OAuth token missing valid exp claim and expires_in".to_string(),
                ));
            }
        },
    };

    let quota_binding = previous
        .filter(|p| p.account_id == account_id)
        .and_then(|p| p.quota_binding)
        .unwrap_or_else(CodexSignInBinding::new_random);
    let creds = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new(resp.access_token),
        refresh_token,
        id_token,
        account_id,
        expires_at_ms,
        plan_type,
        email_hint,
        last_refresh_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        quota_binding: Some(quota_binding),
    };
    creds
        .validate()
        .map_err(|err| ProviderError::OAuth(err.to_string()))?;
    Ok(creds)
}

pub(super) fn is_header_safe_ascii(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| (0x21..=0x7E).contains(&b))
}
