use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use companion_core::{
    LsSyncWatermark, ObservedModel, UpstreamModelCatalog, is_agy_worktree_path,
    sanitize_conversation_id,
};
use companion_providers::{LsSummaryDelta, LsTrajectorySummary};

use super::catalog::ModelCatalog;
use super::steps::{
    CascadeFoldState, extract_computed_name, is_side_question_summary, parse_rfc3339_utc,
    resolve_project_for_cascade, resolve_project_from_summary, resolve_root_conversation_cached,
};

/// Upper bound on the conversations a single summary arrival may re-repair.
const MAX_ROOT_REPAIR_FANOUT: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BootBaseline {
    trajectory_id: String,
    step_count: u32,
}

#[derive(Debug, Clone)]
pub(super) struct DirtyCascade {
    pub(super) start_offset: u32,
    pub(super) reset_fold: bool,
    pub(super) from_fallback_poll: bool,
}

#[derive(Debug)]
pub(super) struct CollectorState {
    collector_boot_utc: DateTime<Utc>,
    pub(super) boot_settled: bool,
    pub(super) unauthenticated: bool,
    warned_unauthenticated: bool,
    pub(super) circuit_open_until: Option<Instant>,
    pub(super) catalog: ModelCatalog,
    pub(super) persisted_watermarks: HashMap<String, LsSyncWatermark>,
    pub(super) observed_compaction_limits: HashMap<(String, String), u64>,
    pub(super) boot_baselines: HashMap<String, BootBaseline>,
    pub(super) summaries: HashMap<String, LsTrajectorySummary>,
    children_by_root: HashMap<String, HashSet<String>>,
    pub(super) dirty_cascades: HashMap<String, DirtyCascade>,
    last_fetched: HashMap<String, Instant>,
    pub(super) last_gen_meta_lookup: HashMap<(String, String), Instant>,
    pub(super) zero_progress_reenqueues: HashMap<String, u32>,
    pub(super) monitor_cache: HashMap<String, CascadeFoldState>,
    backfilled_projects: HashMap<String, String>,
    pending_project_backfills: Vec<(String, String)>,
    /// Memoized [`super::steps::resolve_root_conversation`] results; dropped whenever a summary changes.
    resolved_roots: HashMap<String, Option<String>>,
    /// Root already persisted for a conversation, so a re-delivered summary queues nothing.
    pub(super) repaired_roots: HashMap<String, String>,
    pending_root_repairs: Vec<(String, String)>,
    pub(super) repo_roots_by_computed_name: HashMap<String, String>,
}

impl CollectorState {
    pub(super) fn new(
        collector_boot_utc: DateTime<Utc>,
        watermarks: Vec<LsSyncWatermark>,
        observed_models: Vec<ObservedModel>,
        upstream_catalog: Option<Arc<UpstreamModelCatalog>>,
    ) -> Self {
        let mut persisted_watermarks = HashMap::with_capacity(watermarks.len());
        for wm in watermarks {
            persisted_watermarks.insert(wm.cascade_id.clone(), wm);
        }
        let mut observed_compaction_limits = HashMap::with_capacity(observed_models.len());
        for observed in observed_models {
            if let Some(tokens) = observed.compaction_limit_tokens
                && tokens > 0
            {
                observed_compaction_limits.insert((observed.provider, observed.model), tokens);
            }
        }
        Self {
            collector_boot_utc,
            boot_settled: false,
            unauthenticated: false,
            warned_unauthenticated: false,
            circuit_open_until: None,
            catalog: ModelCatalog::with_upstream_catalog(upstream_catalog),
            persisted_watermarks,
            observed_compaction_limits,
            boot_baselines: HashMap::new(),
            summaries: HashMap::new(),
            children_by_root: HashMap::new(),
            dirty_cascades: HashMap::new(),
            last_fetched: HashMap::new(),
            last_gen_meta_lookup: HashMap::new(),
            zero_progress_reenqueues: HashMap::new(),
            monitor_cache: HashMap::new(),
            backfilled_projects: HashMap::new(),
            pending_project_backfills: Vec::new(),
            resolved_roots: HashMap::new(),
            repaired_roots: HashMap::new(),
            pending_root_repairs: Vec::new(),
            repo_roots_by_computed_name: HashMap::new(),
        }
    }

    pub(super) fn can_query_generator_metadata(
        &self,
        cid: &str,
        normalized_enum: &str,
        min_interval: Duration,
        now: Instant,
    ) -> bool {
        self.last_gen_meta_lookup
            .iter()
            .find(|((c, e), _)| c == cid && e == normalized_enum)
            .is_none_or(|(_, last)| now.saturating_duration_since(*last) >= min_interval)
    }

    fn is_circuit_open(&self, now: Instant) -> bool {
        self.circuit_open_until.is_some_and(|until| now < until)
    }

    pub(super) fn is_active(&self, now: Instant) -> bool {
        !self.unauthenticated && !self.is_circuit_open(now)
    }

    pub(super) fn trip_circuit_breaker(&mut self, cooldown: Duration, now: Instant) {
        self.circuit_open_until = Some(now + cooldown);
    }

    pub(super) fn mark_unauthenticated(&mut self) -> bool {
        self.unauthenticated = true;
        if !self.warned_unauthenticated {
            self.warned_unauthenticated = true;
            true
        } else {
            false
        }
    }

    pub(super) fn is_subagent_cascade(&self, cid: &str) -> bool {
        self.summaries
            .get(cid)
            .and_then(|s| s.trajectory_metadata.as_ref())
            .and_then(|m| m.parent_conversation_id.as_deref())
            .and_then(sanitize_conversation_id)
            .is_some()
    }

    fn update_summary_index(&mut self, cid: &str, summary: &LsTrajectorySummary) {
        if let Some(meta) = summary.trajectory_metadata.as_ref() {
            let parent = meta
                .parent_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id);
            let root = meta
                .root_conversation_id
                .as_deref()
                .and_then(sanitize_conversation_id)
                .or(parent);
            if let Some(root_id) = root
                && root_id != cid
            {
                self.children_by_root
                    .entry(root_id)
                    .or_default()
                    .insert(cid.to_string());
            }
        }
        if let Some(canonical_root) = resolve_project_from_summary(summary)
            && !is_agy_worktree_path(&canonical_root)
            && let Some(computed_name) = extract_computed_name(summary)
        {
            self.repo_roots_by_computed_name
                .insert(computed_name, canonical_root);
        }
        self.summaries.insert(cid.to_string(), summary.clone());
    }

    fn summary_mutated(prev: Option<&LsTrajectorySummary>, next: &LsTrajectorySummary) -> bool {
        match prev {
            None => true,
            Some(prev) => {
                prev.step_count != next.step_count
                    || prev.trajectory_id != next.trajectory_id
                    || prev.status != next.status
            }
        }
    }

    fn remove_cascade(&mut self, cid: &str) {
        self.summaries.remove(cid);
        self.boot_baselines.remove(cid);
        self.dirty_cascades.remove(cid);
        self.last_gen_meta_lookup.retain(|(c, _), _| c != cid);
        self.zero_progress_reenqueues.remove(cid);
        self.monitor_cache.remove(cid);
        self.backfilled_projects.remove(cid);
        self.repaired_roots.remove(cid);
        self.children_by_root.remove(cid);
        for children in self.children_by_root.values_mut() {
            children.remove(cid);
        }
        // A removed summary can turn any memoized root into a stale answer.
        self.resolved_roots.clear();
    }

    /// Resolves `cid`'s true session root, memoized until the next summary change.
    pub(super) fn resolve_root(&mut self, cid: &str) -> Option<String> {
        resolve_root_conversation_cached(cid, &self.summaries, &mut self.resolved_roots)
    }

    /// Queues an `UPDATE` for every conversation in `seeds` (and their in-memory descendants)
    /// whose persisted root is not the one the current summaries imply.
    ///
    /// This is what makes out-of-order ingestion harmless: a child ingested before its parent
    /// is written with a NULL root, and the parent's arrival repairs it. Nothing here scans
    /// the database — the repair is the same single-conversation indexed `UPDATE` the project
    /// backfill uses. Only conversations touched by a live delta are queued, so no historical
    /// row is rewritten at boot.
    fn queue_root_repairs(&mut self, seeds: &[String]) {
        let mut queue: VecDeque<String> = seeds.iter().cloned().collect();
        let mut visited: HashSet<String> = HashSet::with_capacity(seeds.len());
        while let Some(cid) = queue.pop_front() {
            if !visited.insert(cid.clone()) {
                continue;
            }
            if visited.len() > MAX_ROOT_REPAIR_FANOUT {
                break;
            }
            if let Some(root) = self.resolve_root(&cid)
                && self.repaired_roots.get(&cid) != Some(&root)
            {
                self.repaired_roots.insert(cid.clone(), root.clone());
                self.pending_root_repairs.push((cid.clone(), root));
            }
            if let Some(children) = self.children_by_root.get(&cid) {
                for child in children {
                    if !visited.contains(child) {
                        queue.push_back(child.clone());
                    }
                }
            }
        }
    }

    pub(super) fn take_pending_root_repairs(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_root_repairs)
    }

    /// Queues a repair for a batch whose rows were just written, bypassing the dedupe marker.
    ///
    /// `queue_root_repairs` skips a conversation already marked as repaired, but that marker can
    /// have been set by an `UPDATE` that ran *before* this batch committed: it matched no rows
    /// and wrote nothing. Here the rows certainly exist, so the write must happen regardless.
    /// Only the seeded conversations are forced — descendants' rows were not written by this
    /// batch, so their normal dedupe still applies.
    pub(super) fn queue_root_repairs_forced(&mut self, seeds: &[String]) {
        for cid in seeds {
            let Some(root) = self.resolve_root(cid) else {
                continue;
            };
            self.repaired_roots.insert(cid.clone(), root.clone());
            self.pending_root_repairs.push((cid.clone(), root));
        }
    }

    /// Forgets a queued repair that failed to reach the database, so the next delta retries it.
    ///
    /// Only the attempted value is forgotten: if the summaries already moved the conversation
    /// to a different root, that newer repair must not be lost.
    pub(super) fn forget_failed_root_repair(&mut self, cid: &str, root: &str) {
        if self.repaired_roots.get(cid).map(String::as_str) == Some(root) {
            self.repaired_roots.remove(cid);
        }
    }

    fn queue_project_backfills_for_ids(&mut self, touched_ids: &[String]) {
        let mut candidates: Vec<String> = Vec::with_capacity(touched_ids.len());
        let mut seen: HashSet<String> = HashSet::with_capacity(touched_ids.len());
        let mut touched_computed_names: HashSet<String> = HashSet::new();
        for cid in touched_ids {
            if seen.insert(cid.clone()) {
                candidates.push(cid.clone());
            }
            if let Some(children) = self.children_by_root.get(cid) {
                for child_id in children {
                    if seen.insert(child_id.clone()) {
                        candidates.push(child_id.clone());
                    }
                }
            }
            if let Some(summary) = self.summaries.get(cid)
                && let Some(cn) = extract_computed_name(summary)
                && self.repo_roots_by_computed_name.contains_key(&cn)
            {
                touched_computed_names.insert(cn);
            }
        }
        if !touched_computed_names.is_empty() {
            for (cid, summary) in &self.summaries {
                if let Some(cn) = extract_computed_name(summary)
                    && touched_computed_names.contains(&cn)
                    && seen.insert(cid.clone())
                {
                    candidates.push(cid.clone());
                }
            }
        }
        for cid in candidates {
            let Some(project) = resolve_project_for_cascade(
                &cid,
                &self.summaries,
                &self.repo_roots_by_computed_name,
            ) else {
                continue;
            };
            if self.backfilled_projects.get(&cid).map(String::as_str) == Some(project.as_str()) {
                continue;
            }
            self.backfilled_projects
                .insert(cid.clone(), project.clone());
            self.pending_project_backfills.push((cid, project));
        }
    }

    pub(super) fn take_pending_project_backfills(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_project_backfills)
    }

    /// Seeds initial snapshot frame into `boot_baselines` with ZERO `GetCascadeTrajectorySteps`
    /// calls for historical cascades, while enqueuing persisted-watermark catch-up or revert.
    pub(super) fn apply_boot_snapshot_frame(&mut self, delta: LsSummaryDelta) -> usize {
        // Summaries are about to change: every memoized root may be stale.
        self.resolved_roots.clear();
        for deleted in delta.deletes {
            self.remove_cascade(&deleted);
        }
        let mut enqueued = 0usize;
        let mut touched_ids = Vec::with_capacity(delta.updates.len());
        for (cid, summary) in delta.updates {
            if is_side_question_summary(&summary) {
                continue;
            }
            let summary_changed = Self::summary_mutated(self.summaries.get(&cid), &summary);
            self.update_summary_index(&cid, &summary);
            touched_ids.push(cid.clone());
            let traj_id = summary.trajectory_id.clone().unwrap_or_default();
            let step_count = summary.step_count;

            if let Some(wm) = self.persisted_watermarks.get(&cid).cloned() {
                let reverted = (!traj_id.is_empty()
                    && !wm.trajectory_id.is_empty()
                    && traj_id != wm.trajectory_id)
                    || step_count < wm.step_offset;
                if reverted {
                    self.monitor_cache.remove(&cid);
                    self.zero_progress_reenqueues.remove(&cid);
                    self.persisted_watermarks.insert(
                        cid.clone(),
                        LsSyncWatermark {
                            cascade_id: cid.clone(),
                            trajectory_id: traj_id,
                            step_offset: 0,
                            last_modified_utc: summary
                                .last_modified_time
                                .clone()
                                .unwrap_or_else(|| wm.last_modified_utc.clone()),
                            updated_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                        },
                    );
                    self.enqueue_dirty(cid, 0, true, false);
                    enqueued += 1;
                } else {
                    if summary_changed {
                        self.zero_progress_reenqueues.remove(&cid);
                    }
                    if step_count > wm.step_offset {
                        self.enqueue_dirty(cid, wm.step_offset, false, false);
                        enqueued += 1;
                    }
                }
            } else {
                if summary_changed {
                    self.zero_progress_reenqueues.remove(&cid);
                }
                self.boot_baselines.insert(
                    cid,
                    BootBaseline {
                        trajectory_id: traj_id,
                        step_count,
                    },
                );
            }
        }
        self.queue_project_backfills_for_ids(&touched_ids);
        enqueued
    }

    /// Processes a post-settle live delta, enqueuing ONLY mutated, reverted, or brand-new
    /// cascades (`created_time >= collector_boot_utc - grace`).
    pub(super) fn apply_live_delta(
        &mut self,
        delta: LsSummaryDelta,
        grace_secs: i64,
        from_fallback_poll: bool,
    ) -> usize {
        // Summaries are about to change: every memoized root may be stale.
        self.resolved_roots.clear();
        for deleted in delta.deletes {
            self.remove_cascade(&deleted);
        }

        let mut enqueued = 0usize;
        let mut touched_ids = Vec::with_capacity(delta.updates.len());
        let grace_cutoff = self.collector_boot_utc - chrono::Duration::seconds(grace_secs);

        for (cid, summary) in delta.updates {
            if is_side_question_summary(&summary) {
                continue;
            }
            let summary_changed = Self::summary_mutated(self.summaries.get(&cid), &summary);
            self.update_summary_index(&cid, &summary);
            touched_ids.push(cid.clone());
            let traj_id = summary.trajectory_id.clone().unwrap_or_default();
            let step_count = summary.step_count;

            if let Some(wm) = self.persisted_watermarks.get(&cid).cloned() {
                let reverted = (!traj_id.is_empty()
                    && !wm.trajectory_id.is_empty()
                    && traj_id != wm.trajectory_id)
                    || step_count < wm.step_offset;
                if reverted {
                    self.monitor_cache.remove(&cid);
                    self.zero_progress_reenqueues.remove(&cid);
                    self.persisted_watermarks.insert(
                        cid.clone(),
                        LsSyncWatermark {
                            cascade_id: cid.clone(),
                            trajectory_id: traj_id,
                            step_offset: 0,
                            last_modified_utc: summary
                                .last_modified_time
                                .clone()
                                .unwrap_or_else(|| wm.last_modified_utc.clone()),
                            updated_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                        },
                    );
                    self.enqueue_dirty(cid, 0, true, from_fallback_poll);
                    enqueued += 1;
                } else {
                    if summary_changed {
                        self.zero_progress_reenqueues.remove(&cid);
                    }
                    if step_count > wm.step_offset {
                        self.enqueue_dirty(cid, wm.step_offset, false, from_fallback_poll);
                        enqueued += 1;
                    }
                }
            } else if let Some(baseline) = self.boot_baselines.get(&cid).cloned() {
                let reverted = (!traj_id.is_empty()
                    && !baseline.trajectory_id.is_empty()
                    && traj_id != baseline.trajectory_id)
                    || step_count < baseline.step_count;
                if reverted {
                    self.monitor_cache.remove(&cid);
                    self.zero_progress_reenqueues.remove(&cid);
                    self.boot_baselines.insert(
                        cid.clone(),
                        BootBaseline {
                            trajectory_id: traj_id,
                            step_count: 0,
                        },
                    );
                    self.enqueue_dirty(cid, 0, true, from_fallback_poll);
                    enqueued += 1;
                } else {
                    if summary_changed {
                        self.zero_progress_reenqueues.remove(&cid);
                    }
                    if step_count > baseline.step_count {
                        self.enqueue_dirty(cid, baseline.step_count, false, from_fallback_poll);
                        enqueued += 1;
                    }
                }
            } else {
                // Brand-new cascade not seen during boot settle.
                if summary_changed {
                    self.zero_progress_reenqueues.remove(&cid);
                }
                let created_dt = parse_rfc3339_utc(summary.created_time.as_deref());
                let is_fresh_post_boot = match created_dt {
                    Some(dt) => dt >= grace_cutoff,
                    None => step_count <= 20,
                };
                if is_fresh_post_boot {
                    self.boot_baselines.insert(
                        cid.clone(),
                        BootBaseline {
                            trajectory_id: traj_id,
                            step_count: 0,
                        },
                    );
                    if step_count > 0 {
                        self.enqueue_dirty(cid, 0, false, from_fallback_poll);
                        enqueued += 1;
                    }
                } else {
                    // Historical cascade arriving late: seed baseline without cold backfill.
                    self.boot_baselines.insert(
                        cid,
                        BootBaseline {
                            trajectory_id: traj_id,
                            step_count,
                        },
                    );
                }
            }
        }

        self.queue_project_backfills_for_ids(&touched_ids);
        // A summary that just arrived may be the parent an earlier child was missing.
        self.queue_root_repairs(&touched_ids);
        enqueued
    }

    pub(super) fn enqueue_dirty(
        &mut self,
        cid: String,
        start_offset: u32,
        reset_fold: bool,
        from_fallback_poll: bool,
    ) {
        self.dirty_cascades
            .entry(cid)
            .and_modify(|existing| {
                if reset_fold {
                    existing.start_offset = 0;
                    existing.reset_fold = true;
                } else {
                    existing.start_offset = existing.start_offset.min(start_offset);
                }
                existing.from_fallback_poll |= from_fallback_poll;
            })
            .or_insert(DirtyCascade {
                start_offset,
                reset_fold,
                from_fallback_poll,
            });
    }

    pub(super) fn take_eligible_dirty(
        &mut self,
        now: Instant,
        debounce: Duration,
        max_per_tick: usize,
    ) -> Vec<(String, DirtyCascade)> {
        let mut eligible: Vec<String> = self
            .dirty_cascades
            .keys()
            .filter(|cid| {
                self.last_fetched
                    .get(*cid)
                    .is_none_or(|last| now.saturating_duration_since(*last) >= debounce)
            })
            .cloned()
            .collect();
        eligible.sort();
        eligible.truncate(max_per_tick);

        let mut taken = Vec::with_capacity(eligible.len());
        for cid in eligible {
            if let Some(entry) = self.dirty_cascades.remove(&cid) {
                self.last_fetched.insert(cid.clone(), now);
                taken.push((cid, entry));
            }
        }
        taken
    }
}
