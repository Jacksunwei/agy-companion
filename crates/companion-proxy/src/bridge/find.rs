use crate::ProxyState;
use crate::activity::TelemetryProvider;

use super::collect::{BridgeSnapshot, collect_bridge_data};
use super::types::{
    FindModelsArgs, FindModelsOutput, FindModelsPrivacy, MAX_MCP_TOOL_PAYLOAD_BYTES,
    McpModelVariant,
};
use super::variants::build_candidate_variants;

pub(crate) async fn execute_find_models(
    state: &ProxyState,
    client_ls_address: Option<&str>,
    client_hook_active: bool,
    args: FindModelsArgs,
) -> FindModelsOutput {
    let data = collect_bridge_data(state, client_ls_address, client_hook_active, false).await;
    build_find_models_output(&data, &args)
}

/// Pure `find_models` projection shared by the live `:24141` bridge and offline CLI fallback.
pub fn build_find_models_output(data: &BridgeSnapshot, args: &FindModelsArgs) -> FindModelsOutput {
    let provider_filter = args
        .provider
        .as_deref()
        .and_then(TelemetryProvider::from_str_name);

    let mut candidates = build_candidate_variants(data, !args.enabled_only, provider_filter, true);
    let ls_hydrated = data.dispatch.ls_hydrated;
    let query_lower = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_ascii_lowercase);

    candidates.retain(|c| {
        match args.privacy {
            FindModelsPrivacy::LocalOnly => {
                if c.variant.provider != "ollama-local" {
                    return false;
                }
            }
            FindModelsPrivacy::ZdrOnly => {
                let is_local = c.variant.provider == "ollama-local";
                let is_strict_or = c.variant.provider == "openrouter" && c.zdr_status == "strict";
                if !is_local && !is_strict_or {
                    return false;
                }
            }
            FindModelsPrivacy::Any => {}
        }

        if args.requires_tools && !c.supports_tools {
            return false;
        }
        if args.requires_vision && !c.variant.caps.iter().any(|cap| cap == "vision") {
            return false;
        }
        if let Some(min_ctx) = args.min_ctx_k
            && c.variant.ctx_k < min_ctx
        {
            return false;
        }
        if args.enabled_only && !c.enabled {
            return false;
        }
        if args.callable_only {
            if ls_hydrated {
                if !c.variant.callable_via_invoke_subagent {
                    return false;
                }
            } else if !c.enabled
                || !c.supports_tools
                || c.training_opt_in
                || c.zdr_blocked
                || c.quota_exhausted
            {
                return false;
            }
        }
        if let Some(ref q) = query_lower {
            let matches_query = c.variant.id.to_ascii_lowercase().contains(q)
                || c.display_name_lower.contains(q)
                || c.variant
                    .routing_slug
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(q))
                || c.variant
                    .invoke_subagent_model
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(q))
                || c.variant.provider.contains(q);
            if !matches_query {
                return false;
            }
        }
        true
    });

    candidates.sort_by(|a, b| {
        let a_ready = TelemetryProvider::from_str_name(&a.variant.provider)
            .is_some_and(|p| data.provider_ready[p.index()]);
        let b_ready = TelemetryProvider::from_str_name(&b.variant.provider)
            .is_some_and(|p| data.provider_ready[p.index()]);
        b.variant
            .callable_via_invoke_subagent
            .cmp(&a.variant.callable_via_invoke_subagent)
            .then_with(|| b.enabled.cmp(&a.enabled))
            .then_with(|| b.is_primary_effort.cmp(&a.is_primary_effort))
            .then_with(|| b_ready.cmp(&a_ready))
            .then_with(|| a.provider_order.cmp(&b.provider_order))
            .then_with(|| a.variant.id.cmp(&b.variant.id))
            .then_with(|| a.variant.effort.cmp(&b.variant.effort))
    });

    let total_matches = candidates.len();
    let variants: Vec<McpModelVariant> = candidates
        .into_iter()
        .take(args.limit)
        .map(|c| c.variant)
        .collect();

    let mut output = FindModelsOutput {
        total_matches,
        returned: variants.len(),
        variants,
    };

    while serde_json::to_vec(&output)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
        > MAX_MCP_TOOL_PAYLOAD_BYTES
    {
        if output.variants.pop().is_some() {
            output.returned = output.variants.len();
        } else {
            break;
        }
    }

    output
}
