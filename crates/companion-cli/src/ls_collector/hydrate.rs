use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use chrono::{SecondsFormat, Utc};
use companion_core::{ObservedModel, normalize_placeholder_enum_key};
use companion_providers::{LsClient, LsError, LsGeneratorMetadata};

use super::LsCollectorInner;
use super::catalog::{generator_metadata_model_enum, resolve_generator_metadata_model};
use super::steps::{
    CascadeFoldState, process_steps_slice_with_project, resolve_project_for_cascade,
};

const LARGE_CASCADE_HYDRATION_THRESHOLD: u32 = 500;
const LARGE_CASCADE_TAIL_WINDOW: u32 = 64;
pub(super) const MAX_GEN_META_TAIL_SEEK_RPCS: usize = 24;
const GEN_META_EXPANSION_MIN_STEP: u32 = 64;

pub(super) async fn handle_catalog_or_discovery_error(inner: &LsCollectorInner, err: &LsError) {
    match err {
        LsError::Unauthenticated { rpc } => {
            let should_warn = inner.state.lock().await.mark_unauthenticated();
            if should_warn {
                tracing::warn!(
                    rpc,
                    "Antigravity LS returned 401 Unauthenticated; pausing LS telemetry collector and failing open"
                );
            }
        }
        LsError::PermissionDenied { rpc } | LsError::Unimplemented { rpc } => {
            inner
                .state
                .lock()
                .await
                .trip_circuit_breaker(inner.config.circuit_breaker_cooldown, Instant::now());
            tracing::warn!(
                rpc,
                cooldown_secs = inner.config.circuit_breaker_cooldown.as_secs(),
                "Antigravity LS catalog/discovery RPC rejected; opening circuit breaker and failing open"
            );
        }
        other => {
            tracing::debug!(error = %other, "transient Antigravity LS catalog/discovery error");
        }
    }
}

pub(super) async fn refresh_catalog(inner: &LsCollectorInner, force_rate_limit: bool) -> bool {
    if force_rate_limit {
        let guard = inner.state.lock().await;
        if !guard
            .catalog
            .can_refresh(inner.config.catalog_refresh_min_interval, Instant::now())
        {
            return false;
        }
    }
    match inner.client.get_cascade_model_config_data().await {
        Ok(configs) => {
            let mut guard = inner.state.lock().await;
            guard.catalog.sync_from_upstream();
            guard.catalog.update(configs, Instant::now());
            true
        }
        Err(err) => {
            handle_catalog_or_discovery_error(inner, &err).await;
            false
        }
    }
}

async fn fetch_generator_metadata_tail_seeking(
    client: &LsClient,
    cascade_id: &str,
    req_offset: u32,
    summary_steps: u32,
) -> Result<Option<(u32, Vec<LsGeneratorMetadata>)>, LsError> {
    let mut rpcs = 0usize;
    let mut phase_a: Option<(u32, u32)> = None;
    let mut phase_b: Option<(Option<u32>, u32)> = None;

    if req_offset > 0 || summary_steps <= LARGE_CASCADE_HYDRATION_THRESHOLD {
        rpcs += 1;
        match client
            .get_cascade_trajectory_generator_metadata(cascade_id, req_offset)
            .await
        {
            Ok(entries) => return Ok(Some((req_offset, entries))),
            Err(LsError::ResponseTooLarge { .. }) => {
                let initial_step = summary_steps
                    .saturating_sub(req_offset)
                    .max(GEN_META_EXPANSION_MIN_STEP);
                phase_a = Some((req_offset, initial_step));
            }
            Err(err) => return Err(err),
        }
    } else {
        let probe = summary_steps / 2;
        rpcs += 1;
        match client
            .get_cascade_trajectory_generator_metadata(cascade_id, probe)
            .await
        {
            Ok(entries) if !entries.is_empty() => return Ok(Some((probe, entries))),
            Ok(_) => {
                phase_b = Some((None, probe));
            }
            Err(LsError::ResponseTooLarge { .. }) => {
                let initial_step = summary_steps
                    .saturating_sub(probe)
                    .max(GEN_META_EXPANSION_MIN_STEP);
                phase_a = Some((probe, initial_step));
            }
            Err(err) => return Err(err),
        }
    }

    // Phase A: exponential bracket expansion from a known ResponseTooLarge lower bound.
    if let Some((mut lo, mut step)) = phase_a {
        while rpcs < MAX_GEN_META_TAIL_SEEK_RPCS {
            let probe = lo.saturating_add(step);
            if probe == lo {
                return Ok(None);
            }
            rpcs += 1;
            match client
                .get_cascade_trajectory_generator_metadata(cascade_id, probe)
                .await
            {
                Ok(entries) if !entries.is_empty() => return Ok(Some((probe, entries))),
                Ok(_) => {
                    phase_b = Some((Some(lo), probe));
                    break;
                }
                Err(LsError::ResponseTooLarge { .. }) => {
                    lo = probe;
                    step = step.saturating_mul(2);
                }
                Err(err) => return Err(err),
            }
        }
    }

    // Phase B: binary search into the trailing window that fits within MAX_LS_RESPONSE_BYTES.
    if let Some((mut too_large_lo, mut hi)) = phase_b {
        while too_large_lo.is_none() && hi > 0 && rpcs < MAX_GEN_META_TAIL_SEEK_RPCS {
            let mid = hi / 2;
            rpcs += 1;
            match client
                .get_cascade_trajectory_generator_metadata(cascade_id, mid)
                .await
            {
                Ok(entries) if !entries.is_empty() => return Ok(Some((mid, entries))),
                Ok(_) => hi = mid,
                Err(LsError::ResponseTooLarge { .. }) => too_large_lo = Some(mid),
                Err(err) => return Err(err),
            }
        }
        if too_large_lo.is_none() && hi == 0 {
            return Ok(Some((0, Vec::new())));
        }

        if let Some(mut lo) = too_large_lo {
            while lo.saturating_add(1) < hi && rpcs < MAX_GEN_META_TAIL_SEEK_RPCS {
                let mid = lo + (hi - lo) / 2;
                rpcs += 1;
                match client
                    .get_cascade_trajectory_generator_metadata(cascade_id, mid)
                    .await
                {
                    Ok(entries) if !entries.is_empty() => return Ok(Some((mid, entries))),
                    Ok(_) => hi = mid,
                    Err(LsError::ResponseTooLarge { .. }) => lo = mid,
                    Err(err) => return Err(err),
                }
            }
        }
    }

    Ok(None)
}

fn normalize_gen_meta_lookup_key(raw: &str) -> String {
    normalize_placeholder_enum_key(raw).unwrap_or_else(|| raw.trim().to_string())
}

pub(super) async fn resolve_unknown_model_enum_via_generator_metadata(
    inner: &LsCollectorInner,
    cascade_id: &str,
    unknown_enums: &[String],
) -> Option<Vec<LsGeneratorMetadata>> {
    if unknown_enums.is_empty() {
        return None;
    }
    let should_query = {
        let mut guard = inner.state.lock().await;
        guard.catalog.sync_from_upstream();
        let unresolved: Vec<String> = unknown_enums
            .iter()
            .filter(|k| !guard.catalog.has_resolved_entry(k))
            .map(|k| normalize_gen_meta_lookup_key(k))
            .collect();
        if unresolved.is_empty() {
            return None;
        }
        let now = Instant::now();
        let any_eligible = unresolved.iter().any(|norm_enum| {
            guard.can_query_generator_metadata(
                cascade_id,
                norm_enum,
                inner.config.catalog_refresh_min_interval,
                now,
            )
        });
        if !any_eligible {
            return None;
        }
        for norm_enum in unresolved {
            guard
                .last_gen_meta_lookup
                .insert((cascade_id.to_string(), norm_enum), now);
        }
        true
    };
    if !should_query {
        return None;
    }
    match inner
        .client
        .get_cascade_trajectory_generator_metadata(cascade_id, 0)
        .await
    {
        Ok(entries) => {
            let mut guard = inner.state.lock().await;
            guard.catalog.learn_from_generator_metadata(&entries);
            Some(entries)
        }
        Err(err) => {
            tracing::debug!(
                cascade_id,
                error = %err,
                "on-demand LS generator metadata lookup for unknown model enum skipped"
            );
            None
        }
    }
}

fn upsert_monitor_fold<'a>(
    monitor_cache: &'a mut HashMap<String, CascadeFoldState>,
    cascade_id: &str,
    traj_id: String,
    start_offset: u32,
    reset_fold: bool,
) -> &'a mut CascadeFoldState {
    if reset_fold {
        monitor_cache.insert(
            cascade_id.to_string(),
            CascadeFoldState::new(traj_id, start_offset),
        );
        monitor_cache
            .get_mut(cascade_id)
            .expect("inserted immediately above")
    } else {
        monitor_cache
            .entry(cascade_id.to_string())
            .or_insert_with(|| CascadeFoldState::new(traj_id, start_offset))
    }
}

pub(super) async fn hydrate_cascade_for_monitor(
    inner: &LsCollectorInner,
    cascade_id: &str,
    fetch_generator_metadata: bool,
) -> Result<(), LsError> {
    let step_plan = {
        let guard = inner.state.lock().await;
        let summary_opt = guard.summaries.get(cascade_id).cloned();
        let summary_traj = summary_opt
            .as_ref()
            .and_then(|s| s.trajectory_id.clone())
            .unwrap_or_default();
        let summary_steps = summary_opt.as_ref().map(|s| s.step_count).unwrap_or(0);

        match guard.monitor_cache.get(cascade_id) {
            Some(existing) => {
                let reverted = (!summary_traj.is_empty()
                    && !existing.trajectory_id.is_empty()
                    && summary_traj != existing.trajectory_id)
                    || (summary_opt.is_some() && summary_steps < existing.step_offset);
                if reverted {
                    Some((0, true, summary_opt, summary_traj))
                } else if summary_opt.is_some() && summary_steps <= existing.step_offset {
                    None
                } else {
                    Some((existing.step_offset, false, summary_opt, summary_traj))
                }
            }
            None => {
                let initial_offset = if summary_steps > LARGE_CASCADE_HYDRATION_THRESHOLD {
                    summary_steps.saturating_sub(LARGE_CASCADE_TAIL_WINDOW)
                } else {
                    0
                };
                Some((initial_offset, true, summary_opt, summary_traj))
            }
        }
    };

    let mut prefetched_gen_entries: Option<Vec<LsGeneratorMetadata>> = None;

    if let Some((start_offset, reset_fold, summary_opt, traj_id)) = step_plan {
        let steps = {
            let _permit = match inner.step_semaphore.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => return Ok(()),
            };
            match inner
                .client
                .get_cascade_trajectory_steps(cascade_id, start_offset)
                .await
            {
                Ok(steps) => steps,
                Err(LsError::Unauthenticated { rpc }) => {
                    let should_warn = inner.state.lock().await.mark_unauthenticated();
                    if should_warn {
                        tracing::warn!(
                            rpc,
                            "Antigravity LS returned 401 Unauthenticated during Monitor hydration; pausing LS collector"
                        );
                    }
                    return Err(LsError::Unauthenticated { rpc });
                }
                Err(err) => {
                    // Single-cascade 404/Unimplemented or transient error MUST NOT trip the circuit breaker.
                    tracing::debug!(
                        cascade_id,
                        error = %err,
                        "on-demand LS step hydration skipped"
                    );
                    return Ok(());
                }
            }
        };

        let mut batch = {
            let mut guard = inner.state.lock().await;
            guard.catalog.sync_from_upstream();
            let resolved_project = resolve_project_for_cascade(
                cascade_id,
                &guard.summaries,
                &guard.repo_roots_by_computed_name,
            );
            let resolved_root = guard.resolve_root(cascade_id);
            process_steps_slice_with_project(
                cascade_id,
                summary_opt.as_ref(),
                resolved_project.as_deref(),
                resolved_root.as_deref(),
                start_offset,
                &steps,
                &guard.catalog,
                None,
                Utc::now(),
            )
        };

        if !batch.unknown_model_enums.is_empty() {
            let refreshed = refresh_catalog(inner, true).await;
            let learned_entries = resolve_unknown_model_enum_via_generator_metadata(
                inner,
                cascade_id,
                &batch.unknown_model_enums,
            )
            .await;
            let learned_any = learned_entries.is_some();
            prefetched_gen_entries = learned_entries;
            if refreshed || learned_any {
                let mut guard = inner.state.lock().await;
                guard.catalog.sync_from_upstream();
                let resolved_project = resolve_project_for_cascade(
                    cascade_id,
                    &guard.summaries,
                    &guard.repo_roots_by_computed_name,
                );
                let resolved_root = guard.resolve_root(cascade_id);
                batch = process_steps_slice_with_project(
                    cascade_id,
                    summary_opt.as_ref(),
                    resolved_project.as_deref(),
                    resolved_root.as_deref(),
                    start_offset,
                    &steps,
                    &guard.catalog,
                    None,
                    Utc::now(),
                );
            }
        }

        let mut guard = inner.state.lock().await;
        let fold = upsert_monitor_fold(
            &mut guard.monitor_cache,
            cascade_id,
            traj_id,
            start_offset,
            reset_fold,
        );
        fold.apply_batch(&batch);
    }

    if fetch_generator_metadata {
        let gen_plan = {
            let guard = inner.state.lock().await;
            let summary_steps = guard
                .summaries
                .get(cascade_id)
                .map(|s| s.step_count)
                .unwrap_or(0);
            guard.monitor_cache.get(cascade_id).and_then(|fold| {
                let should_probe = fold.generator_metadata_probed_step != Some(fold.step_offset);
                if should_probe {
                    Some((
                        fold.generator_metadata_offset,
                        fold.step_offset,
                        summary_steps,
                    ))
                } else {
                    None
                }
            })
        };

        if let Some((req_offset, probed_step, summary_steps)) = gen_plan {
            let entries_res = if req_offset == 0
                && let Some(entries) = prefetched_gen_entries.take()
            {
                Ok(Some((0, entries)))
            } else {
                let _permit = match inner.step_semaphore.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return Ok(()),
                };
                fetch_generator_metadata_tail_seeking(
                    &inner.client,
                    cascade_id,
                    req_offset,
                    summary_steps,
                )
                .await
            };

            match entries_res {
                Ok(Some((effective_offset, entries))) => {
                    let has_unknown_placeholder = {
                        let guard = inner.state.lock().await;
                        entries.iter().any(|entry| {
                            entry.max_context_tokens().is_some()
                                && generator_metadata_model_enum(entry).is_some_and(|key| {
                                    key.starts_with("MODEL_PLACEHOLDER_")
                                        && guard.catalog.lookup(key).is_none()
                                })
                        })
                    };
                    if has_unknown_placeholder {
                        let _ = refresh_catalog(inner, true).await;
                    }

                    let mut dirty_observed: HashMap<(String, String), u64> = HashMap::new();
                    {
                        let mut guard = inner.state.lock().await;
                        guard.catalog.learn_from_generator_metadata(&entries);
                        let mut latest_tokens = None;
                        let mut observed_updates: Vec<(String, String, u64)> = Vec::new();
                        for entry in &entries {
                            if let Some(tokens) = entry.max_context_tokens() {
                                latest_tokens = Some(tokens);
                                if let Some((provider, model)) =
                                    resolve_generator_metadata_model(entry, &guard.catalog)
                                {
                                    observed_updates.push((provider, model, tokens));
                                }
                            }
                        }

                        if let Some(fold) = guard.monitor_cache.get_mut(cascade_id) {
                            fold.generator_metadata_offset = fold
                                .generator_metadata_offset
                                .max(effective_offset.saturating_add(entries.len() as u32));
                            fold.generator_metadata_probed_step = Some(probed_step);
                            if let Some(tokens) = latest_tokens {
                                fold.max_context_tokens = Some(tokens);
                            }
                        }

                        for (provider, model, tokens) in observed_updates {
                            let key = (provider.clone(), model.clone());
                            if guard.observed_compaction_limits.get(&key).copied() != Some(tokens) {
                                let prev =
                                    guard.observed_compaction_limits.insert(key.clone(), tokens);
                                tracing::info!(
                                    provider = %provider,
                                    model = %model,
                                    prev_compaction_limit = ?prev,
                                    compaction_limit_tokens = tokens,
                                    "observed model compaction limit updated"
                                );
                                dirty_observed.insert(key, tokens);
                            }
                        }
                    }

                    if !dirty_observed.is_empty() {
                        let sink = Arc::clone(&inner.sqlite_sink);
                        let updated_at_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
                        let rows: Vec<ObservedModel> = dirty_observed
                            .into_iter()
                            .map(|((provider, model), tokens)| ObservedModel {
                                provider,
                                model,
                                compaction_limit_tokens: Some(tokens),
                                updated_at_utc: updated_at_utc.clone(),
                            })
                            .collect();
                        let res = tokio::task::spawn_blocking(move || {
                            for row in &rows {
                                if let Err(err) = sink.upsert_observed_model(row) {
                                    tracing::warn!(
                                        provider = %row.provider,
                                        model = %row.model,
                                        error = %err,
                                        "failed to persist observed model compaction limit"
                                    );
                                }
                            }
                        })
                        .await;
                        if let Err(err) = res {
                            tracing::warn!(
                                error = %err,
                                "observed model persistence task failed"
                            );
                        }
                    }
                }
                Ok(None) => {
                    let mut guard = inner.state.lock().await;
                    if let Some(fold) = guard.monitor_cache.get_mut(cascade_id) {
                        fold.generator_metadata_probed_step = Some(probed_step);
                    }
                    tracing::debug!(
                        cascade_id,
                        req_offset,
                        summary_steps,
                        "generator metadata tail-seeking exhausted budget or trailing entry exceeded cap; falling back to observed cache"
                    );
                }
                Err(err) => {
                    let mut guard = inner.state.lock().await;
                    if let Some(fold) = guard.monitor_cache.get_mut(cascade_id) {
                        fold.generator_metadata_probed_step = Some(probed_step);
                    }
                    // Strictly fail-open: never fail Monitor hydration, pause collector,
                    // or trip the circuit breaker on generator metadata errors.
                    tracing::debug!(
                        cascade_id,
                        error = %err,
                        "on-demand LS generator metadata hydration skipped"
                    );
                }
            }
        }
    }

    Ok(())
}
