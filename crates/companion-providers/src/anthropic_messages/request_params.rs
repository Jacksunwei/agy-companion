use std::collections::HashSet;

use companion_core::{OpenCodeGoEffort, RoutingEffort};
use serde_json::{Map, Value, json};

use super::dialect::AnthropicModelCapabilities;
use super::request::{block_type_str, is_thinking_block, is_valid_anthropic_identifier};
use crate::ProviderError;
use crate::translate_common::normalize_gemini_schema;

const MAX_STOP_SEQUENCES: usize = 16;
const MAX_STOP_SEQUENCE_BYTES: usize = 256;
const DEFAULT_MAX_TOKENS_UNSPECIFIED: u64 = 32_768;
const MIN_THINKING_BUDGET_TOKENS: u64 = 1024;
const DEFAULT_DYNAMIC_BUDGET_TOKENS: u64 = 8192;
const DEFAULT_BUDGET_HEADROOM_TOKENS: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThinkingIntent {
    Absent,
    Disabled,
    Effort(OpenCodeGoEffort),
    Budget(u64),
    Dynamic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ThinkingState {
    Omit,
    Disabled,
    Adaptive {
        effort: Option<&'static str>,
        display_summarized: bool,
    },
    Enabled {
        budget_tokens: u64,
    },
}

fn parse_effort_token(token: &str) -> Option<OpenCodeGoEffort> {
    match token {
        "none" | "off" => Some(OpenCodeGoEffort::Off),
        "minimal" => Some(OpenCodeGoEffort::Minimal),
        "low" => Some(OpenCodeGoEffort::Low),
        "medium" => Some(OpenCodeGoEffort::Medium),
        "high" => Some(OpenCodeGoEffort::High),
        "xhigh" => Some(OpenCodeGoEffort::XHigh),
        "max" => Some(OpenCodeGoEffort::Max),
        _ => None,
    }
}

fn effort_to_budget_tokens(effort: OpenCodeGoEffort) -> u64 {
    match effort {
        OpenCodeGoEffort::Off => 0,
        OpenCodeGoEffort::Minimal | OpenCodeGoEffort::Low => 2_048,
        OpenCodeGoEffort::Medium => 8_192,
        OpenCodeGoEffort::High => 16_384,
        OpenCodeGoEffort::XHigh => 32_768,
        OpenCodeGoEffort::Max => 65_536,
    }
}

fn budget_to_effort(budget: u64) -> OpenCodeGoEffort {
    if budget <= 2_048 {
        OpenCodeGoEffort::Low
    } else if budget <= 8_192 {
        OpenCodeGoEffort::Medium
    } else if budget <= 16_384 {
        OpenCodeGoEffort::High
    } else if budget <= 32_768 {
        OpenCodeGoEffort::XHigh
    } else {
        OpenCodeGoEffort::Max
    }
}

fn clamp_non_none_effort_token(
    supported: &[&'static str],
    requested: OpenCodeGoEffort,
) -> Option<&'static str> {
    let mut ranked: Vec<(OpenCodeGoEffort, &'static str)> = supported
        .iter()
        .filter_map(|raw| parse_effort_token(raw).map(|e| (e, *raw)))
        .filter(|(e, _)| *e != OpenCodeGoEffort::Off)
        .collect();
    if ranked.is_empty() {
        return None;
    }
    ranked.sort_by_key(|(e, _)| *e);
    ranked
        .iter()
        .rev()
        .find(|(e, _)| *e <= requested)
        .or_else(|| ranked.first())
        .map(|(_, raw)| *raw)
}

pub(super) fn parse_thinking_intent(
    effort_override: Option<RoutingEffort>,
    gen_cfg: Option<&Map<String, Value>>,
) -> ThinkingIntent {
    match effort_override {
        Some(RoutingEffort::Off) => return ThinkingIntent::Disabled,
        Some(RoutingEffort::On) | None => {}
        Some(RoutingEffort::Minimal) => return ThinkingIntent::Effort(OpenCodeGoEffort::Minimal),
        Some(RoutingEffort::Low) => return ThinkingIntent::Effort(OpenCodeGoEffort::Low),
        Some(RoutingEffort::Medium) => return ThinkingIntent::Effort(OpenCodeGoEffort::Medium),
        Some(RoutingEffort::High) => return ThinkingIntent::Effort(OpenCodeGoEffort::High),
        Some(RoutingEffort::XHigh) => return ThinkingIntent::Effort(OpenCodeGoEffort::XHigh),
        Some(RoutingEffort::Max) => return ThinkingIntent::Effort(OpenCodeGoEffort::Max),
    }

    let Some(thinking_cfg) = gen_cfg.and_then(|cfg| {
        cfg.get("thinkingConfig")
            .or_else(|| cfg.get("thinking_config"))
            .and_then(Value::as_object)
    }) else {
        return ThinkingIntent::Absent;
    };

    let include_thoughts = thinking_cfg
        .get("includeThoughts")
        .or_else(|| thinking_cfg.get("include_thoughts"))
        .and_then(Value::as_bool);

    if let Some(level) = thinking_cfg
        .get("thinkingLevel")
        .or_else(|| thinking_cfg.get("thinking_level"))
    {
        match level {
            Value::String(s) => {
                let upper = s.trim().to_ascii_uppercase();
                let bare = upper.strip_prefix("THINKING_LEVEL_").unwrap_or(&upper);
                match bare {
                    "NONE" | "OFF" => return ThinkingIntent::Disabled,
                    "MINIMAL" => return ThinkingIntent::Effort(OpenCodeGoEffort::Minimal),
                    "LOW" => return ThinkingIntent::Effort(OpenCodeGoEffort::Low),
                    "MEDIUM" => return ThinkingIntent::Effort(OpenCodeGoEffort::Medium),
                    "HIGH" => return ThinkingIntent::Effort(OpenCodeGoEffort::High),
                    "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" => {
                        return ThinkingIntent::Effort(OpenCodeGoEffort::XHigh);
                    }
                    "MAX" => return ThinkingIntent::Effort(OpenCodeGoEffort::Max),
                    _ => {}
                }
            }
            Value::Number(n) => match n.as_i64() {
                Some(1 | 4) => return ThinkingIntent::Effort(OpenCodeGoEffort::Low),
                Some(2) => return ThinkingIntent::Effort(OpenCodeGoEffort::Medium),
                Some(3) => return ThinkingIntent::Effort(OpenCodeGoEffort::High),
                Some(5 | 7 | 100) => return ThinkingIntent::Effort(OpenCodeGoEffort::XHigh),
                Some(6 | 200) => return ThinkingIntent::Effort(OpenCodeGoEffort::Max),
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(budget) = thinking_cfg
        .get("thinkingBudget")
        .or_else(|| thinking_cfg.get("thinking_budget"))
        .and_then(Value::as_i64)
    {
        if budget == 0 {
            if include_thoughts == Some(true) {
                return ThinkingIntent::Dynamic;
            }
            return ThinkingIntent::Disabled;
        }
        if budget > 0 {
            return ThinkingIntent::Budget(u64::try_from(budget).unwrap_or(0));
        }
        return ThinkingIntent::Dynamic;
    }

    if include_thoughts == Some(true) {
        return ThinkingIntent::Dynamic;
    }

    ThinkingIntent::Absent
}

pub(super) fn resolve_thinking_state(
    caps: &AnthropicModelCapabilities,
    intent: ThinkingIntent,
) -> ThinkingState {
    if !caps.reasoning_supported {
        return ThinkingState::Omit;
    }

    // Profile 1: Adaptive / Effort-only (!efforts.is_empty() && !reasoning_budget_supported)
    if !caps.efforts.is_empty() && !caps.reasoning_budget_supported {
        return match intent {
            ThinkingIntent::Absent => ThinkingState::Omit,
            ThinkingIntent::Disabled => {
                if caps.reasoning_toggle {
                    ThinkingState::Disabled
                } else {
                    ThinkingState::Omit
                }
            }
            ThinkingIntent::Effort(effort) => {
                match clamp_non_none_effort_token(&caps.efforts, effort) {
                    Some(clamped) => ThinkingState::Adaptive {
                        effort: Some(clamped),
                        display_summarized: caps.adaptive_summarized_display,
                    },
                    None => ThinkingState::Omit,
                }
            }
            ThinkingIntent::Budget(budget) => {
                let mapped = budget_to_effort(budget);
                match clamp_non_none_effort_token(&caps.efforts, mapped) {
                    Some(clamped) => ThinkingState::Adaptive {
                        effort: Some(clamped),
                        display_summarized: caps.adaptive_summarized_display,
                    },
                    None => ThinkingState::Omit,
                }
            }
            ThinkingIntent::Dynamic => ThinkingState::Adaptive {
                effort: None,
                display_summarized: caps.adaptive_summarized_display,
            },
        };
    }

    // Profile 2: Budget-supported (reasoning_budget_supported == true)
    if caps.reasoning_budget_supported {
        return match intent {
            ThinkingIntent::Absent => ThinkingState::Omit,
            ThinkingIntent::Disabled => {
                if caps.reasoning_toggle {
                    ThinkingState::Disabled
                } else {
                    ThinkingState::Omit
                }
            }
            ThinkingIntent::Effort(effort) => {
                let effective = if !caps.efforts.is_empty() {
                    clamp_non_none_effort_token(&caps.efforts, effort)
                        .and_then(parse_effort_token)
                        .unwrap_or(effort)
                } else {
                    effort
                };
                ThinkingState::Enabled {
                    budget_tokens: effort_to_budget_tokens(effective),
                }
            }
            ThinkingIntent::Budget(budget) => ThinkingState::Enabled {
                budget_tokens: budget,
            },
            ThinkingIntent::Dynamic => ThinkingState::Enabled {
                budget_tokens: DEFAULT_DYNAMIC_BUDGET_TOKENS,
            },
        };
    }

    // Profile 3: Toggle-only (reasoning_supported && reasoning_toggle && efforts.is_empty() && !budget)
    if caps.reasoning_toggle {
        return match intent {
            ThinkingIntent::Disabled => ThinkingState::Disabled,
            ThinkingIntent::Absent
            | ThinkingIntent::Effort(_)
            | ThinkingIntent::Budget(_)
            | ThinkingIntent::Dynamic => ThinkingState::Omit,
        };
    }

    ThinkingState::Omit
}

pub(super) fn translate_tools(
    root: &Map<String, Value>,
    allowed_names: Option<&HashSet<String>>,
) -> Result<Vec<Value>, ProviderError> {
    let Some(tools_val) = root.get("tools") else {
        return Ok(Vec::new());
    };
    let tools_arr = tools_val
        .as_array()
        .ok_or_else(|| ProviderError::InvalidRequest("'tools' must be a JSON array".to_string()))?;

    let mut out = Vec::new();
    for tool in tools_arr {
        let Some(tool_obj) = tool.as_object() else {
            continue;
        };
        let Some(decls) = tool_obj
            .get("functionDeclarations")
            .or_else(|| tool_obj.get("function_declarations"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for decl in decls {
            let Some(decl_obj) = decl.as_object() else {
                continue;
            };
            let Some(name) = decl_obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(ProviderError::InvalidRequest(
                    "functionDeclaration is missing a non-empty name".to_string(),
                ));
            };
            if !is_valid_anthropic_identifier(name) {
                return Err(ProviderError::InvalidRequest(
                    "functionDeclaration name must match ^[a-zA-Z0-9_-]{1,64}$".to_string(),
                ));
            }
            if let Some(allowed) = allowed_names
                && !allowed.contains(name)
            {
                continue;
            }

            let mut schema = decl_obj
                .get("parameters")
                .or_else(|| decl_obj.get("parametersJsonSchema"))
                .or_else(|| decl_obj.get("parameters_json_schema"))
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            normalize_gemini_schema(&mut schema);
            if !schema.is_object() {
                schema = json!({ "type": "object", "properties": {} });
            }
            if let Some(obj) = schema.as_object_mut() {
                obj.insert("type".to_string(), Value::String("object".to_string()));
                if let Some(props) = obj.get("properties")
                    && !props.is_object()
                {
                    obj.insert("properties".to_string(), Value::Object(Map::new()));
                }
            }

            let mut tool_out = Map::new();
            tool_out.insert("name".to_string(), Value::String(name.to_string()));
            if let Some(desc) = decl_obj.get("description").and_then(Value::as_str) {
                tool_out.insert("description".to_string(), Value::String(desc.to_string()));
            }
            tool_out.insert("input_schema".to_string(), schema);
            out.push(Value::Object(tool_out));
        }
    }

    Ok(out)
}

pub(super) fn resolve_initial_tool_choice(
    mode: Option<&'static str>,
    allowed_names: Option<&HashSet<String>>,
    emitted_names: &[String],
) -> Option<Value> {
    match mode? {
        "auto" => Some(json!({ "type": "auto" })),
        "none" => Some(json!({ "type": "none" })),
        "required" => {
            if let Some(allowed) = allowed_names
                && allowed.len() == 1
                && let Some(only) = allowed.iter().next()
                && emitted_names.iter().any(|n| n == only)
            {
                return Some(json!({ "type": "tool", "name": only }));
            }
            Some(json!({ "type": "any" }))
        }
        _ => None,
    }
}

fn has_anthropic_tool_history(body: &Map<String, Value>) -> bool {
    body.get("messages")
        .and_then(Value::as_array)
        .is_some_and(|msgs| {
            msgs.iter().any(|msg| {
                msg.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks.iter().any(|b| {
                            matches!(
                                b.get("type").and_then(Value::as_str),
                                Some("tool_use" | "tool_result")
                            )
                        })
                    })
            })
        })
}

/// Clamps an Anthropic object-based `tool_choice` (`{type: auto|any|none|tool}`) against the
/// model's supported `capabilities.tools.choice` tokens (`"required"` aliases `"any"`).
pub fn clamp_anthropic_tool_choice(
    body: &mut Map<String, Value>,
    supported_choices: Option<&[&str]>,
) {
    let tools_empty = body
        .get("tools")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if tools_empty {
        body.remove("tools");
        body.remove("tool_choice");
        return;
    }

    let Some(supported) = supported_choices else {
        return;
    };
    let Some(choice_type) = body
        .get("tool_choice")
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };

    let has = |token: &str| supported.contains(&token);
    let has_any = || has("any") || has("required");

    match choice_type.as_str() {
        "tool" => {
            if has("tool") {
                return;
            }
            if has_any() {
                body.insert("tool_choice".to_string(), json!({ "type": "any" }));
            } else if has("auto") {
                body.insert("tool_choice".to_string(), json!({ "type": "auto" }));
            } else {
                body.remove("tool_choice");
            }
        }
        "any" => {
            if has_any() {
                return;
            }
            if has("auto") {
                body.insert("tool_choice".to_string(), json!({ "type": "auto" }));
            } else {
                body.remove("tool_choice");
            }
        }
        "none" => {
            if has("none") {
                return;
            }
            if !has_anthropic_tool_history(body) {
                body.remove("tools");
                body.remove("tool_choice");
            } else if has("auto") {
                body.insert("tool_choice".to_string(), json!({ "type": "auto" }));
            } else {
                body.remove("tool_choice");
            }
        }
        "auto" if !has("auto") => {
            body.remove("tool_choice");
        }
        _ => {}
    }
}

fn disable_thinking_state(caps: &AnthropicModelCapabilities, state: &mut ThinkingState) {
    *state = if caps.reasoning_toggle {
        ThinkingState::Disabled
    } else {
        ThinkingState::Omit
    };
}

pub(super) fn apply_thinking_tool_choice_guard(
    caps: &AnthropicModelCapabilities,
    state: &mut ThinkingState,
    out: &mut Map<String, Value>,
) {
    let Some(choice_type) = out
        .get("tool_choice")
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
    else {
        return;
    };

    let conflict = match state {
        ThinkingState::Enabled { .. } => matches!(choice_type, "any" | "tool"),
        ThinkingState::Adaptive { .. } => choice_type == "tool",
        ThinkingState::Omit | ThinkingState::Disabled => false,
    };
    if !conflict {
        return;
    }

    if caps.reasoning_toggle {
        disable_thinking_state(caps, state);
    } else {
        let auto_allowed = caps
            .tool_choices
            .as_ref()
            .is_none_or(|choices| choices.contains(&"auto"));
        if auto_allowed {
            out.insert("tool_choice".to_string(), json!({ "type": "auto" }));
        } else {
            out.remove("tool_choice");
        }
    }
}

pub(super) fn apply_trailing_tool_chain_guard(
    caps: &AnthropicModelCapabilities,
    state: &mut ThinkingState,
    out: &Map<String, Value>,
) {
    if !caps.strict_thinking_tool_chain
        || !matches!(
            state,
            ThinkingState::Adaptive { .. } | ThinkingState::Enabled { .. }
        )
    {
        return;
    }
    let Some(msgs) = out.get("messages").and_then(Value::as_array) else {
        return;
    };
    let Some(last) = msgs.last() else {
        return;
    };
    let is_user_with_tool_result = |m: &Value| {
        m.get("role").and_then(Value::as_str) == Some("user")
            && m.get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| blocks.iter().any(|b| block_type_str(b) == "tool_result"))
    };
    if !is_user_with_tool_result(last) {
        return;
    }

    // Walk backwards through the trailing tool chain until the last non-tool_result user turn.
    for msg in msgs.iter().rev() {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "user" {
            if is_user_with_tool_result(msg) {
                continue;
            }
            break;
        }
        if role == "assistant" {
            let starts_with_thinking = msg
                .get("content")
                .and_then(Value::as_array)
                .and_then(|blocks| blocks.first())
                .is_some_and(is_thinking_block);
            if !starts_with_thinking {
                disable_thinking_state(caps, state);
                return;
            }
        }
    }
}

pub(super) fn drop_unfit_enabled_thinking(
    caps: &AnthropicModelCapabilities,
    requested_max_tokens: Option<u64>,
    state: &mut ThinkingState,
) {
    if !matches!(state, ThinkingState::Enabled { .. }) {
        return;
    }
    let cap_max_out = caps.max_output_tokens.max(1);
    let effective_budget_max = caps
        .reasoning_budget_max
        .unwrap_or(cap_max_out)
        .min(cap_max_out);
    if effective_budget_max < MIN_THINKING_BUDGET_TOKENS {
        *state = ThinkingState::Omit;
        return;
    }
    let max_tokens = match requested_max_tokens {
        Some(requested) => requested.clamp(1, cap_max_out),
        None => cap_max_out,
    };
    let upper = effective_budget_max.min(max_tokens.saturating_sub(MIN_THINKING_BUDGET_TOKENS));
    if upper < MIN_THINKING_BUDGET_TOKENS {
        *state = ThinkingState::Omit;
    }
}

pub(super) fn apply_max_tokens_and_budget(
    caps: &AnthropicModelCapabilities,
    requested_max_tokens: Option<u64>,
    state: &mut ThinkingState,
) -> u64 {
    let cap_max_out = caps.max_output_tokens.max(1);
    let effective_budget_max = caps
        .reasoning_budget_max
        .unwrap_or(cap_max_out)
        .min(cap_max_out);

    match requested_max_tokens {
        Some(requested) => {
            let max_tokens = requested.clamp(1, cap_max_out);
            if let ThinkingState::Enabled { budget_tokens } = state {
                let upper =
                    effective_budget_max.min(max_tokens.saturating_sub(MIN_THINKING_BUDGET_TOKENS));
                if upper < MIN_THINKING_BUDGET_TOKENS {
                    *state = ThinkingState::Omit;
                } else {
                    *budget_tokens = (*budget_tokens).clamp(MIN_THINKING_BUDGET_TOKENS, upper);
                }
            }
            max_tokens
        }
        None => {
            let default_max = cap_max_out.clamp(1, DEFAULT_MAX_TOKENS_UNSPECIFIED);
            if let ThinkingState::Enabled { budget_tokens } = state {
                if effective_budget_max < MIN_THINKING_BUDGET_TOKENS {
                    *state = ThinkingState::Omit;
                    return default_max;
                }
                let target_budget =
                    (*budget_tokens).clamp(MIN_THINKING_BUDGET_TOKENS, effective_budget_max);
                let max_tokens = cap_max_out
                    .min(target_budget.saturating_add(DEFAULT_BUDGET_HEADROOM_TOKENS))
                    .max(default_max);
                let upper =
                    effective_budget_max.min(max_tokens.saturating_sub(MIN_THINKING_BUDGET_TOKENS));
                if upper < MIN_THINKING_BUDGET_TOKENS {
                    *state = ThinkingState::Omit;
                } else {
                    *budget_tokens = target_budget.clamp(MIN_THINKING_BUDGET_TOKENS, upper);
                }
                max_tokens
            } else {
                default_max
            }
        }
    }
}

pub(super) fn write_thinking_fields(state: &ThinkingState, out: &mut Map<String, Value>) {
    match state {
        ThinkingState::Omit => {}
        ThinkingState::Disabled => {
            out.insert("thinking".to_string(), json!({ "type": "disabled" }));
        }
        ThinkingState::Adaptive {
            effort,
            display_summarized,
        } => {
            let mut thinking = Map::new();
            thinking.insert("type".to_string(), Value::String("adaptive".to_string()));
            if *display_summarized {
                thinking.insert(
                    "display".to_string(),
                    Value::String("summarized".to_string()),
                );
            }
            out.insert("thinking".to_string(), Value::Object(thinking));

            if let Some(eff) = effort
                && *eff != "none"
            {
                out.insert("output_config".to_string(), json!({ "effort": eff }));
            }
        }
        ThinkingState::Enabled { budget_tokens } => {
            out.insert(
                "thinking".to_string(),
                json!({
                    "type": "enabled",
                    "budget_tokens": budget_tokens,
                }),
            );
        }
    }
}

pub(super) fn apply_sampling_params(
    caps: &AnthropicModelCapabilities,
    gen_cfg: Option<&Map<String, Value>>,
    state: &ThinkingState,
    out: &mut Map<String, Value>,
) {
    let Some(cfg) = gen_cfg else {
        return;
    };

    let thinking_active = matches!(
        state,
        ThinkingState::Adaptive { .. } | ThinkingState::Enabled { .. }
    );
    if !thinking_active {
        let mut temperature_set = false;
        if caps.supports_temperature
            && let Some(temp) = cfg.get("temperature").and_then(Value::as_f64)
            && temp.is_finite()
            && let Some(num) = serde_json::Number::from_f64(temp.clamp(0.0, 1.0))
        {
            out.insert("temperature".to_string(), Value::Number(num));
            temperature_set = true;
        }

        if caps.supports_top_p
            && !(caps.mutually_exclusive_temp_and_top_p && temperature_set)
            && let Some(top_p) = cfg
                .get("topP")
                .or_else(|| cfg.get("top_p"))
                .and_then(Value::as_f64)
            && top_p.is_finite()
            && let Some(num) = serde_json::Number::from_f64(top_p.clamp(0.0, 1.0))
        {
            out.insert("top_p".to_string(), Value::Number(num));
        }

        if caps.supports_top_k
            && let Some(top_k) = cfg
                .get("topK")
                .or_else(|| cfg.get("top_k"))
                .and_then(Value::as_u64)
            && top_k > 0
        {
            out.insert("top_k".to_string(), Value::from(top_k));
        }
    }

    if let Some(stops) = cfg
        .get("stopSequences")
        .or_else(|| cfg.get("stop_sequences"))
        .and_then(Value::as_array)
    {
        let valid_stops: Vec<Value> = stops
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= MAX_STOP_SEQUENCE_BYTES)
            .take(MAX_STOP_SEQUENCES)
            .map(|s| Value::String(s.to_string()))
            .collect();
        if !valid_stops.is_empty() {
            out.insert("stop_sequences".to_string(), Value::Array(valid_stops));
        }
    }
}

pub(super) fn apply_system_and_cache_control(
    caps: &AnthropicModelCapabilities,
    system_text: Option<&str>,
    out: &mut Map<String, Value>,
) {
    if !caps.supports_explicit_cache {
        if let Some(sys) = system_text {
            out.insert("system".to_string(), Value::String(sys.to_string()));
        }
        return;
    }

    let ephemeral = json!({ "type": "ephemeral" });

    // 1. Last tool in tools[]
    if let Some(Value::Array(tools)) = out.get_mut("tools")
        && let Some(Value::Object(last_tool)) = tools.last_mut()
    {
        last_tool.insert("cache_control".to_string(), ephemeral.clone());
    }

    // 2. System prompt text block
    if let Some(sys) = system_text {
        out.insert(
            "system".to_string(),
            json!([{
                "type": "text",
                "text": sys,
                "cache_control": ephemeral.clone(),
            }]),
        );
    }

    // 3. Last eligible non-thinking block in messages[]
    if let Some(Value::Array(messages)) = out.get_mut("messages") {
        'outer: for msg in messages.iter_mut().rev() {
            let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            for block in blocks.iter_mut().rev() {
                let Some(block_obj) = block.as_object_mut() else {
                    continue;
                };
                let is_cacheable = matches!(
                    block_obj.get("type").and_then(Value::as_str),
                    Some("text" | "tool_result" | "tool_use" | "image" | "document")
                );
                if is_cacheable {
                    block_obj.insert("cache_control".to_string(), ephemeral);
                    break 'outer;
                }
            }
        }
    }
}
