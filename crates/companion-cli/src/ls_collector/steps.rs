use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, SecondsFormat, Utc};
use companion_core::{
    MAX_RECENT_CALLS, MAX_SESSION_MODELS, ModelSessionStats, RecentCallSnapshot, StatsSnapshot,
    SubagentModelStats, TelemetrySource, UsageEvent, UsageStatsSnapshot, canonicalize_project_path,
    fallback_agy_worktree_project_name, format_agy_project_key, is_agy_worktree_path,
    normalize_placeholder_enum_key, normalize_utc_timestamp, sanitize_conversation_id,
    sanitize_project_path, sanitize_response_id,
};
use companion_providers::{LsModelUsage, LsStepMetadata, LsTrajectoryStep, LsTrajectorySummary};

use super::catalog::{ModelCatalog, is_unresolved_placeholder_id, resolve_attribution};

const MAX_TRACKED_VARIANTS: usize = 128;
const MAX_CACHED_CALLS_PER_CASCADE: usize = 64;

pub(super) const STEP_TYPE_PLANNER_RESPONSE: &str = "CORTEX_STEP_TYPE_PLANNER_RESPONSE";
pub(super) const STEP_TYPE_CHECKPOINT: &str = "CORTEX_STEP_TYPE_CHECKPOINT";
const TRAJECTORY_TYPE_SIDE_QUESTION: &str = "CORTEX_TRAJECTORY_TYPE_SIDE_QUESTION";

pub fn is_side_question_summary(summary: &LsTrajectorySummary) -> bool {
    matches!(
        summary.trajectory_type.as_deref(),
        Some(TRAJECTORY_TYPE_SIDE_QUESTION)
    )
}

fn is_planner_response_step(step: &LsTrajectoryStep) -> bool {
    matches!(step.step_type.as_deref(), Some(STEP_TYPE_PLANNER_RESPONSE))
}

fn is_checkpoint_step(step: &LsTrajectoryStep) -> bool {
    matches!(step.step_type.as_deref(), Some(STEP_TYPE_CHECKPOINT))
}

fn is_terminal_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some(
            "CORTEX_STEP_STATUS_DONE"
                | "3"
                | "CORTEX_STEP_STATUS_ERROR"
                | "4"
                | "CORTEX_STEP_STATUS_CANCELED"
                | "5"
                | "CORTEX_STEP_STATUS_CANCELLED"
                | "CORTEX_STEP_STATUS_INVALID"
                | "CORTEX_STEP_STATUS_SKIPPED"
                | "CORTEX_STEP_STATUS_CLEARED"
        )
    )
}

fn is_done_status(status: Option<&str>) -> bool {
    matches!(status, Some("CORTEX_STEP_STATUS_DONE" | "3"))
}

/// Returns `false` for any in-flight/non-terminal step so `step_offset` never advances past it.
pub fn is_step_terminal(step: &LsTrajectoryStep) -> bool {
    if !is_terminal_status(step.status.as_deref()) {
        return false;
    }
    if is_planner_response_step(step) && is_done_status(step.status.as_deref()) {
        let Some(meta) = step.metadata.as_ref() else {
            return false;
        };
        if meta.completed_at.is_none()
            && meta.finished_generating_at.is_none()
            && meta.model_usage.is_none()
            && meta.retry_infos.is_empty()
        {
            return false;
        }
    }
    true
}

fn has_nonzero_tokens(usage: &LsModelUsage) -> bool {
    usage.input_tokens > 0
        || usage.cache_read_tokens > 0
        || usage.cache_write_tokens > 0
        || usage.output_tokens > 0
        || usage.response_output_tokens > 0
        || usage.thinking_output_tokens > 0
}

pub(super) fn parse_rfc3339_utc(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedCall {
    pub event: UsageEvent,
    pub timestamp_ms: u64,
    pub variant_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizedStepEntry {
    Checkpoint {
        step_index: u32,
        calls: Vec<NormalizedCall>,
    },
    Planner {
        step_index: u32,
        calls: Vec<NormalizedCall>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedStepsBatch {
    pub new_step_offset: u32,
    pub hit_non_terminal: bool,
    pub entries: Vec<NormalizedStepEntry>,
    pub unknown_model_enum: Option<String>,
    pub unknown_model_enums: Vec<String>,
}

/// Extracts the primary canonicalized project path from an `LsTrajectorySummary`'s
/// `workspaces`: prefers `workspace_folder_absolute_uri`, falling back to
/// `git_root_absolute_uri`.
pub(crate) fn resolve_project_from_summary(summary: &LsTrajectorySummary) -> Option<String> {
    summary
        .workspaces
        .iter()
        .find_map(|ws| {
            ws.workspace_folder_absolute_uri
                .as_deref()
                .and_then(canonicalize_project_path)
        })
        .or_else(|| {
            summary.workspaces.iter().find_map(|ws| {
                ws.git_root_absolute_uri
                    .as_deref()
                    .and_then(canonicalize_project_path)
            })
        })
}

pub(super) fn extract_computed_name(summary: &LsTrajectorySummary) -> Option<String> {
    summary.workspaces.iter().find_map(|ws| {
        let raw = ws.repository.as_ref()?.computed_name.as_deref()?;
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    })
}

fn computed_name_repo_basename(computed_name: &str) -> Option<String> {
    let trimmed = computed_name.trim().trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
    if base.is_empty() {
        None
    } else {
        sanitize_project_path(base)
    }
}

/// Resolves the canonical project path for `cascade_id`:
/// 1. If the cascade's own workspace resolves to a non-worktree canonical path, use it.
/// 2. Otherwise (missing workspace or deleted Antigravity worktree):
///    a. Inherit from `root_conversation_id` / `parent_conversation_id` if that ancestor
///    resolves to a non-worktree canonical path.
///    b. Else match `repository.computedName` against `repo_roots_by_computed_name`.
///    c. Else fall back to non-UUID `<seg1>` from the worktree path or `computedName` repo
///    basename rather than emitting raw branch/UUID worktree paths.
pub(crate) fn resolve_project_for_cascade(
    cascade_id: &str,
    summaries: &HashMap<String, LsTrajectorySummary>,
    repo_roots_by_computed_name: &HashMap<String, String>,
) -> Option<String> {
    let summary = summaries.get(cascade_id)?;

    // 1. Authoritative Antigravity project_id on this trajectory.
    if let Some(agy_key) = summary
        .trajectory_metadata
        .as_ref()
        .and_then(|meta| meta.project_id.as_deref())
        .and_then(format_agy_project_key)
    {
        return Some(agy_key);
    }

    // 2. Inherit authoritative Antigravity project_id from root/parent ancestor summary.
    if let Some(meta) = summary.trajectory_metadata.as_ref() {
        let ancestor_ids = [
            meta.root_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id),
            meta.parent_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id),
        ];
        for ancestor_id in ancestor_ids.into_iter().flatten() {
            if ancestor_id == cascade_id {
                continue;
            }
            if let Some(agy_key) = summaries
                .get(&ancestor_id)
                .and_then(|ancestor| ancestor.trajectory_metadata.as_ref())
                .and_then(|ancestor_meta| ancestor_meta.project_id.as_deref())
                .and_then(format_agy_project_key)
            {
                return Some(agy_key);
            }
        }
    }

    // 3. Fallback: git-repo-root canonicalization / computedName for older LS or missing projectId.
    let own = resolve_project_from_summary(summary);
    if let Some(ref own_path) = own
        && !is_agy_worktree_path(own_path)
    {
        return Some(own_path.clone());
    }

    let mut ancestor_computed_name: Option<String> = None;
    if let Some(meta) = summary.trajectory_metadata.as_ref() {
        let ancestor_ids = [
            meta.root_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id),
            meta.parent_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id),
        ];
        for ancestor_id in ancestor_ids.into_iter().flatten() {
            if ancestor_id == cascade_id {
                continue;
            }
            if let Some(ancestor) = summaries.get(&ancestor_id) {
                if let Some(ancestor_proj) = resolve_project_from_summary(ancestor)
                    && !is_agy_worktree_path(&ancestor_proj)
                {
                    return Some(ancestor_proj);
                }
                if ancestor_computed_name.is_none() {
                    ancestor_computed_name = extract_computed_name(ancestor);
                }
            }
        }
    }

    let computed_name = extract_computed_name(summary).or(ancestor_computed_name);
    if let Some(ref cn) = computed_name
        && let Some(canonical_root) = repo_roots_by_computed_name.get(cn)
    {
        return Some(canonical_root.clone());
    }

    if let Some(ref own_path) = own
        && let Some(fallback_name) = fallback_agy_worktree_project_name(own_path)
    {
        return Some(fallback_name);
    }
    if let Some(ref cn) = computed_name
        && let Some(repo_name) = computed_name_repo_basename(cn)
    {
        return Some(repo_name);
    }

    None
}

/// Upper bound on the number of `parent` links walked while resolving a session root. A chain
/// this deep is indistinguishable from a malformed one, and the walk must stay cheap.
const MAX_ROOT_WALK_DEPTH: usize = 256;

/// Resolves the true root conversation of `cascade_id` from the in-memory summaries map.
///
/// Precedence, and nothing else:
/// 1. `trajectory_metadata.root_conversation_id` — authoritative when the LS states it.
/// 2. `cid` itself, when the summary states no parent: that is exactly how the read model
///    derives a root (`resolve_root_conversation_id` starts at the conversation and returns it
///    when there is no parent), so writing NULL here would make the column disagree with the
///    only reader for the one case where the reader is self-consistent.
/// 3. the root of `parent_conversation_id`, walked upward until an ancestor states a root or
///    has no parent of its own (that ancestor is the top of the chain, hence the root).
/// 4. `None` — the root is unknown.
///
/// `None` is deliberately distinguishable from a wrong answer: a conversation whose parent has
/// not been ingested yet is *unknown*, never its own parent. Recording `parent` as the root
/// cannot be corrected later because a wrong root looks exactly like a correct depth-1 root.
pub(super) fn resolve_root_conversation(
    cascade_id: &str,
    summaries: &HashMap<String, LsTrajectorySummary>,
) -> Option<String> {
    let cid = sanitize_conversation_id(cascade_id)?;
    let meta = summaries
        .get(&cid)
        .and_then(|summary| summary.trajectory_metadata.as_ref())?;
    if let Some(root) = meta
        .root_conversation_id
        .as_deref()
        .and_then(sanitize_conversation_id)
    {
        return Some(root);
    }

    let mut current = match meta
        .parent_conversation_id
        .as_deref()
        .and_then(sanitize_conversation_id)
    {
        Some(parent) => parent,
        // Parentless per its own summary: the conversation is its own session root.
        None => return Some(cid.clone()),
    };

    let mut visited: HashSet<String> = HashSet::with_capacity(4);
    visited.insert(cid);
    for _ in 0..MAX_ROOT_WALK_DEPTH {
        if !visited.insert(current.clone()) {
            // `parent` cycle: the chain never reaches a root, so the root is unknown.
            return None;
        }
        let Some(ancestor_meta) = summaries
            .get(&current)
            .and_then(|summary| summary.trajectory_metadata.as_ref())
        else {
            // Parent not ingested yet: the root is unknown until its summary arrives.
            return None;
        };
        if let Some(root) = ancestor_meta
            .root_conversation_id
            .as_deref()
            .and_then(sanitize_conversation_id)
        {
            return Some(root);
        }
        match ancestor_meta
            .parent_conversation_id
            .as_deref()
            .and_then(sanitize_conversation_id)
        {
            Some(parent) => current = parent,
            None => return Some(current),
        }
    }
    None
}

/// Memoizing wrapper around [`resolve_root_conversation`]: `ls_collector` resolves a root per
/// ingested batch, so a repeated walk over the same few hundred summaries is worth caching.
/// Callers MUST drop the cache whenever a summary is inserted or removed.
pub(super) fn resolve_root_conversation_cached(
    cascade_id: &str,
    summaries: &HashMap<String, LsTrajectorySummary>,
    cache: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(cached) = cache.get(cascade_id) {
        return cached.clone();
    }
    let resolved = resolve_root_conversation(cascade_id, summaries);
    cache.insert(cascade_id.to_string(), resolved.clone());
    resolved
}

struct StepCallContext<'a> {
    cascade_id: &'a str,
    summary: Option<&'a LsTrajectorySummary>,
    project: Option<&'a str>,
    root_conversation_id: Option<&'a str>,
    step_index: u32,
    catalog: &'a ModelCatalog,
    fallback_now: DateTime<Utc>,
}

fn build_normalized_call(
    ctx: &StepCallContext<'_>,
    retry_index: usize,
    meta: &LsStepMetadata,
    usage: &LsModelUsage,
) -> NormalizedCall {
    let attributed = resolve_attribution(meta, usage, ctx.catalog);

    let cached_tokens = usage.cache_read_tokens;
    let cache_write_tokens = usage.cache_write_tokens;
    let input_tokens = usage
        .input_tokens
        .saturating_add(cached_tokens)
        .saturating_add(cache_write_tokens);
    let reasoning_tokens = usage.thinking_output_tokens;
    let output_tokens = if usage.response_output_tokens > 0 {
        usage.response_output_tokens
    } else {
        usage
            .output_tokens
            .saturating_sub(usage.thinking_output_tokens)
    };

    let created_dt = parse_rfc3339_utc(meta.created_at.as_deref());
    let viewable_dt = parse_rfc3339_utc(meta.viewable_at.as_deref());
    let finished_dt = parse_rfc3339_utc(meta.finished_generating_at.as_deref());
    let completed_dt = parse_rfc3339_utc(meta.completed_at.as_deref());

    let ttft_ms = match (created_dt, viewable_dt) {
        (Some(start), Some(first)) => {
            Some(first.signed_duration_since(start).num_milliseconds().max(0) as u64)
        }
        _ => None,
    };

    let latency_ms = match (created_dt, finished_dt.or(completed_dt)) {
        (Some(start), Some(end)) => {
            end.signed_duration_since(start).num_milliseconds().max(0) as u64
        }
        _ => 0,
    };

    let event_dt = finished_dt
        .or(completed_dt)
        .or(created_dt)
        .unwrap_or(ctx.fallback_now);
    let raw_utc = event_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
    let timestamp_utc = normalize_utc_timestamp(&raw_utc)
        .unwrap_or_else(|| ctx.fallback_now.to_rfc3339_opts(SecondsFormat::Secs, true));
    let timestamp_ms = event_dt.timestamp_millis().max(0) as u64;

    let response_id = usage
        .response_id
        .as_deref()
        .and_then(sanitize_response_id)
        .or_else(|| {
            usage
                .response_header
                .as_ref()
                .and_then(|h| h.response_id.as_deref())
                .and_then(sanitize_response_id)
        });

    let conversation_id = sanitize_conversation_id(ctx.cascade_id);
    let parent_conversation_id = ctx
        .summary
        .and_then(|s| s.trajectory_metadata.as_ref())
        .and_then(|m| m.parent_conversation_id.as_deref())
        .and_then(sanitize_conversation_id);
    // Resolved once per batch by the caller: never the direct parent, NULL when unknown.
    let root_conversation_id = ctx.root_conversation_id.map(str::to_string);

    let step_instance_key = created_dt
        .or(finished_dt)
        .or(completed_dt)
        .map(|dt| dt.timestamp_micros().to_string())
        .or_else(|| {
            ctx.summary
                .and_then(|s| s.trajectory_id.as_deref())
                .and_then(sanitize_conversation_id)
        });
    let request_id = match step_instance_key {
        Some(key) => format!(
            "ls:{}:{}:{retry_index}:{key}",
            ctx.cascade_id, ctx.step_index
        ),
        None => format!("ls:{}:{}:{retry_index}", ctx.cascade_id, ctx.step_index),
    };

    let event = UsageEvent {
        timestamp_utc,
        request_id,
        provider: attributed.provider,
        model: attributed.model,
        input_tokens,
        output_tokens,
        cached_tokens,
        reasoning_tokens,
        latency_ms,
        source: attributed.source,
        response_id,
        conversation_id,
        root_conversation_id,
        parent_conversation_id,
        cache_write_tokens,
        ttft_ms,
        model_display_name: attributed.model_display_name,
        telemetry_source: TelemetrySource::Ls,
        cascade_step_index: Some(ctx.step_index),
        project: ctx.project.and_then(canonicalize_project_path),
    };

    NormalizedCall {
        event,
        timestamp_ms,
        variant_key: attributed.variant_key,
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_step_calls(
    cascade_id: &str,
    summary: Option<&LsTrajectorySummary>,
    project: Option<&str>,
    root_conversation_id: Option<&str>,
    step_index: u32,
    meta: &LsStepMetadata,
    catalog: &ModelCatalog,
    fallback_now: DateTime<Utc>,
) -> Vec<NormalizedCall> {
    let ctx = StepCallContext {
        cascade_id,
        summary,
        project,
        root_conversation_id,
        step_index,
        catalog,
        fallback_now,
    };
    let nonzero_retries: Vec<(usize, &LsModelUsage)> = meta
        .retry_infos
        .iter()
        .enumerate()
        .filter_map(|(retry_idx, info)| {
            info.usage
                .as_ref()
                .filter(|u| has_nonzero_tokens(u))
                .map(|u| (retry_idx, u))
        })
        .collect();

    if !nonzero_retries.is_empty() {
        return nonzero_retries
            .into_iter()
            .map(|(retry_idx, usage)| build_normalized_call(&ctx, retry_idx, meta, usage))
            .collect();
    }

    if let Some(usage) = meta.model_usage.as_ref().filter(|u| has_nonzero_tokens(u)) {
        return vec![build_normalized_call(&ctx, 0, meta, usage)];
    }

    Vec::new()
}

/// Processes a slice of `LsTrajectoryStep`s starting at `step_offset`.
///
/// Stops advancing `new_step_offset` at the lowest index of any non-terminal step.
pub fn process_steps_slice(
    cascade_id: &str,
    summary: Option<&LsTrajectorySummary>,
    step_offset: u32,
    steps: &[LsTrajectoryStep],
    catalog: &ModelCatalog,
    min_step_created_at: Option<DateTime<Utc>>,
    fallback_now: DateTime<Utc>,
) -> ProcessedStepsBatch {
    let own_project = summary.and_then(resolve_project_from_summary);
    // Without the collector's summaries map the only authoritative root is the stated one.
    let root_conversation_id = summary
        .and_then(|s| s.trajectory_metadata.as_ref())
        .and_then(|m| m.root_conversation_id.as_deref())
        .and_then(sanitize_conversation_id);
    process_steps_slice_with_project(
        cascade_id,
        summary,
        own_project.as_deref(),
        root_conversation_id.as_deref(),
        step_offset,
        steps,
        catalog,
        min_step_created_at,
        fallback_now,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn process_steps_slice_with_project(
    cascade_id: &str,
    summary: Option<&LsTrajectorySummary>,
    project: Option<&str>,
    root_conversation_id: Option<&str>,
    step_offset: u32,
    steps: &[LsTrajectoryStep],
    catalog: &ModelCatalog,
    min_step_created_at: Option<DateTime<Utc>>,
    fallback_now: DateTime<Utc>,
) -> ProcessedStepsBatch {
    let mut new_step_offset = step_offset;
    let mut hit_non_terminal = false;
    let mut entries = Vec::new();
    let mut unknown_model_enum: Option<String> = None;
    let mut unknown_model_enums: Vec<String> = Vec::new();
    let mut seen_unknown_keys: HashSet<String> = HashSet::new();

    for (rel_idx, step) in steps.iter().enumerate() {
        let abs_idx = step_offset.saturating_add(rel_idx as u32);
        let is_checkpoint = is_checkpoint_step(step);
        let is_planner = is_planner_response_step(step);
        if !is_checkpoint && !is_planner {
            new_step_offset = abs_idx.saturating_add(1);
            continue;
        }
        if !is_step_terminal(step) {
            hit_non_terminal = true;
            break;
        }
        new_step_offset = abs_idx.saturating_add(1);

        let is_done_checkpoint = is_checkpoint && is_done_status(step.status.as_deref());
        let Some(meta) = step.metadata.as_ref() else {
            if is_done_checkpoint {
                entries.push(NormalizedStepEntry::Checkpoint {
                    step_index: abs_idx,
                    calls: Vec::new(),
                });
            }
            continue;
        };

        if let Some(cutoff) = min_step_created_at
            && let Some(step_created) = parse_rfc3339_utc(meta.created_at.as_deref())
            && step_created < cutoff
        {
            continue;
        }

        let candidate_enum = meta
            .generator_model
            .as_deref()
            .or_else(|| meta.model_usage.as_ref().and_then(|u| u.model.as_deref()));
        if let Some(key) = candidate_enum
            && is_unresolved_placeholder_id(key)
            && !catalog.has_resolved_entry(key)
        {
            if unknown_model_enum.is_none() {
                unknown_model_enum = Some(key.to_string());
            }
            let norm_key =
                normalize_placeholder_enum_key(key).unwrap_or_else(|| key.trim().to_string());
            if seen_unknown_keys.insert(norm_key.clone()) {
                unknown_model_enums.push(norm_key);
            }
        }

        let calls = extract_step_calls(
            cascade_id,
            summary,
            project,
            root_conversation_id,
            abs_idx,
            meta,
            catalog,
            fallback_now,
        );
        if is_done_checkpoint {
            entries.push(NormalizedStepEntry::Checkpoint {
                step_index: abs_idx,
                calls,
            });
        } else if !calls.is_empty() {
            entries.push(NormalizedStepEntry::Planner {
                step_index: abs_idx,
                calls,
            });
        }
    }

    ProcessedStepsBatch {
        new_step_offset,
        hit_non_terminal,
        entries,
        unknown_model_enum,
        unknown_model_enums,
    }
}

#[derive(Debug, Default, Clone)]
pub struct CascadeFoldState {
    pub trajectory_id: String,
    pub step_offset: u32,
    pub generator_metadata_offset: u32,
    pub(super) generator_metadata_probed_step: Option<u32>,
    pub max_context_tokens: Option<u64>,
    seen_variants: HashSet<(String, String, String)>,
    saw_checkpoint_since_last_planner: bool,
    pub usage: UsageStatsSnapshot,
    pub by_model: HashMap<(String, String, String), ModelSessionStats>,
    pub recent_calls: VecDeque<RecentCallSnapshot>,
}

impl CascadeFoldState {
    pub fn new(trajectory_id: String, initial_step_offset: u32) -> Self {
        Self {
            trajectory_id,
            step_offset: initial_step_offset,
            ..Default::default()
        }
    }

    fn record_call_snapshot(&mut self, call: &NormalizedCall, cold_start: bool, cache_break: bool) {
        let ev = &call.event;
        self.usage.requests = self.usage.requests.saturating_add(1);
        self.usage.prompt_tokens = self.usage.prompt_tokens.saturating_add(ev.input_tokens);
        self.usage.cached_tokens = self.usage.cached_tokens.saturating_add(ev.cached_tokens);
        self.usage.cache_write_tokens = self
            .usage
            .cache_write_tokens
            .saturating_add(ev.cache_write_tokens);
        self.usage.output_tokens = self.usage.output_tokens.saturating_add(ev.output_tokens);
        self.usage.reasoning_tokens = self
            .usage
            .reasoning_tokens
            .saturating_add(ev.reasoning_tokens);
        self.usage.cache_hit_ratio = if self.usage.prompt_tokens > 0 {
            self.usage.cached_tokens as f64 / self.usage.prompt_tokens as f64
        } else {
            0.0
        };

        if self.recent_calls.len() >= MAX_CACHED_CALLS_PER_CASCADE {
            self.recent_calls.pop_front();
        }
        self.recent_calls.push_back(RecentCallSnapshot {
            timestamp_ms: call.timestamp_ms,
            provider: ev.provider.clone(),
            source: ev.source.clone(),
            model: ev.model.clone(),
            input_tokens: ev.input_tokens,
            cached_tokens: ev.cached_tokens,
            cache_write_tokens: ev.cache_write_tokens,
            output_tokens: ev.output_tokens,
            reasoning_tokens: ev.reasoning_tokens,
            latency_ms: ev.latency_ms,
            cold_start,
            cache_break,
        });

        let is_subagent = ev.parent_conversation_id.is_some();
        let model_key = (ev.provider.clone(), ev.source.clone(), ev.model.clone());
        if let Some(entry) = self.by_model.get_mut(&model_key) {
            entry.requests = entry.requests.saturating_add(1);
            entry.input_tokens = entry.input_tokens.saturating_add(ev.input_tokens);
            entry.cached_tokens = entry.cached_tokens.saturating_add(ev.cached_tokens);
            entry.cache_write_tokens = entry
                .cache_write_tokens
                .saturating_add(ev.cache_write_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(ev.output_tokens);
            entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(ev.reasoning_tokens);
            entry.total_latency_ms = entry.total_latency_ms.saturating_add(ev.latency_ms);
            if entry.model_display_name.is_none() {
                entry.model_display_name = ev.model_display_name.clone();
            }
            if is_subagent {
                let sub = entry
                    .subagent
                    .get_or_insert_with(SubagentModelStats::default);
                sub.requests = sub.requests.saturating_add(1);
                sub.input_tokens = sub.input_tokens.saturating_add(ev.input_tokens);
                sub.cached_tokens = sub.cached_tokens.saturating_add(ev.cached_tokens);
                sub.cache_write_tokens =
                    sub.cache_write_tokens.saturating_add(ev.cache_write_tokens);
                sub.output_tokens = sub.output_tokens.saturating_add(ev.output_tokens);
                sub.reasoning_tokens = sub.reasoning_tokens.saturating_add(ev.reasoning_tokens);
            }
        } else {
            let subagent = if is_subagent {
                Some(SubagentModelStats {
                    requests: 1,
                    input_tokens: ev.input_tokens,
                    cached_tokens: ev.cached_tokens,
                    cache_write_tokens: ev.cache_write_tokens,
                    output_tokens: ev.output_tokens,
                    reasoning_tokens: ev.reasoning_tokens,
                })
            } else {
                None
            };
            self.by_model.insert(
                model_key,
                ModelSessionStats {
                    provider: ev.provider.clone(),
                    source: ev.source.clone(),
                    model: ev.model.clone(),
                    model_display_name: ev.model_display_name.clone(),
                    requests: 1,
                    input_tokens: ev.input_tokens,
                    cached_tokens: ev.cached_tokens,
                    cache_write_tokens: ev.cache_write_tokens,
                    output_tokens: ev.output_tokens,
                    reasoning_tokens: ev.reasoning_tokens,
                    total_latency_ms: ev.latency_ms,
                    subagent,
                },
            );
        }
    }

    pub fn apply_entry(&mut self, entry: &NormalizedStepEntry) {
        match entry {
            NormalizedStepEntry::Checkpoint { calls, .. } => {
                self.saw_checkpoint_since_last_planner = true;
                for call in calls {
                    self.record_call_snapshot(call, false, false);
                }
            }
            NormalizedStepEntry::Planner { calls, .. } => {
                for call in calls {
                    let variant = (
                        call.event.provider.clone(),
                        call.event.source.clone(),
                        call.variant_key.clone(),
                    );
                    let has_prior = self.seen_variants.contains(&variant);
                    let (cold_start, cache_break) = if !has_prior {
                        if self.seen_variants.len() < MAX_TRACKED_VARIANTS {
                            self.seen_variants.insert(variant);
                        }
                        (call.event.cached_tokens == 0, false)
                    } else if self.saw_checkpoint_since_last_planner {
                        (call.event.cached_tokens == 0, false)
                    } else {
                        (
                            false,
                            call.event.input_tokens > 0 && call.event.cached_tokens == 0,
                        )
                    };
                    self.saw_checkpoint_since_last_planner = false;
                    self.record_call_snapshot(call, cold_start, cache_break);
                }
            }
        }
    }

    /// Applies only entries at `step_index >= self.step_offset` and advances `self.step_offset`.
    pub fn apply_batch(&mut self, batch: &ProcessedStepsBatch) {
        for entry in &batch.entries {
            let step_index = match entry {
                NormalizedStepEntry::Checkpoint { step_index, .. }
                | NormalizedStepEntry::Planner { step_index, .. } => *step_index,
            };
            if step_index >= self.step_offset {
                self.apply_entry(entry);
            }
        }
        if batch.new_step_offset > self.step_offset {
            self.step_offset = batch.new_step_offset;
        }
    }
}

/// Merges fold states into the live card's `StatsSnapshot`.
///
/// Only live gauges live here now: prompt occupancy, the recent-call strip used by the
/// cache/cold-start dots, the compaction window, and the `by_model` rows the card uses for
/// display names. Session totals come from `usage.db` (`SessionUsage`), so nothing in this
/// function is allowed to produce one.
///
/// `by_model` keeps `MAX_SESSION_MODELS` as a *wire* cap on what the panel receives. No
/// displayed lifetime total may be derived from these rows: the log supplies those.
pub fn merge_cascade_folds(folds: &[&CascadeFoldState]) -> StatsSnapshot {
    let mut usage = UsageStatsSnapshot::default();
    let mut all_recent: Vec<RecentCallSnapshot> = Vec::new();

    // The live gauges describe one conversation: the focused cascade (`folds[0]`). Only
    // `by_model` looks at the rest, and only for display names.
    if let Some(fold) = folds.first() {
        usage.requests = fold.usage.requests;
        usage.prompt_tokens = fold.usage.prompt_tokens;
        usage.cached_tokens = fold.usage.cached_tokens;
        usage.cache_write_tokens = fold.usage.cache_write_tokens;
        usage.output_tokens = fold.usage.output_tokens;
        usage.reasoning_tokens = fold.usage.reasoning_tokens;
        all_recent.extend(fold.recent_calls.iter().cloned());
    }

    usage.cache_hit_ratio = if usage.prompt_tokens > 0 {
        usage.cached_tokens as f64 / usage.prompt_tokens as f64
    } else {
        0.0
    };

    all_recent.sort_by_key(|c| c.timestamp_ms);
    if all_recent.len() > MAX_RECENT_CALLS {
        let drop_count = all_recent.len() - MAX_RECENT_CALLS;
        all_recent.drain(..drop_count);
    }

    let mut by_model_map: HashMap<(String, String, String), ModelSessionStats> = HashMap::new();
    for fold in folds {
        for (key, stats) in &fold.by_model {
            if let Some(acc) = by_model_map.get_mut(key) {
                acc.requests = acc.requests.saturating_add(stats.requests);
                acc.input_tokens = acc.input_tokens.saturating_add(stats.input_tokens);
                acc.cached_tokens = acc.cached_tokens.saturating_add(stats.cached_tokens);
                acc.cache_write_tokens = acc
                    .cache_write_tokens
                    .saturating_add(stats.cache_write_tokens);
                acc.output_tokens = acc.output_tokens.saturating_add(stats.output_tokens);
                acc.reasoning_tokens = acc.reasoning_tokens.saturating_add(stats.reasoning_tokens);
                acc.total_latency_ms = acc.total_latency_ms.saturating_add(stats.total_latency_ms);
                if acc.model_display_name.is_none() {
                    acc.model_display_name = stats.model_display_name.clone();
                }
                if let Some(sub) = stats.subagent.as_ref().filter(|s| s.requests > 0) {
                    let acc_sub = acc.subagent.get_or_insert_with(SubagentModelStats::default);
                    acc_sub.requests = acc_sub.requests.saturating_add(sub.requests);
                    acc_sub.input_tokens = acc_sub.input_tokens.saturating_add(sub.input_tokens);
                    acc_sub.cached_tokens = acc_sub.cached_tokens.saturating_add(sub.cached_tokens);
                    acc_sub.cache_write_tokens = acc_sub
                        .cache_write_tokens
                        .saturating_add(sub.cache_write_tokens);
                    acc_sub.output_tokens = acc_sub.output_tokens.saturating_add(sub.output_tokens);
                    acc_sub.reasoning_tokens = acc_sub
                        .reasoning_tokens
                        .saturating_add(sub.reasoning_tokens);
                }
            } else {
                let mut cloned = stats.clone();
                cloned.subagent = cloned.subagent.filter(|s| s.requests > 0);
                by_model_map.insert(key.clone(), cloned);
            }
        }
    }

    let mut by_model: Vec<ModelSessionStats> = by_model_map.into_values().collect();
    by_model.sort_by(|a, b| {
        b.input_tokens
            .cmp(&a.input_tokens)
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.source.cmp(&b.source))
    });
    by_model.truncate(MAX_SESSION_MODELS);

    StatsSnapshot {
        usage,
        cloudcode: Default::default(),
        proxy_rss_bytes: None,
        max_context_tokens: folds.first().and_then(|f| f.max_context_tokens),
        recent_calls: all_recent,
        by_model,
        active_conversation_id: None,
    }
}
