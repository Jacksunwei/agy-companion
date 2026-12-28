use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use companion_core::{
    CloudCodeStatsSnapshot, GeminiUsageMetadata, MAX_RECENT_CALLS, MAX_SESSION_MODELS,
    ModelSessionStats, RecentCallSnapshot, StatsSnapshot, UsageStatsSnapshot,
};

use crate::activity::TelemetryProvider;

const MAX_TRACKED_MODELS: usize = 128;
const MAX_TRACKED_SESSIONS: usize = 64;
const TRANSIENT_ERROR_TTL_MS: u64 = 60_000;
const BACKWARD_CLOCK_TOLERANCE_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderErrorSnapshot {
    pub(crate) cooldown_until_utc: Option<u64>,
    pub(crate) last_error_status: Option<u16>,
}

#[derive(Debug, Default)]
struct ProviderErrorEntry {
    cooldown_until_ms: Option<u64>,
    last_error_status: Option<u16>,
    last_error_at_ms: Option<u64>,
}

impl ProviderErrorEntry {
    fn record_error_at(&mut self, status: u16, retry_after_ms: Option<u64>, now_ms: u64) {
        if status == 429 {
            let delay_ms = retry_after_ms.unwrap_or(15_000).clamp(1_000, 300_000);
            let until = now_ms.saturating_add(delay_ms);
            self.cooldown_until_ms = Some(
                self.cooldown_until_ms
                    .map_or(until, |existing| existing.max(until)),
            );
            self.last_error_status = Some(429);
            self.last_error_at_ms = Some(now_ms);
        } else if status >= 500 {
            self.last_error_status = Some(status);
            self.last_error_at_ms = Some(now_ms);
            if let Some(ra_ms) = retry_after_ms {
                let delay_ms = ra_ms.clamp(1_000, 60_000);
                let until = now_ms.saturating_add(delay_ms);
                self.cooldown_until_ms = Some(
                    self.cooldown_until_ms
                        .map_or(until, |existing| existing.max(until)),
                );
            }
        } else if matches!(status, 401 | 403) {
            self.last_error_status = Some(status);
            self.last_error_at_ms = Some(now_ms);
        }
    }

    fn record_success(&mut self) {
        self.cooldown_until_ms = None;
        self.last_error_status = None;
        self.last_error_at_ms = None;
    }

    fn snapshot_at(&mut self, now_ms: u64) -> ProviderErrorSnapshot {
        if let Some(until) = self.cooldown_until_ms
            && (until <= now_ms || until > now_ms.saturating_add(360_000))
        {
            self.cooldown_until_ms = None;
        }
        if self.cooldown_until_ms.is_none()
            && self.last_error_at_ms.is_none_or(|at| {
                at > now_ms.saturating_add(BACKWARD_CLOCK_TOLERANCE_MS)
                    || now_ms.saturating_sub(at) >= TRANSIENT_ERROR_TTL_MS
            })
        {
            self.last_error_status = None;
            self.last_error_at_ms = None;
        }
        ProviderErrorSnapshot {
            cooldown_until_utc: self.cooldown_until_ms.map(|ms| ms.div_ceil(1_000)),
            last_error_status: self.last_error_status,
        }
    }
}

#[derive(Debug, Default)]
struct ProviderErrorTracker {
    entries: [ProviderErrorEntry; TelemetryProvider::COUNT],
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[derive(Debug, Default)]
struct StatsBucket {
    requests: u64,
    prompt_tokens: u64,
    cached_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    recent_calls: VecDeque<RecentCallSnapshot>,
    by_model: HashMap<(String, String, String), ModelSessionStats>,
    seen_models: HashSet<(String, String)>,
}

impl StatsBucket {
    #[allow(clippy::too_many_arguments)]
    fn record_call(
        &mut self,
        provider: &str,
        source: &str,
        model: &str,
        usage: &GeminiUsageMetadata,
        cache_write_tokens: u64,
        latency_ms: u64,
        timestamp_ms: u64,
    ) {
        self.requests = self.requests.saturating_add(1);
        self.prompt_tokens = self.prompt_tokens.saturating_add(usage.prompt_token_count);
        self.cached_tokens = self
            .cached_tokens
            .saturating_add(usage.cached_content_token_count);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(cache_write_tokens);
        self.output_tokens = self
            .output_tokens
            .saturating_add(usage.candidates_token_count);
        self.reasoning_tokens = self
            .reasoning_tokens
            .saturating_add(usage.thoughts_token_count);

        let seen_key = (provider.to_string(), model.to_string());
        let has_prior = self.seen_models.contains(&seen_key);
        let (cold_start, cache_break) = if !has_prior {
            (usage.cached_content_token_count == 0, false)
        } else {
            (
                false,
                usage.prompt_token_count > 0 && usage.cached_content_token_count == 0,
            )
        };
        if !has_prior && self.seen_models.len() < MAX_TRACKED_MODELS {
            self.seen_models.insert(seen_key);
        }

        if self.recent_calls.len() >= MAX_RECENT_CALLS {
            self.recent_calls.pop_front();
        }
        self.recent_calls.push_back(RecentCallSnapshot {
            timestamp_ms,
            provider: provider.to_string(),
            source: source.to_string(),
            model: model.to_string(),
            input_tokens: usage.prompt_token_count,
            cached_tokens: usage.cached_content_token_count,
            cache_write_tokens,
            output_tokens: usage.candidates_token_count,
            reasoning_tokens: usage.thoughts_token_count,
            latency_ms,
            cold_start,
            cache_break,
        });

        let model_key = (provider.to_string(), source.to_string(), model.to_string());
        if let Some(entry) = self.by_model.get_mut(&model_key) {
            entry.requests = entry.requests.saturating_add(1);
            entry.input_tokens = entry.input_tokens.saturating_add(usage.prompt_token_count);
            entry.cached_tokens = entry
                .cached_tokens
                .saturating_add(usage.cached_content_token_count);
            entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(cache_write_tokens);
            entry.output_tokens = entry
                .output_tokens
                .saturating_add(usage.candidates_token_count);
            entry.reasoning_tokens = entry
                .reasoning_tokens
                .saturating_add(usage.thoughts_token_count);
            entry.total_latency_ms = entry.total_latency_ms.saturating_add(latency_ms);
        } else {
            if self.by_model.len() >= MAX_TRACKED_MODELS
                && let Some(evict_key) = self
                    .by_model
                    .iter()
                    .min_by_key(|(_, v)| (v.input_tokens, v.requests))
                    .map(|(k, _)| k.clone())
            {
                self.by_model.remove(&evict_key);
            }
            self.by_model.insert(
                model_key,
                ModelSessionStats {
                    provider: provider.to_string(),
                    source: source.to_string(),
                    model: model.to_string(),
                    model_display_name: None,
                    requests: 1,
                    input_tokens: usage.prompt_token_count,
                    cached_tokens: usage.cached_content_token_count,
                    cache_write_tokens,
                    output_tokens: usage.candidates_token_count,
                    reasoning_tokens: usage.thoughts_token_count,
                    total_latency_ms: latency_ms,
                    subagent: None,
                },
            );
        }
    }

    fn to_usage_and_rows(
        &self,
    ) -> (
        UsageStatsSnapshot,
        Vec<RecentCallSnapshot>,
        Vec<ModelSessionStats>,
    ) {
        let cache_hit_ratio = if self.prompt_tokens > 0 {
            self.cached_tokens as f64 / self.prompt_tokens as f64
        } else {
            0.0
        };
        let recent_calls: Vec<RecentCallSnapshot> = self.recent_calls.iter().cloned().collect();
        let mut by_model: Vec<ModelSessionStats> = self.by_model.values().cloned().collect();
        by_model.sort_by(|a, b| {
            b.input_tokens
                .cmp(&a.input_tokens)
                .then_with(|| b.requests.cmp(&a.requests))
                .then_with(|| a.model.cmp(&b.model))
                .then_with(|| a.provider.cmp(&b.provider))
                .then_with(|| a.source.cmp(&b.source))
        });
        by_model.truncate(MAX_SESSION_MODELS);
        (
            UsageStatsSnapshot {
                requests: self.requests,
                prompt_tokens: self.prompt_tokens,
                cached_tokens: self.cached_tokens,
                cache_write_tokens: self.cache_write_tokens,
                output_tokens: self.output_tokens,
                reasoning_tokens: self.reasoning_tokens,
                cache_hit_ratio,
            },
            recent_calls,
            by_model,
        )
    }
}

#[derive(Debug, Default)]
struct StatsState {
    global: StatsBucket,
    sessions: HashMap<String, (u64, StatsBucket)>,
    active_conversation_id: Option<String>,
    touch_seq: u64,
    last_catalog_refresh_at_ms: Option<u64>,
    last_catalog_included_proxy_models: Option<bool>,
}

#[derive(Debug, Default)]
pub struct ProxyStats {
    state: Mutex<StatsState>,
    errors: Mutex<ProviderErrorTracker>,
}

impl ProxyStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, usage: &GeminiUsageMetadata) {
        self.record_call("gemini", "proxy", "unknown", usage, 0);
    }

    pub fn record_call(
        &self,
        provider: &str,
        source: &str,
        model: &str,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
    ) {
        self.record_call_for_session(provider, source, model, usage, latency_ms, None);
    }

    pub fn record_call_for_session(
        &self,
        provider: &str,
        source: &str,
        model: &str,
        usage: &GeminiUsageMetadata,
        latency_ms: u64,
        conversation_id: Option<&str>,
    ) {
        self.record_call_for_session_with_cache_write(
            provider,
            source,
            model,
            usage,
            0,
            latency_ms,
            conversation_id,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_call_for_session_with_cache_write(
        &self,
        provider: &str,
        source: &str,
        model: &str,
        usage: &GeminiUsageMetadata,
        cache_write_tokens: u64,
        latency_ms: u64,
        conversation_id: Option<&str>,
    ) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let model = companion_core::canonicalize_usage_model_for_provider(provider, model);
        let timestamp_ms = unix_timestamp_ms();
        s.global.record_call(
            provider,
            source,
            &model,
            usage,
            cache_write_tokens,
            latency_ms,
            timestamp_ms,
        );

        let sanitized_conv = conversation_id.and_then(crate::session::sanitize_conversation_id);
        s.active_conversation_id = sanitized_conv.clone();
        if let Some(conv_id) = sanitized_conv {
            s.touch_seq = s.touch_seq.saturating_add(1);
            let seq = s.touch_seq;
            if let Some((last_seq, bucket)) = s.sessions.get_mut(&conv_id) {
                *last_seq = seq;
                bucket.record_call(
                    provider,
                    source,
                    &model,
                    usage,
                    cache_write_tokens,
                    latency_ms,
                    timestamp_ms,
                );
            } else {
                if s.sessions.len() >= MAX_TRACKED_SESSIONS
                    && let Some(evict_id) = s
                        .sessions
                        .iter()
                        .min_by_key(|(_, (last_seq, _))| *last_seq)
                        .map(|(k, _)| k.clone())
                {
                    s.sessions.remove(&evict_id);
                }
                let mut bucket = StatsBucket::default();
                bucket.record_call(
                    provider,
                    source,
                    &model,
                    usage,
                    cache_write_tokens,
                    latency_ms,
                    timestamp_ms,
                );
                s.sessions.insert(conv_id, (seq, bucket));
            }
        }
        drop(s);

        if let Some(tp) = TelemetryProvider::from_str_name(provider) {
            let mut errors = self.errors.lock().unwrap_or_else(|e| e.into_inner());
            errors.entries[tp.index()].record_success();
        }
    }

    pub fn record_provider_error(
        &self,
        provider: TelemetryProvider,
        status: u16,
        retry_after_ms: Option<u64>,
    ) {
        self.record_provider_error_at(provider, status, retry_after_ms, unix_timestamp_ms());
    }

    pub(crate) fn record_provider_error_at(
        &self,
        provider: TelemetryProvider,
        status: u16,
        retry_after_ms: Option<u64>,
        now_ms: u64,
    ) {
        let mut errors = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        errors.entries[provider.index()].record_error_at(status, retry_after_ms, now_ms);
    }

    #[cfg(test)]
    pub(crate) fn provider_error_snapshot(
        &self,
        provider: TelemetryProvider,
    ) -> ProviderErrorSnapshot {
        self.provider_error_snapshot_at(provider, unix_timestamp_ms())
    }

    pub(crate) fn provider_error_snapshot_at(
        &self,
        provider: TelemetryProvider,
        now_ms: u64,
    ) -> ProviderErrorSnapshot {
        let mut errors = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        errors.entries[provider.index()].snapshot_at(now_ms)
    }

    pub fn record_catalog_refresh(&self, timestamp_ms: u64, included_proxy_models: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.last_catalog_refresh_at_ms = Some(timestamp_ms);
        s.last_catalog_included_proxy_models = Some(included_proxy_models);
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        self.snapshot_with_cloudcode_and_rss("auto", None, None)
    }

    pub fn snapshot_with_cloudcode(
        &self,
        cloudcode_mode: &str,
        cloudcode_resolved_upstream: Option<String>,
    ) -> StatsSnapshot {
        self.snapshot_with_cloudcode_and_rss(cloudcode_mode, cloudcode_resolved_upstream, None)
    }

    pub fn snapshot_with_cloudcode_and_rss(
        &self,
        cloudcode_mode: &str,
        cloudcode_resolved_upstream: Option<String>,
        proxy_rss_bytes: Option<u64>,
    ) -> StatsSnapshot {
        self.snapshot_for_session(
            None,
            cloudcode_mode,
            cloudcode_resolved_upstream,
            proxy_rss_bytes,
        )
    }

    pub fn snapshot_for_session(
        &self,
        conversation_id: Option<&str>,
        cloudcode_mode: &str,
        cloudcode_resolved_upstream: Option<String>,
        proxy_rss_bytes: Option<u64>,
    ) -> StatsSnapshot {
        self.snapshot_for_scope(
            conversation_id,
            None,
            cloudcode_mode,
            cloudcode_resolved_upstream,
            proxy_rss_bytes,
        )
    }

    pub fn snapshot_for_scope(
        &self,
        conversation_id: Option<&str>,
        scope: Option<&str>,
        cloudcode_mode: &str,
        cloudcode_resolved_upstream: Option<String>,
        proxy_rss_bytes: Option<u64>,
    ) -> StatsSnapshot {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (usage, recent_calls, by_model) = if let Some(conv_raw) = conversation_id {
            match crate::session::sanitize_conversation_id(conv_raw) {
                Some(conv_id) => match s.sessions.get(&conv_id) {
                    Some((_, bucket)) => bucket.to_usage_and_rows(),
                    None => (UsageStatsSnapshot::default(), Vec::new(), Vec::new()),
                },
                None => s.global.to_usage_and_rows(),
            }
        } else if scope == Some("active") {
            match s.active_conversation_id.as_deref() {
                Some(active_cid) => match s.sessions.get(active_cid) {
                    Some((_, bucket)) => bucket.to_usage_and_rows(),
                    None => (UsageStatsSnapshot::default(), Vec::new(), Vec::new()),
                },
                None => s.global.to_usage_and_rows(),
            }
        } else {
            s.global.to_usage_and_rows()
        };

        StatsSnapshot {
            usage,
            cloudcode: CloudCodeStatsSnapshot {
                mode: cloudcode_mode.to_string(),
                resolved_upstream: cloudcode_resolved_upstream,
                last_catalog_refresh_at_ms: s.last_catalog_refresh_at_ms,
                last_catalog_included_proxy_models: s.last_catalog_included_proxy_models,
            },
            proxy_rss_bytes,
            max_context_tokens: None,
            recent_calls,
            by_model,
            active_conversation_id: s.active_conversation_id.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
