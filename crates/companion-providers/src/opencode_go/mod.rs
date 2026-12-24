//! OpenCode Go subscription adapter (OpenAI chat-completions, Responses API, and
//! Anthropic Messages API over `https://opencode.ai/inference/go`).

pub mod dialect;
pub mod provider;
pub mod translate;
pub mod usage_cache;

#[cfg(test)]
mod messages_tests;
#[cfg(test)]
mod tests;

pub use dialect::{
    OPENCODE_GO_CHAT_COMPLETIONS_PATH, OPENCODE_GO_MESSAGES_PATH, OPENCODE_GO_RESPONSES_PATH,
    OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX, OpenCodeGoDialect, OpenCodeGoMessagesDialect,
    OpenCodeGoResponsesDialect,
};
pub use provider::{
    OPENCODE_GO_NOT_AUTHENTICATED_MSG, OpenCodeGoProvider, OpenCodeGoUsage, OpenCodeGoUsageWindow,
    enable_opencode_go_catalog_refresh, opencode_go_models_list, parse_gemini_opencode_go_path,
    parse_opencode_go_usage,
};
pub use translate::{
    requested_effort_from_gemini, requested_effort_from_gemini_root,
    sanitize_opencode_go_error_json,
};
pub use usage_cache::{
    OPENCODE_GO_USAGE_ERROR_TTL, OPENCODE_GO_USAGE_TTL, OpenCodeGoUsageCache,
    OpenCodeGoUsageSnapshot,
};
