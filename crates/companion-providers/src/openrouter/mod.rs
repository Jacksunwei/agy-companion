mod catalog;
mod classify;
mod key_info;
mod provider;

#[cfg(test)]
mod tests;

pub use catalog::{
    DEFAULT_OPENROUTER_CATALOG_TTL, MAX_OPENROUTER_MODELS_BODY_BYTES, OpenRouterCatalogCache,
    OpenRouterCatalogPriceObserver, OpenRouterCatalogSnapshot, OpenRouterModelInfo,
    OpenRouterModelPricing, filter_openrouter_models, parse_non_negative_usd_rate,
    parse_openrouter_models_response,
};
pub use classify::{
    CodingFilterReason, MAX_OPENROUTER_ZDR_BODY_BYTES, OpenRouterZdrStatus,
    classify_coding_fitness, has_colon_modifier, parse_openrouter_zdr_endpoints_response,
};
pub use key_info::{
    DEFAULT_OPENROUTER_METADATA_TIMEOUT, MAX_OPENROUTER_KEY_BODY_BYTES, OpenRouterKeyInfo,
    fetch_openrouter_key_info, parse_openrouter_key_info,
};
pub use provider::{
    OPENROUTER_HTTP_REFERER, OPENROUTER_X_TITLE, OpenRouterDialect, OpenRouterProvider,
    curated_openrouter_models_list,
};
