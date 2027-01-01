pub mod balance;

#[cfg(test)]
mod tests;

use companion_core::validate_upstream_url;
use url::{Origin, Url};

pub use balance::{
    DEFAULT_DEEPSEEK_BALANCE_TIMEOUT, DeepSeekBalanceSnapshot, DeepSeekCurrencyBalance,
    MAX_DEEPSEEK_BALANCE_BODY_BYTES, deepseek_balance_url, fetch_deepseek_balance,
    fetch_deepseek_balance_from_url, is_deepseek_balance_auth_error,
};

/// Returns `true` strictly when `base_url` is a valid `https://` URL whose host is
/// `deepseek.com` or a subdomain `*.deepseek.com`, with no embedded credentials.
pub fn is_deepseek_official_host(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.is_empty() || validate_upstream_url(trimmed).is_err() {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.origin(), Origin::Tuple(..))
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    host_lower == "deepseek.com" || host_lower.ends_with(".deepseek.com")
}
