use companion_core::{CodexRateLimitsSnapshot, OllamaQuotaRecord, OpenRouterKeyStatusRecord};
use companion_providers::OpenCodeGoUsageSnapshot;

use crate::ProxyState;
use crate::activity::TelemetryProvider;
use crate::stats::ProviderErrorSnapshot;

#[cfg(test)]
pub(crate) use super::collect::current_epoch_ms;
use super::collect::{BridgeSnapshot, collect_bridge_data};
use super::types::{
    AntigravityGroupStatus, MAX_MCP_TOOL_PAYLOAD_BYTES, MAX_PROVIDER_STATUS_VARIANTS,
    McpModelVariant, ProviderStatusArgs, ProviderStatusEntry, ProviderStatusOutput,
    RedactedAntigravitySubscription,
};
use super::variants::build_candidate_variants;

const QUOTA_STALE_AGE_MS: u64 = 300_000;

struct BaseStatusInput<'a> {
    ready: bool,
    quota_source: &'static str,
    headroom: String,
    in_flight: usize,
    recommended_max_concurrency: u32,
    err: &'a ProviderErrorSnapshot,
    observed_at_utc: Option<u64>,
    stale: bool,
    error: Option<String>,
}

fn base_status_entry(input: BaseStatusInput<'_>) -> ProviderStatusEntry {
    ProviderStatusEntry {
        ready: input.ready,
        quota_source: input.quota_source.to_string(),
        headroom: input.headroom,
        in_flight: input.in_flight,
        recommended_max_concurrency: input.recommended_max_concurrency,
        cooldown_until_utc: input.err.cooldown_until_utc,
        recent_429s: input.err.recent_429s,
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

fn headroom_from_pct(pct: u8) -> &'static str {
    if pct == 0 {
        "exhausted"
    } else if pct <= 5 {
        "critical"
    } else if pct <= 20 {
        "low"
    } else if pct <= 50 {
        "moderate"
    } else {
        "abundant"
    }
}

fn headroom_rank(h: &str) -> u8 {
    match h {
        "abundant" => 5,
        "moderate" => 4,
        "low" => 3,
        "critical" => 2,
        "reset_due_unverified" => 1,
        "unmetered_or_unknown" => 3,
        _ => 0, // "exhausted"
    }
}

fn parse_rfc3339_utc_secs(raw: Option<&str>) -> Option<u64> {
    let raw = raw?.trim();
    if raw.len() < 20 {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u32 = raw[5..7].parse().ok()?;
    let day: u32 = raw[8..10].parse().ok()?;
    let hour: u32 = raw[11..13].parse().ok()?;
    let minute: u32 = raw[14..16].parse().ok()?;
    let second: u32 = raw[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &raw[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if frac_len == 0 {
            return None;
        }
        rest = &after_dot[frac_len..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("z") {
        0
    } else if let Some(sign_rest) = rest.strip_prefix('+') {
        parse_hh_mm_offset(sign_rest)?
    } else {
        let sign_rest = rest.strip_prefix('-')?;
        -parse_hh_mm_offset(sign_rest)?
    };

    // Howard Hinnant's civil-from-days inverse (days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second)
        - offset_secs;
    u64::try_from(secs).ok()
}

fn parse_hh_mm_offset(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let hh: i64 = raw[0..2].parse().ok()?;
    let mm: i64 = raw[3..5].parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    Some(hh * 3_600 + mm * 60)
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
    in_flight: usize,
    err: &ProviderErrorSnapshot,
    _now_utc_s: u64,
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
            // Guardrail #16: weekly <= 0 forces 5h = 0 and disabled = true.
            if weekly_pct == Some(0) {
                if w5h_pct.is_some() {
                    w5h_pct = Some(0);
                }
                disabled = true;
            }
            let min_pct = match (w5h_pct, weekly_pct) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            let headroom = if disabled || min_pct == Some(0) {
                "exhausted"
            } else if let Some(p) = min_pct {
                headroom_from_pct(p)
            } else {
                "unmetered_or_unknown"
            };
            group_statuses.push(AntigravityGroupStatus {
                name: group.display_name.clone(),
                w5h_pct,
                weekly_pct,
                resets_5h_utc: b5h.and_then(|b| b.resets_at_ms.map(|ms| ms / 1_000)),
                resets_weekly_utc: bwk.and_then(|b| b.resets_at_ms.map(|ms| ms / 1_000)),
                headroom: headroom.to_string(),
                disabled,
            });
        }
    }

    let (quota_source, headroom, any_available) = if !group_statuses.is_empty() {
        let best = group_statuses
            .iter()
            .filter(|g| !g.disabled && g.headroom != "exhausted")
            .max_by_key(|g| headroom_rank(&g.headroom));
        match best {
            Some(g) => ("ls_rpc", g.headroom.clone(), true),
            None => ("ls_rpc", "exhausted".to_string(), false),
        }
    } else if has_builtin_models {
        ("unavailable", "unmetered_or_unknown".to_string(), true)
    } else {
        ("unavailable", "unmetered_or_unknown".to_string(), false)
    };

    let err_label = error_label_from_stats(err);
    let in_cooldown = err.cooldown_until_utc.is_some();
    let ready = any_available && !in_cooldown && err_label.as_deref() != Some("auth_failed");
    let rec_conc = if !ready {
        0
    } else if headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        4
    };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source,
        headroom,
        in_flight,
        recommended_max_concurrency: rec_conc,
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
    in_flight: usize,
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

    // Active exhaustion on any non-expired window takes precedence over reset_due_unverified.
    let five_active_exhausted =
        five.is_some_and(|w| w5h_pct == Some(0) && w.resets_at.is_none_or(|r| r >= now_utc_s));
    let week_active_exhausted =
        week.is_some_and(|w| weekly_pct == Some(0) && w.resets_at.is_none_or(|r| r >= now_utc_s));
    let any_active_exhausted = five_active_exhausted || week_active_exhausted;

    // Guardrail #3: reset_due_unverified when used_percent >= 95.0 and now_utc_s > resets_at,
    // only when no non-expired window is actively exhausted.
    let reset_due_unverified = !any_active_exhausted
        && [five, week].into_iter().flatten().any(|w| {
            w.used_percent >= 95.0 && w.resets_at.is_some_and(|resets| now_utc_s > resets)
        });

    // Guardrail #16: weekly == 0 forces w5h_pct = 0 when weekly is active (or not reset-due).
    if (week_active_exhausted || !reset_due_unverified)
        && weekly_pct == Some(0)
        && w5h_pct.is_some()
    {
        w5h_pct = Some(0);
    }

    let stale = reset_due_unverified
        || observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);

    let headroom = if any_active_exhausted {
        "exhausted".to_string()
    } else if reset_due_unverified {
        "reset_due_unverified".to_string()
    } else {
        match (w5h_pct, weekly_pct) {
            (Some(a), Some(b)) => headroom_from_pct(a.min(b)).to_string(),
            (Some(a), None) => headroom_from_pct(a).to_string(),
            (None, Some(b)) => headroom_from_pct(b).to_string(),
            (None, None) => "unmetered_or_unknown".to_string(),
        }
    };

    let quota_source = if five.is_some() || week.is_some() {
        "passive_header"
    } else {
        "unavailable"
    };
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if reset_due_unverified || headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        3
    };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source,
        headroom,
        in_flight,
        recommended_max_concurrency: rec_conc,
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
        0,
        &ProviderErrorSnapshot::default(),
        now_ms,
    )
}

pub fn build_opencode_go_status(
    authenticated: bool,
    snap: Option<&OpenCodeGoUsageSnapshot>,
    in_flight: usize,
    err: &ProviderErrorSnapshot,
    now_utc_s: u64,
) -> ProviderStatusEntry {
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

    // Active exhaustion on any non-expired window takes precedence over reset_due_unverified.
    let rolling_active_exhausted =
        w5h_pct == Some(0) && rolling_resets.is_none_or(|r| r >= now_utc_s);
    let weekly_active_exhausted =
        weekly_pct == Some(0) && weekly_resets.is_none_or(|r| r >= now_utc_s);
    let monthly_active_exhausted =
        monthly_pct == Some(0) && monthly_resets.is_none_or(|r| r >= now_utc_s);
    let any_active_exhausted =
        rolling_active_exhausted || weekly_active_exhausted || monthly_active_exhausted;

    let reset_due_unverified = !any_active_exhausted
        && [
            (rolling, rolling_resets),
            (weekly, weekly_resets),
            (monthly, monthly_resets),
        ]
        .into_iter()
        .any(|(w_opt, resets)| {
            w_opt.is_some_and(|w| w.percent >= 95) && resets.is_some_and(|r| now_utc_s > r)
        });

    if (weekly_active_exhausted || monthly_active_exhausted || !reset_due_unverified)
        && (weekly_pct == Some(0) || monthly_pct == Some(0))
        && w5h_pct.is_some()
    {
        w5h_pct = Some(0);
    }

    let min_pct = [w5h_pct, weekly_pct, monthly_pct]
        .into_iter()
        .flatten()
        .min();
    let headroom = if any_active_exhausted {
        "exhausted".to_string()
    } else if reset_due_unverified {
        "reset_due_unverified".to_string()
    } else if let Some(p) = min_pct {
        headroom_from_pct(p).to_string()
    } else {
        "unmetered_or_unknown".to_string()
    };

    let err_label = error_label_from_stats(err).or_else(|| {
        snap.filter(|s| s.last_failed && s.usage.is_some())
            .map(|_| "stale_cache".to_string())
    });
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if reset_due_unverified || headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        3
    };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if usage.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        headroom,
        in_flight,
        recommended_max_concurrency: rec_conc,
        err,
        observed_at_utc: snap.and_then(|s| s.observed_at_utc),
        stale: snap.is_some_and(|s| s.stale || reset_due_unverified),
        error: err_label,
    });
    entry.w5h_pct = w5h_pct;
    entry.weekly_pct = weekly_pct;
    entry.monthly_pct = monthly_pct;
    entry.resets_5h_utc = rolling_resets;
    entry.resets_weekly_utc = weekly_resets;
    entry
}

#[allow(clippy::too_many_arguments)]
pub fn build_openrouter_status(
    authenticated: bool,
    zdr_only: bool,
    zdr_verified: bool,
    has_free_model: bool,
    key_status: Option<&OpenRouterKeyStatusRecord>,
    catalog_fetched_at_ms: Option<u64>,
    in_flight: usize,
    err: &ProviderErrorSnapshot,
    now_ms: u64,
) -> ProviderStatusEntry {
    let is_free_tier = key_status.is_some_and(|k| k.is_free_tier);
    let limit_remaining_usd = key_status.and_then(|k| k.limit_remaining_usd);
    let limit_usd = key_status.and_then(|k| k.limit_usd);

    let headroom = if let Some(rem) = limit_remaining_usd {
        if rem <= 0.0 {
            "exhausted".to_string()
        } else if let Some(lim) = limit_usd.filter(|&l| l > 0.0) {
            let pct = ((rem / lim) * 100.0).clamp(0.0, 100.0).round() as u8;
            headroom_from_pct(pct.max(1)).to_string()
        } else if rem >= 5.0 {
            "abundant".to_string()
        } else if rem >= 1.0 {
            "moderate".to_string()
        } else if rem >= 0.2 {
            "low".to_string()
        } else {
            "critical".to_string()
        }
    } else {
        "unmetered_or_unknown".to_string()
    };

    let observed_ms = key_status
        .map(|k| k.fetched_at_ms)
        .filter(|&ms| ms > 0)
        .or(catalog_fetched_at_ms);
    let stale = observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && headroom != "exhausted";

    // Guardrail #7: free tier or :free models cap concurrency at 1.
    let rec_conc = if !ready {
        0
    } else if is_free_tier || has_free_model || headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        4
    };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if key_status.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        headroom,
        in_flight,
        recommended_max_concurrency: rec_conc,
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
    in_flight: usize,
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

    let headroom = if let Some(s) = snap {
        if let Some(inc) = s.included.as_ref().filter(|i| i.allowance_usd > 0.0) {
            if inc.balance_usd <= 0.0 {
                match purchased_balance_usd {
                    Some(p) if p >= 5.0 => "abundant".to_string(),
                    Some(p) if p >= 1.0 => "moderate".to_string(),
                    Some(p) if p > 0.0 => "low".to_string(),
                    _ => "exhausted".to_string(),
                }
            } else {
                let pct = ((inc.balance_usd / inc.allowance_usd) * 100.0)
                    .clamp(0.0, 100.0)
                    .round() as u8;
                headroom_from_pct(pct.max(1)).to_string()
            }
        } else if let Some(p) = purchased_balance_usd {
            if p <= 0.0 {
                "exhausted".to_string()
            } else if p >= 5.0 {
                "abundant".to_string()
            } else if p >= 1.0 {
                "moderate".to_string()
            } else {
                "low".to_string()
            }
        } else {
            let legacy_pct = [s.session.as_ref(), s.weekly.as_ref()]
                .into_iter()
                .flatten()
                .map(|w| w.remaining_fraction_pct())
                .min();
            match legacy_pct {
                Some(p) => headroom_from_pct(p).to_string(),
                None => "unmetered_or_unknown".to_string(),
            }
        }
    } else {
        "unmetered_or_unknown".to_string()
    };

    let observed_ms = record.and_then(|r| r.fetched_at_ms);
    let stale = observed_ms.is_none_or(|ms| now_ms < ms || (now_ms - ms) >= QUOTA_STALE_AGE_MS);
    let err_label = error_label_from_stats(err);
    let ready = authenticated
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed")
        && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        3
    };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if snap.is_some() {
            "polled"
        } else {
            "unavailable"
        },
        headroom,
        in_flight,
        recommended_max_concurrency: rec_conc,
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

trait LegacyQuotaPct {
    fn remaining_fraction_pct(&self) -> u8;
}

impl LegacyQuotaPct for companion_core::OllamaLegacyQuotaWindow {
    fn remaining_fraction_pct(&self) -> u8 {
        self.remaining_percent.clamp(0.0, 100.0).round() as u8
    }
}

pub fn build_ollama_local_status(
    enabled: bool,
    fetched_at_ms: Option<u64>,
    stale: bool,
    probe_failed: bool,
    in_flight: usize,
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
    // Guardrail #4: provider-wide recommended_max_concurrency = 1 across all local models when ready.
    let rec_conc = if ready { 1 } else { 0 };

    let mut entry = base_status_entry(BaseStatusInput {
        ready,
        quota_source: if enabled && fetched_at_ms.is_some() {
            "local_probe"
        } else {
            "unavailable"
        },
        headroom: "unmetered_or_unknown".to_string(),
        in_flight,
        recommended_max_concurrency: rec_conc,
        err,
        observed_at_utc: fetched_at_ms.map(|ms| ms / 1_000),
        stale: if enabled { stale } else { false },
        error: err_label,
    });
    entry.single_model_preferred = Some(true);
    entry
}

pub fn build_gemini_status(
    configured: bool,
    in_flight: usize,
    err: &ProviderErrorSnapshot,
) -> ProviderStatusEntry {
    let err_label = error_label_from_stats(err);
    let ready = configured
        && err.cooldown_until_utc.is_none()
        && err_label.as_deref() != Some("auth_failed");
    let rec_conc = if !ready { 0 } else { 4 };

    base_status_entry(BaseStatusInput {
        ready,
        quota_source: "unavailable",
        headroom: "unmetered_or_unknown".to_string(),
        in_flight,
        recommended_max_concurrency: rec_conc,
        err,
        observed_at_utc: None,
        stale: false,
        error: err_label,
    })
}

pub(crate) async fn execute_provider_status(
    state: &ProxyState,
    client_ls_address: Option<&str>,
    client_hook_active: bool,
    args: ProviderStatusArgs,
) -> ProviderStatusOutput {
    let data = collect_bridge_data(
        state,
        client_ls_address,
        client_hook_active,
        args.include_unconfigured,
    )
    .await;
    build_provider_status_output(data, &args)
}

/// Pure `provider_status` projection shared by the live `:24141` bridge and offline CLI fallback.
pub fn build_provider_status_output(
    data: BridgeSnapshot,
    args: &ProviderStatusArgs,
) -> ProviderStatusOutput {
    let mut candidates = build_candidate_variants(&data, false, None, false);
    let ls_hydrated = data.dispatch.ls_hydrated;

    candidates.retain(|c| {
        if !c.enabled
            || !c.supports_tools
            || c.training_opt_in
            || c.zdr_blocked
            || c.quota_exhausted
        {
            return false;
        }
        // CUJ 7 rule: filter non-callable ONLY when ls_hydrated == true.
        if ls_hydrated && !args.include_non_callable && !c.variant.callable_via_invoke_subagent {
            return false;
        }
        true
    });

    // Prioritize primary effort variants first so every ready provider fits in 24 variants,
    // then sort by provider readiness and provider order.
    candidates.sort_by(|a, b| {
        let a_ready = TelemetryProvider::from_str_name(&a.variant.provider)
            .is_some_and(|p| data.provider_ready[p.index()]);
        let b_ready = TelemetryProvider::from_str_name(&b.variant.provider)
            .is_some_and(|p| data.provider_ready[p.index()]);
        b.is_primary_effort
            .cmp(&a.is_primary_effort)
            .then_with(|| b_ready.cmp(&a_ready))
            .then_with(|| a.provider_order.cmp(&b.provider_order))
            .then_with(|| a.variant.id.cmp(&b.variant.id))
            .then_with(|| a.variant.effort.cmp(&b.variant.effort))
    });

    let total_candidates = candidates.len();
    let mut truncated = total_candidates.saturating_sub(MAX_PROVIDER_STATUS_VARIANTS);
    let variants: Vec<McpModelVariant> = candidates
        .into_iter()
        .take(MAX_PROVIDER_STATUS_VARIANTS)
        .map(|c| c.variant)
        .collect();

    let mut output = ProviderStatusOutput {
        dispatch: data.dispatch,
        providers: data.providers,
        variants,
        truncated_variants: (truncated > 0).then_some(truncated),
    };

    // Enforce <= 16 KiB total JSON cap.
    while serde_json::to_vec(&output)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
        > MAX_MCP_TOOL_PAYLOAD_BYTES
    {
        if output.variants.pop().is_some() {
            truncated = truncated.saturating_add(1);
            output.truncated_variants = Some(truncated);
        } else {
            break;
        }
    }

    output
}
