#![forbid(unsafe_code)]

mod opencode_go;
mod openrouter;
pub mod server;
mod tools;
pub mod types;
mod ui_resource;

#[cfg(test)]
mod tests;

pub use companion_core::protocol::{
    CloudCodeStatus, HostPlatform, ProxyHealthSummary, StatsSnapshot,
};
pub use opencode_go::{OpenCodeGoStatus, OpenCodeGoTestPayload, SaveOpenCodeGoArgs};
pub use server::{CompanionUiServer, DEFAULT_PROBE_TIMEOUT_SECS};
pub use types::{
    AccountPlan, AccountPlanMode, AccountPlanStatus, AntigravityQuotaBucket, AntigravityQuotaGroup,
    AntigravitySubscription, AntigravitySubscriptionState, ApiKeyPatch, CloudCodeSettingsPatch,
    CodexSettingsPatch, CompleteCodexLoginArgs, GeminiSettingsPatch, GetUsageArgs,
    OllamaBalanceStatus, OllamaSettingsPatch, ProvidersSettingsPatch, ProxySettingsPatch,
    ResolvedAccountPlan, SaveSettingsArgs, SettingsSnapshot, StartCodexLoginPayload,
    TestConnectionArgs, TestConnectionPayload, TestConnectionProvider, UiError, UiHtmlSource,
    UiServerOptions, UpdateLifecycleState, UpdateStatusProvider, UpdateStatusSnapshot,
    UsageRangeArg,
};
pub use ui_resource::{EMBEDDED_UI_HTML, MAX_UI_HTML_BYTES, UI_HTML_ENV_VAR};
