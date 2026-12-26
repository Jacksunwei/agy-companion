use companion_core::{CodexRateLimitsSnapshot, OllamaQuotaRecord, OpenRouterKeyStatusRecord};
use companion_providers::OpenCodeGoUsageSnapshot;

use crate::ProxyState;
use crate::stats::ProviderErrorSnapshot;

use super::collect::collect_providers;
#[cfg(test)]
pub(crate) use super::collect::current_epoch_ms;
use super::types::{
    AntigravityGroupStatus, ProviderStatusArgs, ProviderStatusEntry, ProviderStatusOutput,
    RedactedAntigravitySubscription,
};

const QUOTA_STALE_AGE_MS: u64 = 300_000;

struct BaseStatusInput<'a> {
    ready: bool,
    quota_source: &'static str,
    err: &'a ProviderErrorSnapshot,
    observed_at_utc: Option<u64>,
    stale: bool,
    error: Option<String>,
}

fn base_status_entry(input: BaseStatusInput<'_>) -> ProviderStatusEntry {
    ProviderStatusEntry {
        ready: input.ready,
        quota_source: input.quota_source.to_string(),
        cooldown_until_utc: input.err.cooldown_until_utc,
        observed_at_utc: input.observed_at_utc,
        stale: input.stale,
        error: input.error,
        tier: None,
        groups: None,
        plan: None,
        w5h_pct: None,
        weekly_pct: None,
        monthly_pct: None,
        resets_5h_utc: None,
        resets_weekly_utc: None,
        zdr_only: None,
        zdr_verified: None,
        is_free_tier: None,
        limit_remaining_usd: None,
        rate_limit_requests: None,
        rate_limit_interval: None,
        free_model_daily_requests: None,
        included_remaining_usd: None,
        purchased_balance_usd: None,
        plan_tier: None,
        single_model_preferred: None,
    }
}

fn parse_rfc3339_utc_secs(raw: Option<&str>) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(raw?.trim()).ok()?;
    u64::try_from(parsed.timestamp()).ok()
}

fn error_label_from_stats(err: &ProviderErrorSnapshot) -> Option<String> {
    match err.last_error_status {
        Some(401 | 403) => Some("auth_failed".to_string()),
        Some(429) if err.cooldown_until_utc.is_some() => Some("rate_limited".to_string()),
        Some(s) if s >= 500 => Some("unreachable".to_string()),
        _ => None,
    }
}

pub(crate) fn build_antigravity_status(
    sub: Option<&RedactedAntigravitySubscription>,
    has_builtin_models: bool,
    err: &ProviderErrorSnapshot,
) -> ProviderStatusEntry {
    let mut tier: Option<String> = None;
    let mut group_statuses = Vec::new();

    if let Some(sub) = sub {
        tier = Some(sub.tier_name.clone());
        for group in &sub.groups {
            let b5h = group.buckets.iter().find(|b| b.window == "5h");
            let bwk = group.buckets.iter().find(|b| b.window == "weekly");
            let mut w5h_pct =
                b5h.map(|b| (b.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u8);
            let weekly_pct =
                bwk.map(|b| (b.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u8);
            let mut disabled = b5h.is_some_and(|b| b.disabled) || bwk.is_some_and(|b| b.disabled);
            // Weekly == 0 disables the group even if 5h still shows remaining capacity.
            if weekly_pct == Some(0) {
                if w5h_pct.is_some() {
                    w5h_pct = Some(0);
                }
                disabled = true;
            }
            group_statuses.push(AntigravityGroupStatus {
                name: group.display_name.clone(),
                w5h_pct,
                weekly_pct,
                resets_5h_utc: b5h.and_then(|b| b.resets_at_ms.map(|ms| ms / 1_000)),
                resets_weekly_utc: bwk.and_then(|b| b.resets_at_ms.map(|ms| ms / 1_000)),
                disabled,
            });
        }
    }

    let (quota_source, any_available) = if !group_statuses.is_empty() {
        let ok = group_statuses
            .iter()
            .any(|g| !g.disabled && g.w5h_pct != Some(0) && g.weekly_pct != Some(0));
        ("ls_rpc", ok)
    } else {
        ("unavailable", has_builtin_models)
    };

    let err_label = error_label_from_stats(err);
    let ready = any_available
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed");

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source,
        err,
        observed_at_utc: None,
        stale: false,
        error: err_label,
    });
    entry.tier = tier;
    entry.groups = if group_statuses.is_empty() {
        None
    } else {
        Some(group_statuses)
    };
    entry
}

pub fn build_codex_status(
    authenticated: bool,
    plan: Option<String>,
    limits: Option<&CodexRateLimitsSnapshot>,
    err: &ProviderErrorSnapshot,
    now_ms: u64,
) -> ProviderStatusEntry {
    let now_utc_s = now_ms / 1_000;
    let five = limits.and_then(|l| l.five_hour);
    let week = limits.and_then(|l| l.weekly);
    let observed_ms = [
        five.map(|w| w.observed_at_ms),
        week.map(|w| w.observed_at_ms),
    ]
    .into_iter()
    .flatten()
    .max();

    let mut w5h_pct = five.map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8);
    let weekly_pct = week.map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8);

    let five_active_exhausted =
        five.is_some_and(|w| w5h_pct == Some(0) && w.resets_at.is_none_or(|r| r >= now_utc_s));
    let week_active_exhausted =
        week.is_some_and(|w| weekly_pct == Some(0) && w.resets_at.is_none_or(|r| r >= now_utc_s));
    let any_active_exhausted = five_active_exhausted || week_active_exhausted;

    // Passive headers stop updating past resets_at; keep ready = true as stale so callers can probe.
    let reset_due = !any_active_exhausted
        && [five, week].into_iter().flatten().any(|w| {
            w.used_percent >= 95.0 && w.resets_at.is_some_and(|resets| now_utc_s > resets)
        });

    if (week_active_exhausted || !reset_due) && weekly_pct == Some(0) && w5h_pct.is_some() {
        w5h_pct = Some(0);
    }

    let stale = reset_due
        || observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);
    let quota_source = if five.is_some() || week.is_some() {
        "passive_header"
    } else {
        "unavailable"
    };
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && !any_active_exhausted;

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source,
        err,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: if authenticated { stale } else { false },
        error: err_label,
    });
    entry.plan = plan;
    entry.w5h_pct = w5h_pct;
    entry.weekly_pct = weekly_pct;
    entry.resets_5h_utc = five.and_then(|w| w.resets_at);
    entry.resets_weekly_utc = week.and_then(|w| w.resets_at);
    entry
}

#[cfg(test)]
pub(crate) fn build_codex_status_for_test(
    authenticated: bool,
    plan: Option<String>,
    limits: Option<&CodexRateLimitsSnapshot>,
    now_ms: u64,
) -> ProviderStatusEntry {
    build_codex_status(
        authenticated,
        plan,
        limits,
        &ProviderErrorSnapshot::default(),
        now_ms,
    )
}

pub fn build_opencode_go_status(
    authenticated: bool,
    snap: Option<&OpenCodeGoUsageSnapshot>,
    err: &ProviderErrorSnapshot,
    now_utc_s: u64,
) -> ProviderStatusEntry {
    let snap = if authenticated { snap } else { None };
    let usage = snap.and_then(|s| s.usage.as_ref());
    let rolling = usage.and_then(|u| u.rolling.as_ref());
    let weekly = usage.and_then(|u| u.weekly.as_ref());
    let monthly = usage.and_then(|u| u.monthly.as_ref());

    let mut w5h_pct = rolling.map(|w| 100u8.saturating_sub(w.percent));
    let weekly_pct = weekly.map(|w| 100u8.saturating_sub(w.percent));
    let monthly_pct = monthly.map(|w| 100u8.saturating_sub(w.percent));

    let rolling_resets = rolling.and_then(|w| parse_rfc3339_utc_secs(w.resets_at.as_deref()));
    let weekly_resets = weekly.and_then(|w| parse_rfc3339_utc_secs(w.resets_at.as_deref()));
    let monthly_resets = monthly.and_then(|w| parse_rfc3339_utc_secs(w.resets_at.as_deref()));

    let rolling_active_exhausted =
        w5h_pct == Some(0) && rolling_resets.is_none_or(|r| r >= now_utc_s);
    let weekly_active_exhausted =
        weekly_pct == Some(0) && weekly_resets.is_none_or(|r| r >= now_utc_s);
    let monthly_active_exhausted =
        monthly_pct == Some(0) && monthly_resets.is_none_or(|r| r >= now_utc_s);
    let any_active_exhausted =
        rolling_active_exhausted || weekly_active_exhausted || monthly_active_exhausted;

    let reset_due = !any_active_exhausted
        && [
            (rolling, rolling_resets),
            (weekly, weekly_resets),
            (monthly, monthly_resets),
        ]
        .into_iter()
        .any(|(w_opt, resets)| {
            w_opt.is_some_and(|w| w.percent >= 95) && resets.is_some_and(|r| now_utc_s > r)
        });

    if (weekly_active_exhausted || monthly_active_exhausted || !reset_due)
        && (weekly_pct == Some(0) || monthly_pct == Some(0))
        && w5h_pct.is_some()
    {
        w5h_pct = Some(0);
    }

    let err_label = error_label_from_stats(err).or_else(|| {
        snap.filter(|s| s.last_failed && s.usage.is_some())
            .map(|_| "stale_cache".to_string())
    });
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && !any_active_exhausted;

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if usage.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        err,
        observed_at_utc: snap.and_then(|s| s.observed_at_utc),
        stale: snap.is_some_and(|s| s.stale || reset_due),
        error: err_label,
    });
    entry.w5h_pct = w5h_pct;
    entry.weekly_pct = weekly_pct;
    entry.monthly_pct = monthly_pct;
    entry.resets_5h_utc = rolling_resets;
    entry.resets_weekly_utc = weekly_resets;
    entry
}

pub fn build_openrouter_status(
    authenticated: bool,
    zdr_only: bool,
    zdr_verified: bool,
    key_status: Option<&OpenRouterKeyStatusRecord>,
    catalog_fetched_at_ms: Option<u64>,
    err: &ProviderErrorSnapshot,
    now_ms: u64,
) -> ProviderStatusEntry {
    let is_free_tier = key_status.is_some_and(|k| k.is_free_tier);
    let limit_remaining_usd = key_status.and_then(|k| k.limit_remaining_usd);
    let exhausted = limit_remaining_usd.is_some_and(|rem| rem <= 0.0);

    let observed_ms = key_status
        .map(|k| k.fetched_at_ms)
        .filter(|&ms| ms > 0)
        .or(catalog_fetched_at_ms);
    let has_poll_error = key_status.is_some_and(|k| k.last_error.is_some());
    let stale = has_poll_error
        || observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && !exhausted;

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if key_status.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        err,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: if authenticated { stale } else { false },
        error: err_label,
    });
    entry.zdr_only = Some(zdr_only);
    entry.zdr_verified = Some(zdr_verified);
    entry.is_free_tier = Some(is_free_tier);
    entry.limit_remaining_usd = limit_remaining_usd;
    entry.rate_limit_requests = key_status.and_then(|k| k.rate_limit_requests);
    entry.rate_limit_interval = key_status.and_then(|k| k.rate_limit_interval.clone());
    entry.free_model_daily_requests = key_status.and_then(|k| k.free_model_daily_requests);
    entry
}

pub fn build_ollama_status(
    authenticated: bool,
    record: Option<&OllamaQuotaRecord>,
    err: &ProviderErrorSnapshot,
    now_ms: u64,
) -> ProviderStatusEntry {
    let snap = record.and_then(|r| r.snapshot.as_ref());
    let included_remaining_usd = snap
        .and_then(|s| s.included.as_ref())
        .map(|i| i.balance_usd.max(0.0));
    let purchased_balance_usd = snap
        .and_then(|s| s.purchased_balance_usd)
        .map(|p| p.max(0.0));
    let plan_tier = snap.and_then(|s| s.plan_tier.clone());

    let exhausted = if let Some(s) = snap {
        if let Some(inc) = s.included.as_ref().filter(|i| i.allowance_usd > 0.0) {
            inc.balance_usd <= 0.0 && purchased_balance_usd.is_none_or(|p| p <= 0.0)
        } else if let Some(p) = purchased_balance_usd {
            p <= 0.0
        } else {
            [s.session.as_ref(), s.weekly.as_ref()]
                .into_iter()
                .flatten()
                .any(|w| w.remaining_percent <= 0.0)
        }
    } else {
        false
    };

    let observed_ms = record.and_then(|r| r.fetched_at_ms);
    let has_poll_error = record.is_some_and(|r| r.last_error.is_some());
    let stale = has_poll_error
        || observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && !exhausted;

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if snap.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        err,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: if authenticated { stale } else { false },
        error: err_label,
    });
    entry.included_remaining_usd = included_remaining_usd;
    entry.purchased_balance_usd = purchased_balance_usd;
    entry.plan_tier = plan_tier;
    entry
}

pub fn build_ollama_local_status(
    enabled: bool,
    fetched_at_ms: Option<u64>,
    stale: bool,
    probe_failed: bool,
    err: &ProviderErrorSnapshot,
) -> ProviderStatusEntry {
    let err_label = error_label_from_stats(err).or_else(|| {
        if enabled && probe_failed && fetched_at_ms.is_none() {
            Some("unreachable".to_string())
        } else {
            None
        }
    });
    let ready =
        enabled && err.cooldown_until_utc.is_none() && err_label.as_deref() != Some("unreachable");

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if enabled && fetched_at_ms.is_some() {
            "local_probe"
        } else {
            "unavailable"
        },
        err,
        observed_at_utc: fetched_at_ms.map(|ms| ms / 1_000),
        stale: if enabled { stale } else { false },
        error: err_label,
    });
    entry.single_model_preferred = Some(true);
    entry
}

pub fn build_gemini_status(configured: bool, err: &ProviderErrorSnapshot) -> ProviderStatusEntry {
    let err_label = error_label_from_stats(err);
    let ready = configured
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed");

    base_status_entry(BaseStatusInput {
        ready,
        quota_source: "unavailable",
        err,
        observed_at_utc: None,
        stale: false,
        error: err_label,
    })
}

pub(crate) async fn execute_provider_status(
    state: &ProxyState,
    client_ls_address: Option<&str>,
    args: ProviderStatusArgs,
) -> ProviderStatusOutput {
    let providers = collect_providers(state, client_ls_address, args.include_unconfigured).await;
    ProviderStatusOutput { providers }
}
