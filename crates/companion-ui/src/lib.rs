#![forbid(unsafe_code)]

pub mod agents;
#[cfg(feature = "dev-debug")]
pub mod dev_debug;
mod opencode_go;
mod openrouter;
pub mod server;
mod tools;
pub mod types;
mod ui_resource;

#[cfg(test)]
mod tests;

pub use agents::{
    AgentHarnessSettingsPatch, AgentProvidersSettingsPatch, GrokBuildSettingsPatch,
    LoginAgentProviderArgs, LoginAgentProviderPayload, SetupGrokBuildRuntimeArgs,
    SetupGrokBuildRuntimePayload, TestAgentProviderArgs, TestAgentProviderPayload,
};
pub use companion_core::protocol::{
    CloudCodeStatus, HostPlatform, ProxyHealthSummary, StatsSnapshot,
};
pub use companion_providers::agents::{AgentHarnessRuntimeStatus, AgentProvidersStatus};
pub use opencode_go::{OpenCodeGoStatus, OpenCodeGoTestPayload, SaveOpenCodeGoArgs};
pub use server::{CompanionUiServer, DEFAULT_PROBE_TIMEOUT_SECS};
pub use types::{
    AccountPlan, AccountPlanMode, AccountPlanStatus, AntigravityQuotaBucket, AntigravityQuotaGroup,
    AntigravitySubscription, AntigravitySubscriptionState, ApiKeyPatch, CloudCodeSettingsPatch,
    CodexSettingsPatch, CompleteCodexLoginArgs, GeminiSettingsPatch, GetOllamaLocalModelsArgs,
    GetOllamaLocalModelsResult, GetUsageArgs, OllamaBalanceStatus, OllamaLocalSettingsPatch,
    OllamaSettingsPatch, ProvidersSettingsPatch, ProxySettingsPatch, ResolvedAccountPlan,
    SaveSettingsArgs, SettingsSnapshot, StartCodexLoginPayload, TestConnectionArgs,
    TestConnectionPayload, TestConnectionProvider, UiError, UiHtmlSource, UiServerOptions,
    UpdateLifecycleState, UpdateStatusProvider, UpdateStatusSnapshot, UsageRangeArg,
};
pub use ui_resource::{EMBEDDED_UI_HTML, MAX_UI_HTML_BYTES, UI_HTML_ENV_VAR};

#[cfg(test)]
mod dev_debug_ui_tests {
    use crate::EMBEDDED_UI_HTML;

    #[test]
    fn embedded_ui_html_matches_dev_debug_feature_gate() {
        assert!(!EMBEDDED_UI_HTML.trim().is_empty());

        #[cfg(not(feature = "dev-debug"))]
        {
            assert!(!EMBEDDED_UI_HTML.contains("dev-debug-toggle"));
            assert!(!EMBEDDED_UI_HTML.contains("get_debug_config"));
            assert!(!EMBEDDED_UI_HTML.contains("set_debug_config"));
        }

        #[cfg(feature = "dev-debug")]
        {
            let dist_dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../ui/dist-dev/index.html");
            if dist_dev.is_file() {
                assert!(EMBEDDED_UI_HTML.contains("dev-debug-toggle"));
                assert!(EMBEDDED_UI_HTML.contains("get_debug_config"));
                assert!(EMBEDDED_UI_HTML.contains("set_debug_config"));
            }
        }
    }
}
