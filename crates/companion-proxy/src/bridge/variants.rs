use std::collections::HashMap;

use companion_core::{
    CURATED_CODEX_MODELS, CURATED_GEMINI_MODELS, CURATED_OLLAMA_MODELS, CURATED_OPENROUTER_MODELS,
    CanonicalModelRef, DEFAULT_GEMINI_CONTEXT_WINDOW, FALLBACK_CODEX_CONTEXT_WINDOW,
    FALLBACK_OLLAMA_CONTEXT_WINDOW, FALLBACK_OPENROUTER_CONTEXT_WINDOW, OllamaThinkingSupport,
    OpenCodeGoModelInfo, ProviderId, RoutingEffort, encode_routing_slug, find_curated_codex_model,
    find_curated_ollama_model, find_curated_openrouter_model, find_opencode_go_model,
    is_supported_gemini_model, lookup_static_placeholder, normalize_ollama_config_model_id,
    normalize_openrouter_config_model_id, opencode_go_catalog, opencode_go_model_available,
    opencode_go_picker_efforts, opencode_go_upstream_model, openrouter_to_proxy_slug,
    validate_ollama_local_model_id, validate_openrouter_config_model_id,
};
use companion_providers::{OpenRouterModelInfo, has_colon_modifier};

use crate::activity::TelemetryProvider;

use super::collect::CollectedBridgeData;
use super::types::{AntigravityGroupStatus, McpModelVariant, SidecarRoModelEntry};

#[derive(Clone)]
pub(crate) struct CandidateVariant {
    pub(crate) variant: McpModelVariant,
    pub(crate) is_primary_effort: bool,
    pub(crate) enabled: bool,
    pub(crate) supports_tools: bool,
    pub(crate) training_opt_in: bool,
    pub(crate) zdr_blocked: bool,
    pub(crate) quota_exhausted: bool,
    pub(crate) zdr_status: String,
    pub(crate) display_name_lower: String,
    pub(crate) provider_order: u8,
}

fn round_usd_per_1m(v: f64) -> f64 {
    if !v.is_finite() || v < 0.0 {
        0.0
    } else {
        (v * 10_000.0).round() / 10_000.0
    }
}

fn extract_effort_from_label(label: &str) -> Option<&'static str> {
    let trimmed = label.trim();
    for (suffix, eff) in [
        ("(Low)", "low"),
        ("(Medium)", "medium"),
        ("(High)", "high"),
        ("(XHigh)", "xhigh"),
        ("(Extra)", "xhigh"),
        ("(Max)", "max"),
        ("(Off)", "off"),
        ("(On)", "on"),
    ] {
        if trimmed.len() >= suffix.len()
            && trimmed[trimmed.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return Some(eff);
        }
    }
    None
}

fn infer_antigravity_group_exhausted(
    model_id: &str,
    label: &str,
    groups: Option<&[AntigravityGroupStatus]>,
) -> bool {
    let Some(groups) = groups else {
        return false;
    };
    let lower_id = model_id.to_ascii_lowercase();
    let lower_label = label.to_ascii_lowercase();
    for g in groups {
        let g_lower = g.name.to_ascii_lowercase();
        let matches = if lower_id.contains("claude") || lower_label.contains("claude") {
            g_lower.contains("claude")
        } else if lower_id.contains("gemini") || lower_label.contains("gemini") {
            g_lower.contains("gemini")
        } else if lower_id.contains("gpt") || lower_label.contains("gpt") {
            g_lower.contains("gpt")
        } else {
            false
        };
        if matches && (g.disabled || g.w5h_pct == Some(0) || g.weekly_pct == Some(0)) {
            return true;
        }
    }
    false
}

pub(crate) fn build_candidate_variants(
    data: &CollectedBridgeData,
    include_disabled_catalog: bool,
    provider_filter: Option<TelemetryProvider>,
    include_find_fields: bool,
) -> Vec<CandidateVariant> {
    let mut out = Vec::new();

    let ls_hydrated = data.dispatch.ls_hydrated;
    let want = |tp: TelemetryProvider| provider_filter.is_none_or(|f| f == tp);

    // 1. Built-in Antigravity models (only from live Sidecar snapshot).
    if want(TelemetryProvider::Antigravity)
        && let Some(ref snap) = data.sidecar
        && ls_hydrated
    {
        let agy_entry = data.providers.get("antigravity");
        let agy_groups = agy_entry.and_then(|e| e.groups.as_deref());
        let agy_cost_tier = if agy_entry.and_then(|e| e.tier.as_ref()).is_some() {
            "subscription"
        } else {
            "unknown"
        };
        let agy_exhausted = data.provider_exhausted[TelemetryProvider::Antigravity.index()];

        for entry in &snap.models {
            if entry
                .model_url
                .as_deref()
                .is_some_and(|u| u.starts_with("gemini-api://"))
                || entry
                    .model_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("companion/"))
                || entry
                    .alias
                    .as_deref()
                    .is_some_and(|a| a.starts_with("companion/"))
            {
                continue;
            }
            let enabled = entry.in_client_configs && !entry.disabled;
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let raw_ref = entry
                .model_id
                .as_deref()
                .or(entry.alias.as_deref())
                .unwrap_or(&entry.label);
            let canonical_id = lookup_static_placeholder(raw_ref)
                .map(|m| m.model_id.to_string())
                .unwrap_or_else(|| companion_core::canonicalize_model_id(raw_ref));
            let effort = extract_effort_from_label(&entry.label).map(str::to_string);

            // Guardrail #1: only built-in models use quota_remaining_fraction.
            let mut ls_w5h_pct = entry
                .quota_remaining_fraction
                .filter(|f| f.is_finite())
                .map(|f| (f.clamp(0.0, 1.0) * 100.0).round() as u8);
            let group_exhausted =
                infer_antigravity_group_exhausted(&canonical_id, &entry.label, agy_groups);
            if group_exhausted {
                ls_w5h_pct = Some(0);
            }
            let quota_exhausted = agy_exhausted || group_exhausted || ls_w5h_pct == Some(0);

            let (invoke_subagent_model, create_conversation_model_id, callable) =
                if ls_hydrated && enabled && !quota_exhausted {
                    (Some(entry.label.clone()), entry.model_id.clone(), true)
                } else {
                    (None, None, false)
                };

            let ctx_k = if canonical_id.contains("claude") {
                1000
            } else if canonical_id.contains("gemini") {
                1048
            } else {
                200
            };
            let caps = vec![
                "tools".to_string(),
                "vision".to_string(),
                "think".to_string(),
            ];
            let unavailable_reason = if !include_find_fields {
                None
            } else if !enabled {
                Some("disabled_in_settings".to_string())
            } else if quota_exhausted {
                Some("quota_exhausted".to_string())
            } else {
                None
            };
            let is_primary_effort =
                matches!(effort.as_deref(), None | Some("high") | Some("medium"));

            out.push(CandidateVariant {
                variant: McpModelVariant {
                    provider: "antigravity".to_string(),
                    id: canonical_id,
                    effort,
                    invoke_subagent_model,
                    create_conversation_model_id,
                    routing_slug: None,
                    callable_via_invoke_subagent: callable,
                    ctx_k,
                    cost_tier: agy_cost_tier.to_string(),
                    usd_per_1m: None,
                    ls_w5h_pct,
                    caps,
                    enabled: include_find_fields.then_some(enabled),
                    zdr_status: include_find_fields.then(|| "unverified".to_string()),
                    unavailable_reason,
                },
                is_primary_effort,
                enabled,
                supports_tools: true,
                training_opt_in: false,
                zdr_blocked: false,
                quota_exhausted,
                zdr_status: "unverified".to_string(),
                display_name_lower: entry.label.to_ascii_lowercase(),
                provider_order: 0,
            });
        }
    }

    // 2. OpenAI Codex
    if want(TelemetryProvider::OpenAiCodex)
        && (data.active.codex_authenticated
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let codex_exhausted = data.provider_exhausted[TelemetryProvider::OpenAiCodex.index()];
        let mut model_ids: Vec<String> = data.active.codex_enabled_models.clone();
        if include_disabled_catalog {
            for curated in CURATED_CODEX_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }
        for model_id in model_ids {
            let enabled = data.active.codex_authenticated
                && data
                    .active
                    .codex_enabled_models
                    .iter()
                    .any(|m| m == &model_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_codex_model(&model_id);
            let ctx_k = curated.map_or(FALLBACK_CODEX_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let efforts: &[&str] =
                curated.map_or(&["low", "medium", "high"], |m| m.reasoning_efforts);
            let default_eff = if efforts.contains(&"high") {
                "high"
            } else {
                efforts[0]
            };

            for &eff in efforts {
                let effort_enum = RoutingEffort::parse_wire(eff);
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::OpenAiCodex,
                        upstream_model: model_id.clone(),
                    },
                    effort_enum,
                );
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        true,
                        false,
                        false,
                        codex_exhausted,
                        ls_entry,
                    );

                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    true,
                    false,
                    false,
                    codex_exhausted,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "openai-codex".to_string(),
                        id: model_id.clone(),
                        effort: Some(eff.to_string()),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: "subscription".to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps: vec![
                            "tools".to_string(),
                            "vision".to_string(),
                            "think".to_string(),
                        ],
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff == default_eff,
                    enabled: effective_enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: codex_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 1,
                });
            }
        }
    }

    // 3. OpenCode Go
    let ocgo_auth = data.opencode_go_authenticated;
    if want(TelemetryProvider::OpenCodeGo)
        && (ocgo_auth || (include_disabled_catalog && provider_filter.is_some()))
    {
        let ocgo_exhausted = data.provider_exhausted[TelemetryProvider::OpenCodeGo.index()];
        let catalog = opencode_go_catalog();
        let mut model_ids: Vec<String> = data.active.opencode_go_enabled_models.clone();
        if include_disabled_catalog {
            for m in &catalog.models {
                if !model_ids.iter().any(|id| id == &m.id) {
                    model_ids.push(m.id.clone());
                }
            }
        }

        for raw_id in model_ids {
            let bare = opencode_go_upstream_model(&raw_id)
                .unwrap_or(&raw_id)
                .to_string();
            if !opencode_go_model_available(&bare) {
                continue;
            }
            let enabled = ocgo_auth
                && data
                    .active
                    .opencode_go_enabled_models
                    .iter()
                    .any(|id| opencode_go_upstream_model(id).unwrap_or(id) == bare);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let info: Option<OpenCodeGoModelInfo> = find_opencode_go_model(&bare);
            let training_opt_in = info
                .as_ref()
                .map_or_else(|| bare.contains("-contributor"), |m| m.training);
            let supports_tools = info
                .as_ref()
                .is_none_or(|m| m.tool_choices.as_ref().is_none_or(|c| !c.is_empty()));
            let supports_vision = info.as_ref().is_some_and(|m| m.supports_vision);
            let supports_think = info.as_ref().is_some_and(|m| m.reasoning_supported);
            let ctx_k = info.as_ref().map_or(200, |m| m.context_window / 1_000);
            let usd_per_1m = info
                .as_ref()
                .and_then(|m| match (m.input_per_m, m.output_per_m) {
                    (Some(i), Some(o)) => Some([round_usd_per_1m(i), round_usd_per_1m(o)]),
                    _ => None,
                });
            let is_free = bare.ends_with("-free") || usd_per_1m == Some([0.0, 0.0]);
            let cost_tier = if is_free { "free_tier" } else { "subscription" };

            let picker_efforts = opencode_go_picker_efforts(&bare);
            let effort_list: Vec<Option<&'static str>> = if picker_efforts.is_empty() {
                vec![None]
            } else {
                picker_efforts.into_iter().map(Some).collect()
            };
            let default_eff = companion_core::opencode_go_default_effort(&bare);

            for eff_opt in effort_list {
                let effort_enum = eff_opt.and_then(RoutingEffort::parse_wire);
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::OpenCodeGo,
                        upstream_model: bare.clone(),
                    },
                    effort_enum,
                );
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        supports_tools,
                        training_opt_in,
                        false,
                        ocgo_exhausted,
                        ls_entry,
                    );
                let mut caps = Vec::new();
                if supports_tools {
                    caps.push("tools".to_string());
                }
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if supports_think {
                    caps.push("think".to_string());
                }
                if training_opt_in {
                    caps.push("training_opt_in".to_string());
                }
                if is_free {
                    caps.push("free".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    supports_tools,
                    training_opt_in,
                    false,
                    ocgo_exhausted,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "opencode-go".to_string(),
                        id: bare.clone(),
                        effort: eff_opt.map(str::to_string),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled: effective_enabled,
                    supports_tools,
                    training_opt_in,
                    zdr_blocked: false,
                    quota_exhausted: ocgo_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: info
                        .as_ref()
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| bare.to_ascii_lowercase()),
                    provider_order: 2,
                });
            }
        }
    }

    // 4. OpenRouter
    if want(TelemetryProvider::OpenRouter)
        && (data.active.openrouter_authenticated
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let or_exhausted = data.provider_exhausted[TelemetryProvider::OpenRouter.index()];
        let live_by_id: HashMap<&str, &OpenRouterModelInfo> = data
            .openrouter_catalog
            .as_ref()
            .map(|c| c.models.iter().map(|m| (m.id.as_str(), m)).collect())
            .unwrap_or_default();

        let mut model_ids: Vec<String> = Vec::new();
        for raw_id in &data.active.openrouter_enabled_models {
            let norm = normalize_openrouter_config_model_id(raw_id).into_owned();
            if validate_openrouter_config_model_id(&norm).is_ok()
                && !model_ids.iter().any(|m| m == &norm)
            {
                model_ids.push(norm);
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_OPENROUTER_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
            if let Some(ref cat) = data.openrouter_catalog {
                for m in cat.models.iter().filter(|m| m.coding_ready).take(64) {
                    let norm = normalize_openrouter_config_model_id(&m.id).into_owned();
                    if !model_ids.iter().any(|id| id == &norm) {
                        model_ids.push(norm);
                    }
                }
            }
        }

        for canonical_id in model_ids {
            let enabled = data.active.openrouter_authenticated
                && data
                    .active
                    .openrouter_enabled_models
                    .iter()
                    .any(|raw| normalize_openrouter_config_model_id(raw) == canonical_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_openrouter_model(&canonical_id);
            let upstream_lookup =
                companion_core::resolve_openrouter_upstream_model(&canonical_id).into_owned();
            let live = live_by_id
                .get(canonical_id.as_str())
                .or_else(|| live_by_id.get(upstream_lookup.as_str()))
                .copied();
            let meta_rec = data
                .openrouter_metadata
                .get(&upstream_lookup)
                .or_else(|| data.openrouter_metadata.get(&canonical_id));

            let zdr_status = if data.openrouter_zdr_verified {
                match live {
                    Some(info) if info.zdr_strict => "strict",
                    Some(info) if info.zdr_supported => "safety",
                    _ => "none",
                }
            } else {
                "unverified"
            };
            let zdr_blocked = data.active.openrouter_zdr_only && zdr_status != "strict";

            let supports_tools = live
                .map(|m| m.supports_tools)
                .or_else(|| meta_rec.map(|r| r.supports_tools))
                .unwrap_or_else(|| curated.is_some());
            let supports_vision = live
                .map(|m| m.supports_vision)
                .or_else(|| meta_rec.map(|r| r.supports_vision))
                .unwrap_or_else(|| curated.is_some_and(|c| c.supports_vision));
            let supports_think = live
                .map(|m| m.supports_reasoning)
                .or_else(|| meta_rec.map(|r| r.supports_reasoning))
                .unwrap_or_else(|| curated.is_some_and(|c| c.default_reasoning));
            let ctx_k = live
                .and_then(|m| m.context_length)
                .or_else(|| meta_rec.and_then(|r| r.context_length))
                .or_else(|| curated.map(|c| c.context_window))
                .unwrap_or(FALLBACK_OPENROUTER_CONTEXT_WINDOW)
                / 1_000;

            let usd_per_1m = live
                .and_then(|m| match (m.pricing.prompt, m.pricing.completion) {
                    (Some(p), Some(c)) => Some([
                        round_usd_per_1m(p * 1_000_000.0),
                        round_usd_per_1m(c * 1_000_000.0),
                    ]),
                    _ => None,
                })
                .or_else(|| {
                    meta_rec.and_then(|r| {
                        match (r.prompt_usd_per_token, r.completion_usd_per_token) {
                            (Some(p), Some(c)) => Some([
                                round_usd_per_1m(p * 1_000_000.0),
                                round_usd_per_1m(c * 1_000_000.0),
                            ]),
                            _ => None,
                        }
                    })
                });
            let is_free =
                has_colon_modifier(&canonical_id, "free") || usd_per_1m == Some([0.0, 0.0]);
            let cost_tier = if is_free {
                "free_tier"
            } else if let Some([in_m, out_m]) = usd_per_1m {
                if out_m <= 2.0 && in_m <= 0.6 {
                    "payg_low"
                } else if out_m <= 15.0 && in_m <= 5.0 {
                    "payg_mid"
                } else {
                    "payg_frontier"
                }
            } else {
                "unknown"
            };

            let efforts: Vec<Option<companion_core::OpenRouterReasoningEffort>> =
                if let Some(c) = curated {
                    if c.effort_variants.is_empty() {
                        vec![None]
                    } else {
                        c.effort_variants.iter().copied().map(Some).collect()
                    }
                } else {
                    vec![None]
                };
            let default_eff = curated.and_then(|c| c.default_effort);

            for eff_opt in efforts {
                let slug = openrouter_to_proxy_slug(&canonical_id, eff_opt);
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        supports_tools,
                        false,
                        zdr_blocked,
                        or_exhausted,
                        ls_entry,
                    );

                let mut caps = Vec::new();
                if supports_tools {
                    caps.push("tools".to_string());
                }
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if supports_think {
                    caps.push("think".to_string());
                }
                if zdr_status == "strict" {
                    caps.push("zdr".to_string());
                }
                if is_free {
                    caps.push("free".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }

                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    supports_tools,
                    false,
                    zdr_blocked,
                    or_exhausted,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "openrouter".to_string(),
                        id: canonical_id.clone(),
                        effort: eff_opt.map(|e| e.as_str().to_string()),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| zdr_status.to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled: effective_enabled,
                    supports_tools,
                    training_opt_in: false,
                    zdr_blocked,
                    quota_exhausted: or_exhausted,
                    zdr_status: zdr_status.to_string(),
                    display_name_lower: live
                        .map(|m| m.name.to_ascii_lowercase())
                        .or_else(|| meta_rec.map(|r| r.display_name.to_ascii_lowercase()))
                        .or_else(|| curated.map(|c| c.display_name.to_ascii_lowercase()))
                        .unwrap_or_else(|| canonical_id.to_ascii_lowercase()),
                    provider_order: 3,
                });
            }
        }
    }

    // 5. Ollama Cloud
    if want(TelemetryProvider::Ollama)
        && (data.active.ollama_authenticated
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let ollama_exhausted = data.provider_exhausted[TelemetryProvider::Ollama.index()];
        let mut model_ids: Vec<String> = Vec::new();
        for raw in &data.active.ollama_enabled_models {
            let norm = normalize_ollama_config_model_id(raw).into_owned();
            if !norm.is_empty() && !model_ids.iter().any(|m| m == &norm) {
                model_ids.push(norm);
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_OLLAMA_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }

        for model_id in model_ids {
            let enabled = data.active.ollama_authenticated
                && data
                    .active
                    .ollama_enabled_models
                    .iter()
                    .any(|raw| normalize_ollama_config_model_id(raw) == model_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_ollama_model(&model_id);
            let ctx_k =
                curated.map_or(FALLBACK_OLLAMA_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let supports_vision = curated.is_some_and(|m| m.supports_vision);
            let (efforts, default_eff): (Vec<Option<&'static str>>, Option<&'static str>) =
                match curated.map(|m| m.thinking) {
                    Some(OllamaThinkingSupport::Levels {
                        values, default, ..
                    }) => (values.iter().copied().map(Some).collect(), Some(default)),
                    Some(OllamaThinkingSupport::Bool { default }) => (
                        vec![Some("off"), Some("on")],
                        Some(if default { "on" } else { "off" }),
                    ),
                    Some(OllamaThinkingSupport::None) | None => (vec![None], None),
                };

            for eff_opt in efforts {
                let effort_enum = eff_opt.and_then(RoutingEffort::parse_wire);
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::Ollama,
                        upstream_model: model_id.clone(),
                    },
                    effort_enum,
                );
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        true,
                        false,
                        false,
                        ollama_exhausted,
                        ls_entry,
                    );
                let mut caps = vec!["tools".to_string()];
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if eff_opt != Some("off")
                    && curated.is_some_and(|m| m.thinking != OllamaThinkingSupport::None)
                {
                    caps.push("think".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    true,
                    false,
                    false,
                    ollama_exhausted,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "ollama".to_string(),
                        id: model_id.clone(),
                        effort: eff_opt.map(str::to_string),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: "subscription".to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled: effective_enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: ollama_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 4,
                });
            }
        }
    }

    // 6. Ollama Local
    if want(TelemetryProvider::OllamaLocal) && data.active.ollama_local_enabled {
        let mut model_ids: Vec<String> = Vec::new();
        for raw in &data.active.ollama_local_enabled_models {
            let trimmed = raw.trim();
            if validate_ollama_local_model_id(trimmed).is_ok()
                && !model_ids.iter().any(|m| m == trimmed)
            {
                model_ids.push(trimmed.to_string());
            }
        }
        if include_disabled_catalog {
            for m in &data.local_ollama_models {
                if !model_ids.iter().any(|id| id == &m.id) {
                    model_ids.push(m.id.clone());
                }
            }
        }

        for model_id in model_ids {
            let enabled = data
                .active
                .ollama_local_enabled_models
                .iter()
                .any(|raw| raw.trim() == model_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let meta = data.local_ollama_by_id.get(&model_id);
            let ctx_k = data
                .active
                .ollama_local_num_ctx
                .or_else(|| meta.and_then(|m| m.context_window))
                .unwrap_or(FALLBACK_OLLAMA_CONTEXT_WINDOW)
                / 1_000;
            let supports_tools = meta.is_some_and(|m| m.supports_tools);
            let supports_vision = meta.is_some_and(|m| m.supports_vision);
            let thinking = meta.map_or(OllamaThinkingSupport::None, |m| m.thinking_support());
            let (efforts, default_eff): (Vec<Option<String>>, Option<String>) = match thinking {
                OllamaThinkingSupport::Levels {
                    values, default, ..
                } => (
                    values.iter().map(|s| Some((*s).to_string())).collect(),
                    Some(default.to_string()),
                ),
                OllamaThinkingSupport::Bool { default } => (
                    vec![Some("off".to_string()), Some("on".to_string())],
                    Some(if default { "on" } else { "off" }.to_string()),
                ),
                OllamaThinkingSupport::None => (vec![None], None),
            };

            for eff_opt in efforts {
                let effort_enum = eff_opt.as_deref().and_then(RoutingEffort::parse_wire);
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::OllamaLocal,
                        upstream_model: model_id.clone(),
                    },
                    effort_enum,
                );
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        supports_tools,
                        false,
                        false,
                        false,
                        ls_entry,
                    );
                let mut caps = vec!["free".to_string(), "zdr".to_string()];
                if supports_tools {
                    caps.push("tools".to_string());
                }
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if eff_opt.as_deref() != Some("off") && thinking != OllamaThinkingSupport::None {
                    caps.push("think".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    supports_tools,
                    false,
                    false,
                    false,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "ollama-local".to_string(),
                        id: model_id.clone(),
                        effort: eff_opt.clone(),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: "free_local".to_string(),
                        usd_per_1m: Some([0.0, 0.0]),
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| "strict".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled: effective_enabled,
                    supports_tools,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: false,
                    zdr_status: "strict".to_string(),
                    display_name_lower: meta
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 5,
                });
            }
        }
    }

    // 7. Gemini AI Studio BYOM
    if want(TelemetryProvider::Gemini)
        && (data.active.has_configured_api_key
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let mut model_ids: Vec<String> = Vec::new();
        for raw in &data.active.enabled_models {
            let trimmed = raw.trim().strip_prefix("models/").unwrap_or(raw.trim());
            if is_supported_gemini_model(trimmed) && !model_ids.iter().any(|m| m == trimmed) {
                model_ids.push(trimmed.to_string());
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_GEMINI_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }

        for model_id in model_ids {
            let enabled = data.active.has_configured_api_key
                && data.active.enabled_models.iter().any(|raw| {
                    raw.trim().strip_prefix("models/").unwrap_or(raw.trim()) == model_id
                });
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = CURATED_GEMINI_MODELS.iter().find(|m| m.id == model_id);
            let ctx_k = curated.map_or(DEFAULT_GEMINI_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let cost_tier = match model_id.as_str() {
                "gemini-3.8-flash" | "gemini-4-argon" => "payg_low",
                "gemini-4-carbon" => "payg_frontier",
                _ => "payg_mid",
            };
            let efforts: &[&str] = match model_id.as_str() {
                "gemini-helium" | "gemini-4-hydrogen" | "gemini-4-neon" => {
                    &["low", "medium", "high", "xhigh"]
                }
                _ => &["low", "medium", "high"],
            };
            let default_eff = "high";

            for &eff in efforts {
                let effort_enum = RoutingEffort::parse_wire(eff);
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::Gemini,
                        upstream_model: model_id.clone(),
                    },
                    effort_enum,
                );
                let ls_entry = lookup_ls_entry(data, ls_hydrated, &slug);
                let ls_disabled = ls_entry.is_some_and(|e| e.disabled || !e.in_client_configs);
                let effective_enabled = enabled && !ls_disabled;
                let (invoke_subagent_model, create_conversation_model_id, callable) =
                    resolve_callable(
                        ls_hydrated,
                        effective_enabled,
                        true,
                        false,
                        false,
                        false,
                        ls_entry,
                    );
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    ls_hydrated,
                    effective_enabled,
                    true,
                    false,
                    false,
                    false,
                );

                out.push(CandidateVariant {
                    variant: McpModelVariant {
                        provider: "gemini".to_string(),
                        id: model_id.clone(),
                        effort: Some(eff.to_string()),
                        invoke_subagent_model,
                        create_conversation_model_id,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: callable,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps: vec![
                            "tools".to_string(),
                            "vision".to_string(),
                            "think".to_string(),
                        ],
                        enabled: include_find_fields.then_some(effective_enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff == default_eff,
                    enabled: effective_enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: false,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 6,
                });
            }
        }
    }

    out
}

fn lookup_ls_entry<'a>(
    data: &'a CollectedBridgeData,
    ls_hydrated: bool,
    slug: &str,
) -> Option<&'a SidecarRoModelEntry> {
    if !ls_hydrated {
        return None;
    }
    let url = format!("gemini-api://{slug}");
    data.ls_by_url.get(&url)
}

fn resolve_callable(
    ls_hydrated: bool,
    enabled: bool,
    supports_tools: bool,
    training_opt_in: bool,
    zdr_blocked: bool,
    quota_exhausted: bool,
    ls_entry: Option<&SidecarRoModelEntry>,
) -> (Option<String>, Option<String>, bool) {
    if !ls_hydrated
        || !enabled
        || !supports_tools
        || training_opt_in
        || zdr_blocked
        || quota_exhausted
    {
        return (None, None, false);
    }
    match ls_entry {
        Some(entry) if entry.in_client_configs && !entry.disabled => {
            (Some(entry.label.clone()), entry.model_id.clone(), true)
        }
        _ => (None, None, false),
    }
}

fn compute_unavailable_reason(
    include_find_fields: bool,
    ls_hydrated: bool,
    enabled: bool,
    supports_tools: bool,
    training_opt_in: bool,
    zdr_blocked: bool,
    quota_exhausted: bool,
) -> Option<String> {
    if !include_find_fields {
        return None;
    }
    if zdr_blocked {
        Some("zdr_blocked".to_string())
    } else if training_opt_in {
        Some("training_opt_in".to_string())
    } else if !supports_tools {
        Some("no_tools".to_string())
    } else if !enabled {
        Some("disabled_in_settings".to_string())
    } else if quota_exhausted {
        Some("quota_exhausted".to_string())
    } else if !ls_hydrated {
        Some("ls_unhydrated".to_string())
    } else {
        None
    }
}
