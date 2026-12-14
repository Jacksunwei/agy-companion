use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use companion_core::{LsSyncWatermark, UsageEvent, normalize_utc_timestamp};
use companion_providers::{LsError, LsSummaryDelta};
use tokio::sync::watch;

use super::LsCollectorInner;
use super::hydrate::{
    handle_catalog_or_discovery_error, refresh_catalog,
    resolve_unknown_model_enum_via_generator_metadata,
};
use super::state::DirtyCascade;
use super::steps::{
    CascadeFoldState, NormalizedStepEntry, is_side_question_summary, parse_rfc3339_utc,
    process_steps_slice_with_project, resolve_project_for_cascade,
};

const SCHEDULER_TICK_INTERVAL: Duration = Duration::from_millis(50);
const MAX_IDLE_ZERO_PROGRESS_REENQUEUES: u32 = 1;
const MAX_ZERO_PROGRESS_REENQUEUES: u32 = 8;

async fn ingest_dirty_cascade(
    inner: Arc<LsCollectorInner>,
    cascade_id: String,
    dirty: DirtyCascade,
) {
    let _permit = match inner.step_semaphore.clone().acquire_owned().await {
        Ok(p) => p,
        Err(_) => return,
    };

    let summary_opt = inner.state.lock().await.summaries.get(&cascade_id).cloned();
    if summary_opt.as_ref().is_some_and(is_side_question_summary) {
        return;
    }

    let steps = match inner
        .client
        .get_cascade_trajectory_steps(&cascade_id, dirty.start_offset)
        .await
    {
        Ok(steps) => steps,
        Err(LsError::Unauthenticated { rpc }) => {
            let should_warn = inner.state.lock().await.mark_unauthenticated();
            if should_warn {
                tracing::warn!(
                    rpc,
                    "Antigravity LS returned 401 Unauthenticated during step ingestion; pausing LS collector"
                );
            }
            return;
        }
        Err(err) => {
            // Single-cascade 404/Unimplemented or transient error MUST NOT trip the circuit breaker.
            tracing::debug!(
                cascade_id = %cascade_id,
                error = %err,
                "LS GetCascadeTrajectorySteps failed for cascade; skipping without tripping circuit breaker"
            );
            return;
        }
    };

    let min_step_created_at = if dirty.from_fallback_poll {
        summary_opt
            .as_ref()
            .and_then(|s| parse_rfc3339_utc(s.created_time.as_deref()))
    } else {
        None
    };

    let now_utc = Utc::now();
    // The root is resolved before the batch is written. If it is still unknown, re-check after
    // the write: the parent's summary may have arrived while we were ingesting.
    let mut resolved_root: Option<String>;
    let mut batch = {
        let mut guard = inner.state.lock().await;
        guard.catalog.sync_from_upstream();
        let resolved_project = resolve_project_for_cascade(
            &cascade_id,
            &guard.summaries,
            &guard.repo_roots_by_computed_name,
        );
        resolved_root = guard.resolve_root(&cascade_id);
        process_steps_slice_with_project(
            &cascade_id,
            summary_opt.as_ref(),
            resolved_project.as_deref(),
            resolved_root.as_deref(),
            dirty.start_offset,
            &steps,
            &guard.catalog,
            min_step_created_at,
            now_utc,
        )
    };

    if !batch.unknown_model_enums.is_empty() {
        let refreshed = refresh_catalog(&inner, true).await;
        let learned = resolve_unknown_model_enum_via_generator_metadata(
            &inner,
            &cascade_id,
            &batch.unknown_model_enums,
        )
        .await
        .is_some();
        if refreshed || learned {
            let mut guard = inner.state.lock().await;
            guard.catalog.sync_from_upstream();
            let resolved_project = resolve_project_for_cascade(
                &cascade_id,
                &guard.summaries,
                &guard.repo_roots_by_computed_name,
            );
            resolved_root = guard.resolve_root(&cascade_id);
            batch = process_steps_slice_with_project(
                &cascade_id,
                summary_opt.as_ref(),
                resolved_project.as_deref(),
                resolved_root.as_deref(),
                dirty.start_offset,
                &steps,
                &guard.catalog,
                min_step_created_at,
                now_utc,
            );
        }
    }

    let events: Vec<UsageEvent> = batch
        .entries
        .iter()
        .flat_map(|entry| match entry {
            NormalizedStepEntry::Checkpoint { calls, .. }
            | NormalizedStepEntry::Planner { calls, .. } => calls.iter().map(|c| c.event.clone()),
        })
        .collect();
    let has_events = !events.is_empty();

    let traj_id = summary_opt
        .as_ref()
        .and_then(|s| s.trajectory_id.clone())
        .unwrap_or_default();
    let now_str = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
    let last_modified_utc = summary_opt
        .as_ref()
        .and_then(|s| s.last_modified_time.as_deref())
        .and_then(normalize_utc_timestamp)
        .unwrap_or_else(|| now_str.clone());

    let watermark = LsSyncWatermark {
        cascade_id: cascade_id.clone(),
        trajectory_id: traj_id.clone(),
        step_offset: batch.new_step_offset,
        last_modified_utc,
        updated_at_utc: now_str,
    };

    let watermark_already_synced = if !has_events && !dirty.reset_fold {
        let guard = inner.state.lock().await;
        guard
            .persisted_watermarks
            .get(&cascade_id)
            .is_some_and(|wm| {
                wm.trajectory_id == traj_id && wm.step_offset >= batch.new_step_offset
            })
    } else {
        false
    };

    if !watermark_already_synced {
        let sink = Arc::clone(&inner.sqlite_sink);
        let wm_for_db = watermark.clone();
        let persist_res = tokio::task::spawn_blocking(move || {
            sink.record_batch_checked(&events, Some(&wm_for_db))
        })
        .await;

        match persist_res {
            Ok(Ok(_affected)) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    cascade_id = %cascade_id,
                    error = %err,
                    "failed to persist LS usage batch to SQLite"
                );
                return;
            }
            Err(err) => {
                tracing::warn!(
                    cascade_id = %cascade_id,
                    error = %err,
                    "SQLite persistence task panicked"
                );
                return;
            }
        }

        // The rows were written; if the root only became knowable while we were ingesting (the
        // parent's summary arrived mid-flight), repair what we just wrote instead of leaving it NULL.
        let late_root_repairs = if resolved_root.is_none() {
            let mut guard = inner.state.lock().await;
            if guard.resolve_root(&cascade_id).is_some() {
                guard.queue_root_repairs_forced(std::slice::from_ref(&cascade_id));
            }
            guard.take_pending_root_repairs()
        } else {
            Vec::new()
        };
        spawn_root_repairs(&inner, late_root_repairs);
    }

    let made_progress =
        batch.new_step_offset > dirty.start_offset || has_events || dirty.reset_fold;

    let mut guard = inner.state.lock().await;
    if !watermark_already_synced {
        guard
            .persisted_watermarks
            .insert(cascade_id.clone(), watermark);
    }

    if dirty.reset_fold {
        guard.monitor_cache.insert(
            cascade_id.clone(),
            CascadeFoldState::new(traj_id, dirty.start_offset),
        );
    }
    if let Some(fold) = guard.monitor_cache.get_mut(&cascade_id) {
        fold.apply_batch(&batch);
    }

    if made_progress {
        guard.zero_progress_reenqueues.remove(&cascade_id);
    }

    // If an in-flight GENERATING step held the watermark back, re-enqueue for the next debounced check,
    // bounded when making zero progress so stuck steps do not spin forever.
    if batch.hit_non_terminal {
        let should_reenqueue = if made_progress {
            true
        } else {
            let is_explicitly_non_running = guard
                .summaries
                .get(&cascade_id)
                .or(summary_opt.as_ref())
                .and_then(|s| s.status.as_deref())
                .is_some_and(|s| s != "CASCADE_RUN_STATUS_RUNNING");
            let max_retries = if is_explicitly_non_running {
                MAX_IDLE_ZERO_PROGRESS_REENQUEUES
            } else {
                MAX_ZERO_PROGRESS_REENQUEUES
            };
            let count = guard
                .zero_progress_reenqueues
                .entry(cascade_id.clone())
                .or_insert(0);
            if *count < max_retries {
                *count += 1;
                true
            } else {
                false
            }
        };
        if should_reenqueue {
            guard.enqueue_dirty(
                cascade_id,
                batch.new_step_offset,
                false,
                dirty.from_fallback_poll,
            );
        }
    } else {
        guard.zero_progress_reenqueues.remove(&cascade_id);
    }
}

fn spawn_dirty_flush(inner: &Arc<LsCollectorInner>, items: Vec<(String, DirtyCascade)>) {
    for (cid, dirty) in items {
        let task_inner = Arc::clone(inner);
        tokio::spawn(async move {
            ingest_dirty_cascade(Arc::clone(&task_inner), cid, dirty).await;
            if !task_inner.state.lock().await.dirty_cascades.is_empty() {
                task_inner.dirty_notify.notify_one();
            }
        });
    }
}

async fn take_and_spawn_dirty_flush(inner: &Arc<LsCollectorInner>) {
    let max_per_tick = inner
        .step_semaphore
        .available_permits()
        .min(inner.config.max_cascades_per_tick);
    if max_per_tick == 0 {
        return;
    }
    let items = inner.state.lock().await.take_eligible_dirty(
        Instant::now(),
        inner.config.cascade_debounce,
        max_per_tick,
    );
    if !items.is_empty() {
        spawn_dirty_flush(inner, items);
    }
}

fn spawn_project_backfills(inner: &Arc<LsCollectorInner>, items: Vec<(String, String)>) {
    if items.is_empty() {
        return;
    }
    let sink = Arc::clone(&inner.sqlite_sink);
    tokio::task::spawn_blocking(move || {
        for (cid, project) in items {
            if let Err(err) = sink.backfill_project_for_conversation(&cid, &project) {
                tracing::debug!(
                    cascade_id = %cid,
                    error = %err,
                    "failed to backfill project for conversation"
                );
            }
        }
    });
}

fn spawn_root_repairs(inner: &Arc<LsCollectorInner>, items: Vec<(String, String)>) {
    if items.is_empty() {
        return;
    }
    let repair_inner = Arc::clone(inner);
    tokio::spawn(async move {
        let sink = Arc::clone(&repair_inner.sqlite_sink);
        let result = tokio::task::spawn_blocking(move || {
            let mut failed: Vec<(String, String)> = Vec::new();
            for (cid, root) in items {
                if let Err(err) = sink.repair_root_for_conversation(&cid, &root) {
                    tracing::debug!(
                        cascade_id = %cid,
                        error = %err,
                        "failed to repair session root for conversation"
                    );
                    failed.push((cid, root));
                }
            }
            failed
        })
        .await;

        // A repair that never reached the database must not be remembered as applied, or the
        // rows stay NULL for the rest of the session.
        let Ok(failed) = result else {
            return;
        };
        if failed.is_empty() {
            return;
        }
        let mut guard = repair_inner.state.lock().await;
        for (cid, root) in failed {
            guard.forget_failed_root_repair(&cid, &root);
        }
    });
}

fn should_fallback_from_summaries_error(err: &LsError) -> bool {
    match err {
        LsError::Unimplemented { .. } => true,
        LsError::ConnectError { code, .. } => matches!(
            code.as_str(),
            "unimplemented" | "failed_precondition" | "unavailable" | "internal"
        ),
        _ => false,
    }
}

async fn sleep_or_shutdown(duration: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        res = shutdown_rx.changed() => res.is_err() || *shutdown_rx.borrow(),
    }
}

pub(super) async fn run_background_collector(
    inner: Arc<LsCollectorInner>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if *shutdown_rx.borrow() {
        return;
    }

    // Initial catalog load at boot.
    let _ = refresh_catalog(&inner, false).await;

    let mut use_fallback_polling = false;
    let mut backoff = inner.config.reconnect_initial_backoff;

    loop {
        if *shutdown_rx.borrow() {
            return;
        }

        // Respect unauthenticated pause or circuit breaker cooldown.
        let wait_cooldown = {
            let guard = inner.state.lock().await;
            if guard.unauthenticated {
                return;
            }
            guard
                .circuit_open_until
                .and_then(|until| until.checked_duration_since(Instant::now()))
        };
        if let Some(wait) = wait_cooldown {
            if sleep_or_shutdown(wait, &mut shutdown_rx).await {
                return;
            }
            let _ = refresh_catalog(&inner, false).await;
            continue;
        }

        if use_fallback_polling {
            match run_fallback_poll_cycle(&inner, &mut shutdown_rx).await {
                FallbackOutcome::Shutdown => return,
                FallbackOutcome::CircuitTripped | FallbackOutcome::Unauthenticated => continue,
            }
        }

        match inner.client.subscribe_to_summaries().await {
            Ok(mut stream) => {
                backoff = inner.config.reconnect_initial_backoff;
                let stream_err = run_summary_stream(&inner, &mut stream, &mut shutdown_rx).await;
                if *shutdown_rx.borrow() {
                    return;
                }
                if let Some(err) = stream_err {
                    if matches!(err, LsError::Unauthenticated { .. }) {
                        handle_catalog_or_discovery_error(&inner, &err).await;
                        return;
                    }
                    if matches!(err, LsError::PermissionDenied { .. }) {
                        handle_catalog_or_discovery_error(&inner, &err).await;
                        continue;
                    }
                    if should_fallback_from_summaries_error(&err) {
                        tracing::info!(
                            error = %err,
                            "JetboxSubscribeToSummaries unavailable; degrading to GetAllCascadeTrajectories polling"
                        );
                        use_fallback_polling = true;
                        continue;
                    }
                    tracing::debug!(
                        error = %err,
                        backoff_ms = backoff.as_millis() as u64,
                        "JetboxSubscribeToSummaries stream interrupted; reconnecting"
                    );
                }
            }
            Err(err) => {
                if matches!(err, LsError::Unauthenticated { .. }) {
                    handle_catalog_or_discovery_error(&inner, &err).await;
                    return;
                }
                if matches!(err, LsError::PermissionDenied { .. }) {
                    handle_catalog_or_discovery_error(&inner, &err).await;
                    continue;
                }
                if should_fallback_from_summaries_error(&err) {
                    tracing::info!(
                        error = %err,
                        "JetboxSubscribeToSummaries unavailable; degrading to GetAllCascadeTrajectories polling"
                    );
                    use_fallback_polling = true;
                    continue;
                }
                tracing::debug!(
                    error = %err,
                    backoff_ms = backoff.as_millis() as u64,
                    "failed to open JetboxSubscribeToSummaries stream; retrying with backoff"
                );
            }
        }

        if sleep_or_shutdown(backoff, &mut shutdown_rx).await {
            return;
        }
        backoff = (backoff * 2).min(inner.config.reconnect_max_backoff);
    }
}

async fn run_summary_stream(
    inner: &Arc<LsCollectorInner>,
    stream: &mut companion_providers::LsSummaryStream,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<LsError> {
    // Phase 1: Multi-frame initial snapshot settle (300ms idle quiet, capped at 5s total).
    let already_settled = inner.state.lock().await.boot_settled;
    if !already_settled {
        let settle_deadline = Instant::now() + inner.config.snapshot_settle_max;
        loop {
            let now = Instant::now();
            let Some(remaining_cap) = settle_deadline.checked_duration_since(now) else {
                break;
            };
            let wait = inner.config.snapshot_settle_idle.min(remaining_cap);
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return None;
                    }
                }
                frame = tokio::time::timeout(wait, stream.next_delta()) => {
                    match frame {
                        Ok(Ok(Some(delta))) => {
                            // The boot snapshot queues no root repairs on purpose (historical
                            // rows are inert), so there is nothing to drain here.
                            let backfills = {
                                let mut guard = inner.state.lock().await;
                                let _ = guard.apply_boot_snapshot_frame(delta);
                                guard.take_pending_project_backfills()
                            };
                            spawn_project_backfills(inner, backfills);
                        }
                        Ok(Ok(None)) => {
                            inner.state.lock().await.boot_settled = true;
                            return None;
                        }
                        Ok(Err(err)) => {
                            return Some(err);
                        }
                        Err(_) => {
                            // Idle quiet window elapsed: all initial snapshot frames received.
                            break;
                        }
                    }
                }
            }
        }
        let has_dirty = {
            let mut guard = inner.state.lock().await;
            guard.boot_settled = true;
            !guard.dirty_cascades.is_empty()
        };
        if has_dirty {
            inner.dirty_notify.notify_one();
        }
    }

    // Phase 2: Live delta processing + debounced bounded step ingestion.
    let mut flush_tick = tokio::time::interval(SCHEDULER_TICK_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    return None;
                }
            }
            frame = stream.next_delta() => {
                match frame {
                    Ok(Some(delta)) => {
                        let (enqueued, backfills, root_repairs) = {
                            let mut guard = inner.state.lock().await;
                            let enqueued = guard.apply_live_delta(
                                delta,
                                inner.config.boot_new_cascade_grace_secs,
                                false,
                            );
                            (
                                enqueued,
                                guard.take_pending_project_backfills(),
                                guard.take_pending_root_repairs(),
                            )
                        };
                        spawn_project_backfills(inner, backfills);
                        spawn_root_repairs(inner, root_repairs);
                        if enqueued > 0 {
                            inner.dirty_notify.notify_one();
                        }
                    }
                    Ok(None) => return None,
                    Err(err) => return Some(err),
                }
            }
            _ = inner.dirty_notify.notified() => {
                take_and_spawn_dirty_flush(inner).await;
            }
            _ = flush_tick.tick() => {
                take_and_spawn_dirty_flush(inner).await;
            }
        }
    }
}

enum FallbackOutcome {
    Shutdown,
    CircuitTripped,
    Unauthenticated,
}

async fn run_fallback_poll_cycle(
    inner: &Arc<LsCollectorInner>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> FallbackOutcome {
    let mut flush_tick = tokio::time::interval(SCHEDULER_TICK_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if *shutdown_rx.borrow() {
            return FallbackOutcome::Shutdown;
        }

        match inner.client.get_all_cascade_trajectories(false).await {
            Ok(summaries) => {
                let delta = LsSummaryDelta {
                    updates: summaries,
                    deletes: Vec::new(),
                };
                let (enqueued, backfills, root_repairs) = {
                    let mut guard = inner.state.lock().await;
                    let enqueued = if !guard.boot_settled {
                        let enqueued = guard.apply_boot_snapshot_frame(delta);
                        guard.boot_settled = true;
                        enqueued
                    } else {
                        guard.apply_live_delta(
                            delta,
                            inner.config.boot_new_cascade_grace_secs,
                            true,
                        )
                    };
                    (
                        enqueued,
                        guard.take_pending_project_backfills(),
                        guard.take_pending_root_repairs(),
                    )
                };
                spawn_project_backfills(inner, backfills);
                spawn_root_repairs(inner, root_repairs);
                if enqueued > 0 {
                    inner.dirty_notify.notify_one();
                }
            }
            Err(err) => {
                let is_unauth = matches!(err, LsError::Unauthenticated { .. });
                let is_circuit = matches!(
                    err,
                    LsError::PermissionDenied { .. } | LsError::Unimplemented { .. }
                );
                handle_catalog_or_discovery_error(inner, &err).await;
                if is_unauth {
                    return FallbackOutcome::Unauthenticated;
                }
                if is_circuit {
                    return FallbackOutcome::CircuitTripped;
                }
            }
        }

        let next_poll = Instant::now() + inner.config.fallback_poll_interval;
        while let Some(remaining) = next_poll.checked_duration_since(Instant::now()) {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return FallbackOutcome::Shutdown;
                    }
                }
                _ = inner.dirty_notify.notified() => {
                    take_and_spawn_dirty_flush(inner).await;
                }
                _ = flush_tick.tick() => {
                    take_and_spawn_dirty_flush(inner).await;
                }
                _ = tokio::time::sleep(remaining) => {
                    break;
                }
            }
        }
    }
}
