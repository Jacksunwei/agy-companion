use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Timelike};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row, params};

use super::sqlite::{
    SQLITE_BUSY_TIMEOUT_MS, check_schema_version, db_error, read_user_version_with_busy_retry,
    sqlite_i64_to_u64, validate_sqlite_paths,
};
use super::{
    USAGE_DB_FILENAME, UsageBreakdownRow, UsageBucket, UsageProjectModelRow, UsageRange,
    UsageSummary, canonicalize_usage_model_for_provider, is_agy_project_key,
    is_custom_provider_key, local_midnight_to_utc,
};
use crate::config::CoreError;
use crate::fs_safe;

const MAX_BREAKDOWN_MODELS: usize = 64;
const MAX_BREAKDOWN_PROVIDERS: usize = 32;
const MAX_BREAKDOWN_PROJECTS: usize = 64;
const MAX_BREAKDOWN_PROJECT_MODELS: usize = 512;

fn avg_f64_to_u64(val: f64) -> u64 {
    if !val.is_finite() || val <= 0.0 {
        0
    } else if val >= u64::MAX as f64 {
        u64::MAX
    } else {
        val.round() as u64
    }
}

fn until_utc_at<Tz: TimeZone>(now: &DateTime<Tz>) -> String {
    let today = now.date_naive();
    let next_day = today.succ_opt().unwrap_or(today);
    local_midnight_to_utc(&now.timezone(), next_day).to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[inline]
fn parse_2_digits(hi: u8, lo: u8) -> Option<u32> {
    if hi.is_ascii_digit() && lo.is_ascii_digit() {
        Some(u32::from(hi - b'0') * 10 + u32::from(lo - b'0'))
    } else {
        None
    }
}

#[inline]
fn parse_4_digits(bytes: &[u8]) -> Option<i32> {
    if bytes.len() >= 4 && bytes[..4].iter().all(u8::is_ascii_digit) {
        Some(
            i32::from(bytes[0] - b'0') * 1000
                + i32::from(bytes[1] - b'0') * 100
                + i32::from(bytes[2] - b'0') * 10
                + i32::from(bytes[3] - b'0'),
        )
    } else {
        None
    }
}

/// Exact Rust byte + proleptic Gregorian validator matching SQL `WINDOW_FILTER_SQL`:
/// `YYYY-MM-DDTHH:MM:SS*` where `HH` is `00..=23`, `MM` is `00..=59`, `SS` is `00..=59`,
/// and `YYYY-MM-DD` is a valid Gregorian calendar date.
#[inline]
fn parse_utc_timestamp(bytes: &[u8]) -> Option<NaiveDateTime> {
    if bytes.len() < 19 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = parse_4_digits(&bytes[0..4])?;
    let month = parse_2_digits(bytes[5], bytes[6])?;
    let day = parse_2_digits(bytes[8], bytes[9])?;
    let hour = parse_2_digits(bytes[11], bytes[12])?;
    let minute = parse_2_digits(bytes[14], bytes[15])?;
    let second = parse_2_digits(bytes[17], bytes[18])?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)
}

#[inline]
fn invalid_column_type(row: &Row<'_>, idx: usize, other: ValueRef<'_>) -> rusqlite::Error {
    let name = row.as_ref().column_name(idx).unwrap_or("").to_string();
    rusqlite::Error::InvalidColumnType(idx, name, other.data_type())
}

#[inline]
fn required_text<'a>(row: &'a Row<'_>, idx: usize) -> rusqlite::Result<&'a str> {
    match row.get_ref(idx)? {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                idx,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        }),
        other => Err(invalid_column_type(row, idx, other)),
    }
}

#[inline]
fn optional_text<'a>(row: &'a Row<'_>, idx: usize) -> rusqlite::Result<Option<&'a str>> {
    match row.get_ref(idx)? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).map(Some).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                idx,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        }),
        other => Err(invalid_column_type(row, idx, other)),
    }
}

#[inline]
fn optional_u64(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<u64>> {
    match row.get_ref(idx)? {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(val) => Ok(Some(sqlite_i64_to_u64(val))),
        other => Err(invalid_column_type(row, idx, other)),
    }
}

struct StringInterner {
    strings: Vec<String>,
    index: HashMap<String, u32>,
}

impl StringInterner {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            index: HashMap::new(),
        }
    }

    #[inline]
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.index.get(s) {
            return id;
        }
        let id = u32::try_from(self.strings.len()).unwrap_or(u32::MAX);
        let owned = s.to_owned();
        self.strings.push(owned.clone());
        self.index.insert(owned, id);
        id
    }

    #[inline]
    fn resolve(&self, id: u32) -> &str {
        self.strings
            .get(id as usize)
            .map(String::as_str)
            .unwrap_or("")
    }
}

#[derive(Clone, Copy)]
struct RowMetrics {
    input_tokens: u64,
    cached_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    latency_ms: Option<u64>,
}

#[derive(Default)]
struct AggCounters {
    requests: u64,
    input_tokens: u64,
    cached_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    latency_sum: u128,
    latency_count: u64,
}

impl AggCounters {
    #[inline]
    fn record(&mut self, m: RowMetrics) {
        self.requests = self.requests.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(m.input_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(m.cached_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(m.cache_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(m.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(m.reasoning_tokens);
        if let Some(ms) = m.latency_ms {
            self.latency_sum = self.latency_sum.saturating_add(u128::from(ms));
            self.latency_count = self.latency_count.saturating_add(1);
        }
    }

    #[inline]
    fn avg_latency_ms(&self) -> u64 {
        if self.latency_count > 0 {
            avg_f64_to_u64(self.latency_sum as f64 / self.latency_count as f64)
        } else {
            0
        }
    }
}

#[derive(Default)]
struct ModelAcc {
    counters: AggCounters,
    model_display_name: Option<String>,
}

#[derive(Default)]
struct DistinctAggAcc {
    counters: AggCounters,
    distinct_models: HashSet<u32>,
}

#[derive(Default)]
struct ProjectModelAcc {
    input_tokens: u64,
    cached_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
}

impl ProjectModelAcc {
    #[inline]
    fn record(&mut self, m: RowMetrics) {
        self.input_tokens = self.input_tokens.saturating_add(m.input_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(m.cached_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(m.cache_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(m.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(m.reasoning_tokens);
    }
}

#[inline]
fn add_event_to_bucket(bucket: &mut UsageBucket, m: RowMetrics) {
    bucket.requests = bucket.requests.saturating_add(1);
    bucket.input_tokens = bucket.input_tokens.saturating_add(m.input_tokens);
    bucket.cached_tokens = bucket.cached_tokens.saturating_add(m.cached_tokens);
    bucket.cache_write_tokens = bucket
        .cache_write_tokens
        .saturating_add(m.cache_write_tokens);
    bucket.output_tokens = bucket.output_tokens.saturating_add(m.output_tokens);
    bucket.reasoning_tokens = bucket.reasoning_tokens.saturating_add(m.reasoning_tokens);
}

enum BucketAccumulator {
    Today {
        hours: Box<[UsageBucket; 24]>,
        max_seen_hour: u32,
    },
    Daily {
        start_date: NaiveDate,
        today: NaiveDate,
        days: Vec<UsageBucket>,
    },
}

impl BucketAccumulator {
    fn new<Tz: TimeZone>(range: UsageRange, now: &DateTime<Tz>) -> Self {
        match range {
            UsageRange::Today => Self::Today {
                hours: Box::new(std::array::from_fn(|_| UsageBucket::default())),
                max_seen_hour: 0,
            },
            UsageRange::Days7 => Self::Daily {
                start_date: range.start_date_at(now.clone()),
                today: now.date_naive(),
                days: vec![UsageBucket::default(); 7],
            },
            UsageRange::Days30 => Self::Daily {
                start_date: range.start_date_at(now.clone()),
                today: now.date_naive(),
                days: vec![UsageBucket::default(); 30],
            },
        }
    }

    #[inline]
    fn record<Tz: TimeZone>(&mut self, tz: &Tz, naive_dt: NaiveDateTime, m: RowMetrics) {
        let local_dt = naive_dt.and_utc().with_timezone(tz);
        match self {
            Self::Today {
                hours,
                max_seen_hour,
            } => {
                let hour = local_dt.hour();
                if let Some(bucket) = hours.get_mut(hour as usize) {
                    add_event_to_bucket(bucket, m);
                    if hour > *max_seen_hour {
                        *max_seen_hour = hour;
                    }
                }
            }
            Self::Daily {
                start_date, days, ..
            } => {
                let delta = (local_dt.date_naive() - *start_date).num_days();
                if let Ok(day_idx) = usize::try_from(delta)
                    && let Some(bucket) = days.get_mut(day_idx)
                {
                    add_event_to_bucket(bucket, m);
                }
            }
        }
    }

    fn into_buckets<Tz: TimeZone>(self, now: &DateTime<Tz>) -> Vec<UsageBucket> {
        match self {
            Self::Today {
                hours,
                max_seen_hour,
            } => {
                let end_hour = now.hour().max(max_seen_hour).min(23);
                let cap = usize::try_from(end_hour).unwrap_or(0) + 1;
                let mut out = Vec::with_capacity(cap);
                for (hour, mut bucket) in hours.into_iter().enumerate().take(cap) {
                    bucket.label = format!("{hour:02}:00");
                    out.push(bucket);
                }
                out
            }
            Self::Daily {
                start_date,
                today,
                days,
            } => {
                let mut out = Vec::with_capacity(days.len());
                let mut current = start_date;
                for mut bucket in days {
                    if current > today {
                        break;
                    }
                    bucket.label = current.format("%Y-%m-%d").to_string();
                    out.push(bucket);
                    match current.succ_opt() {
                        Some(next) => current = next,
                        None => break,
                    }
                }
                out
            }
        }
    }
}

pub fn query_usage_summary(usage_dir: &Path, range: UsageRange) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, Local::now(), None)
}

pub fn query_usage_summary_now_with_projects_dir(
    usage_dir: &Path,
    range: UsageRange,
    agy_projects_dir: Option<&Path>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, Local::now(), agy_projects_dir)
}

pub fn query_usage_summary_at<Tz: TimeZone>(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Tz>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, now, None)
}

pub fn query_usage_summary_with_projects_dir<Tz: TimeZone>(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Tz>,
    agy_projects_dir: Option<&Path>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_inner(usage_dir, range, now, agy_projects_dir, &[], None)
}

pub fn query_usage_summary_now_with_projects_and_summaries(
    usage_dir: &Path,
    range: UsageRange,
    agy_projects_dir: Option<&Path>,
    agy_summaries_dbs: &[PathBuf],
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_and_summaries(
        usage_dir,
        range,
        Local::now(),
        agy_projects_dir,
        agy_summaries_dbs,
    )
}

pub fn query_usage_summary_with_projects_and_summaries<Tz: TimeZone>(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Tz>,
    agy_projects_dir: Option<&Path>,
    agy_summaries_dbs: &[PathBuf],
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_inner(
        usage_dir,
        range,
        now,
        agy_projects_dir,
        agy_summaries_dbs,
        None,
    )
}

pub fn query_usage_summary_now_with_projects_and_resolved_cids(
    usage_dir: &Path,
    range: UsageRange,
    agy_projects_dir: Option<&Path>,
    resolved_cid_projects: &HashMap<String, String>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_and_resolved_cids(
        usage_dir,
        range,
        Local::now(),
        agy_projects_dir,
        resolved_cid_projects,
    )
}

pub fn query_usage_summary_with_projects_and_resolved_cids<Tz: TimeZone>(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Tz>,
    agy_projects_dir: Option<&Path>,
    resolved_cid_projects: &HashMap<String, String>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_inner(
        usage_dir,
        range,
        now,
        agy_projects_dir,
        &[],
        Some(resolved_cid_projects),
    )
}

fn resolve_effective_project_owned<'a>(
    row_project: &'a str,
    conv_id: Option<&str>,
    root_conv_id: Option<&str>,
    resolved: &'a HashMap<String, String>,
) -> &'a str {
    if is_agy_project_key(row_project) {
        return row_project;
    }
    if let Some(mapped) = conv_id
        .and_then(|id| resolved.get(id))
        .or_else(|| root_conv_id.and_then(|id| resolved.get(id)))
    {
        return mapped.as_str();
    }
    row_project
}

struct DeferredProjectRow {
    raw_project_id: u32,
    provider_id: u32,
    source_id: u32,
    canonical_model_id: u32,
    metrics: RowMetrics,
    conv_id: Option<String>,
    root_conv_id: Option<String>,
}

fn query_usage_summary_inner<Tz: TimeZone>(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Tz>,
    agy_projects_dir: Option<&Path>,
    agy_summaries_dbs: &[PathBuf],
    pre_resolved_cids: Option<&HashMap<String, String>>,
) -> Result<UsageSummary, CoreError> {
    if fs_safe::inspect_existing_dir(usage_dir)?.is_none() {
        return Ok(UsageSummary::empty_at(range, now));
    }

    let db_path = usage_dir.join(USAGE_DB_FILENAME);
    if validate_sqlite_paths(&db_path)?.is_none() {
        return Ok(UsageSummary::empty_at(range, now));
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn =
        Connection::open_with_flags(&db_path, flags).map_err(|err| db_error(&db_path, err))?;
    conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(|err| db_error(&db_path, err))?;

    let version = read_user_version_with_busy_retry(&db_path, &conn)?;
    check_schema_version(&db_path, version)?;
    if version == 0 {
        return Ok(UsageSummary::empty_at(range, now));
    }

    conn.execute_batch("PRAGMA temp_store = MEMORY;")
        .map_err(|err| db_error(&db_path, err))?;

    let since_utc = range.since_utc_at(now.clone());
    let until_utc = until_utc_at(&now);
    let has_v2_cols = version >= 2;
    let has_project_col = version >= 4;

    let cache_write_expr = if has_v2_cols {
        "cache_write_tokens"
    } else {
        "0"
    };
    let model_display_expr = if has_v2_cols {
        "model_display_name"
    } else {
        "NULL"
    };
    let project_expr = if has_project_col { "project" } else { "''" };
    let (has_conv_id_col, has_root_conv_id_col) = if has_v2_cols
        && (!agy_summaries_dbs.is_empty() || pre_resolved_cids.is_some_and(|m| !m.is_empty()))
    {
        let mut info_stmt = conn
            .prepare("PRAGMA table_info(usage_events)")
            .map_err(|err| db_error(&db_path, err))?;
        let mut info_rows = info_stmt.query([]).map_err(|err| db_error(&db_path, err))?;
        let mut has_cid = false;
        let mut has_rcid = false;
        while let Some(info_row) = info_rows.next().map_err(|err| db_error(&db_path, err))? {
            if let Ok(col_name) = required_text(info_row, 1) {
                if col_name == "conversation_id" {
                    has_cid = true;
                } else if col_name == "root_conversation_id" {
                    has_rcid = true;
                }
            }
        }
        (has_cid, has_rcid)
    } else {
        (false, false)
    };
    let conv_expr = if has_conv_id_col {
        "conversation_id"
    } else {
        "NULL"
    };
    let root_conv_expr = if has_root_conv_id_col {
        "root_conversation_id"
    } else {
        "NULL"
    };

    let defer_project_resolution =
        has_v2_cols && (has_conv_id_col || has_root_conv_id_col) && !agy_summaries_dbs.is_empty();

    let sql = format!(
        "SELECT timestamp_utc, provider, model, source, \
         input_tokens, cached_tokens, {cache_write_expr}, output_tokens, reasoning_tokens, \
         latency_ms, {model_display_expr}, {project_expr}, {conv_expr}, {root_conv_expr} \
         FROM usage_events \
         WHERE timestamp_utc >= ?1 AND timestamp_utc < ?2"
    );

    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(&db_path, err))?;
    let mut rows = stmt
        .query(params![&since_utc, &until_utc])
        .map_err(|err| db_error(&db_path, err))?;

    let tz = now.timezone();
    let mut totals = UsageBucket::default();
    let mut bucket_acc = BucketAccumulator::new(range, &now);
    let mut interner = StringInterner::new();
    let mut ocgo_model_cache: HashMap<String, u32> = HashMap::new();
    let mut custom_model_cache: HashMap<u32, HashMap<String, u32>> = HashMap::new();
    let mut by_model_map: HashMap<(u32, u32, u32), ModelAcc> = HashMap::new();
    let mut by_provider_map: HashMap<u32, DistinctAggAcc> = HashMap::new();
    let mut by_project_map: HashMap<u32, DistinctAggAcc> = HashMap::new();
    let mut by_project_models_map: HashMap<(u32, u32, u32, u32), ProjectModelAcc> = HashMap::new();
    let mut deferred_rows: Vec<DeferredProjectRow> = Vec::new();
    let mut candidate_cid_set: HashSet<String> = HashSet::new();

    while let Some(row) = rows.next().map_err(|err| db_error(&db_path, err))? {
        let ts_ref = row.get_ref(0).map_err(|err| db_error(&db_path, err))?;
        let ValueRef::Text(ts_bytes) = ts_ref else {
            continue;
        };
        let Some(naive_dt) = parse_utc_timestamp(ts_bytes) else {
            continue;
        };

        let (
            provider,
            raw_model,
            source,
            metrics,
            model_display_name,
            raw_project,
            conv_id,
            root_conv_id,
        ) = (
            required_text(row, 1).map_err(|err| db_error(&db_path, err))?,
            required_text(row, 2).map_err(|err| db_error(&db_path, err))?,
            required_text(row, 3).map_err(|err| db_error(&db_path, err))?,
            RowMetrics {
                input_tokens: optional_u64(row, 4)
                    .map_err(|err| db_error(&db_path, err))?
                    .unwrap_or(0),
                cached_tokens: optional_u64(row, 5)
                    .map_err(|err| db_error(&db_path, err))?
                    .unwrap_or(0),
                cache_write_tokens: optional_u64(row, 6)
                    .map_err(|err| db_error(&db_path, err))?
                    .unwrap_or(0),
                output_tokens: optional_u64(row, 7)
                    .map_err(|err| db_error(&db_path, err))?
                    .unwrap_or(0),
                reasoning_tokens: optional_u64(row, 8)
                    .map_err(|err| db_error(&db_path, err))?
                    .unwrap_or(0),
                latency_ms: optional_u64(row, 9).map_err(|err| db_error(&db_path, err))?,
            },
            optional_text(row, 10).map_err(|err| db_error(&db_path, err))?,
            optional_text(row, 11)
                .map_err(|err| db_error(&db_path, err))?
                .unwrap_or(""),
            if has_v2_cols {
                optional_text(row, 12).map_err(|err| db_error(&db_path, err))?
            } else {
                None
            },
            if has_v2_cols {
                optional_text(row, 13).map_err(|err| db_error(&db_path, err))?
            } else {
                None
            },
        );

        let provider_id = interner.intern(provider);
        let source_id = interner.intern(source);
        let canonical_model_id = if provider == "opencode-go" {
            if let Some(&cached_id) = ocgo_model_cache.get(raw_model) {
                cached_id
            } else {
                let canonical = canonicalize_usage_model_for_provider(provider, raw_model);
                let id = interner.intern(&canonical);
                ocgo_model_cache.insert(raw_model.to_owned(), id);
                id
            }
        } else if is_custom_provider_key(provider) {
            let scoped_cache = custom_model_cache.entry(provider_id).or_default();
            if let Some(&cached_id) = scoped_cache.get(raw_model) {
                cached_id
            } else {
                let canonical = canonicalize_usage_model_for_provider(provider, raw_model);
                let id = interner.intern(&canonical);
                scoped_cache.insert(raw_model.to_owned(), id);
                id
            }
        } else {
            interner.intern(raw_model)
        };

        add_event_to_bucket(&mut totals, metrics);
        bucket_acc.record(&tz, naive_dt, metrics);

        let model_entry = by_model_map
            .entry((canonical_model_id, provider_id, source_id))
            .or_default();
        model_entry.counters.record(metrics);
        if let Some(incoming) = model_display_name {
            let should_replace = match &model_entry.model_display_name {
                None => true,
                Some(current) => incoming > current.as_str(),
            };
            if should_replace {
                model_entry.model_display_name = Some(incoming.to_owned());
            }
        }

        let prov_entry = by_provider_map.entry(provider_id).or_default();
        prov_entry.counters.record(metrics);
        prov_entry.distinct_models.insert(canonical_model_id);

        if defer_project_resolution {
            let raw_project_id = interner.intern(raw_project);
            let need_lookup = !is_agy_project_key(raw_project);
            if need_lookup {
                if let Some(cid) = conv_id {
                    candidate_cid_set.insert(cid.to_owned());
                }
                if let Some(rcid) = root_conv_id {
                    candidate_cid_set.insert(rcid.to_owned());
                }
            }
            deferred_rows.push(DeferredProjectRow {
                raw_project_id,
                provider_id,
                source_id,
                canonical_model_id,
                metrics,
                conv_id: need_lookup.then(|| conv_id.map(str::to_owned)).flatten(),
                root_conv_id: need_lookup
                    .then(|| root_conv_id.map(str::to_owned))
                    .flatten(),
            });
        } else {
            let effective_project = match pre_resolved_cids {
                Some(resolved) if has_v2_cols && !resolved.is_empty() => {
                    resolve_effective_project_owned(raw_project, conv_id, root_conv_id, resolved)
                }
                _ => raw_project,
            };
            let project_id = interner.intern(effective_project);
            let proj_entry = by_project_map.entry(project_id).or_default();
            proj_entry.counters.record(metrics);
            proj_entry.distinct_models.insert(canonical_model_id);

            let pm_entry = by_project_models_map
                .entry((project_id, provider_id, source_id, canonical_model_id))
                .or_default();
            pm_entry.record(metrics);
        }
    }

    if totals.requests == 0 {
        return Ok(UsageSummary::empty_at(range, now));
    }

    if defer_project_resolution {
        let resolved = if candidate_cid_set.is_empty() {
            HashMap::new()
        } else {
            let candidate_ids: Vec<String> = candidate_cid_set.into_iter().collect();
            super::agy_projects::load_conversation_agy_projects_from_dbs(
                agy_summaries_dbs,
                &candidate_ids,
            )
        };
        for drow in deferred_rows {
            let mapped = drow
                .conv_id
                .as_deref()
                .and_then(|id| resolved.get(id))
                .or_else(|| drow.root_conv_id.as_deref().and_then(|id| resolved.get(id)))
                .cloned();
            let project_id = match mapped {
                Some(agy_key) => interner.intern(&agy_key),
                None => drow.raw_project_id,
            };
            let proj_entry = by_project_map.entry(project_id).or_default();
            proj_entry.counters.record(drow.metrics);
            proj_entry.distinct_models.insert(drow.canonical_model_id);

            let pm_entry = by_project_models_map
                .entry((
                    project_id,
                    drow.provider_id,
                    drow.source_id,
                    drow.canonical_model_id,
                ))
                .or_default();
            pm_entry.record(drow.metrics);
        }
    }

    let buckets = bucket_acc.into_buckets(&now);
    let by_model = finalize_by_model(&interner, by_model_map);
    let by_provider = finalize_by_provider(&interner, by_provider_map);
    let mut by_project = finalize_by_project(&interner, by_project_map);
    if let Some(projects_dir) = agy_projects_dir
        && by_project.iter().any(|row| is_agy_project_key(&row.key))
    {
        let names = super::agy_projects::load_agy_project_names(projects_dir);
        for row in &mut by_project {
            if is_agy_project_key(&row.key)
                && let Some(display_name) = names.get(&row.key)
            {
                row.project_display_name = Some(display_name.clone());
            }
        }
    }
    let by_project_models = finalize_by_project_models(&interner, by_project_models_map);

    Ok(UsageSummary {
        range,
        since_utc,
        totals,
        buckets,
        by_model,
        by_provider,
        by_project,
        by_project_models,
    })
}

fn finalize_by_model(
    interner: &StringInterner,
    map: HashMap<(u32, u32, u32), ModelAcc>,
) -> Vec<UsageBreakdownRow> {
    let mut out: Vec<UsageBreakdownRow> = map
        .into_iter()
        .map(|((model_id, provider_id, source_id), acc)| {
            let avg_latency_ms = acc.counters.avg_latency_ms();
            UsageBreakdownRow {
                key: interner.resolve(model_id).to_owned(),
                provider: interner.resolve(provider_id).to_owned(),
                source: Some(interner.resolve(source_id).to_owned()),
                model_display_name: acc.model_display_name,
                project_display_name: None,
                model_count: None,
                requests: acc.counters.requests,
                input_tokens: acc.counters.input_tokens,
                cached_tokens: acc.counters.cached_tokens,
                cache_write_tokens: acc.counters.cache_write_tokens,
                output_tokens: acc.counters.output_tokens,
                reasoning_tokens: acc.counters.reasoning_tokens,
                avg_latency_ms,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.input_tokens
            .cmp(&a.input_tokens)
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.source.cmp(&b.source))
    });
    out.truncate(MAX_BREAKDOWN_MODELS);
    out
}

fn finalize_by_provider(
    interner: &StringInterner,
    map: HashMap<u32, DistinctAggAcc>,
) -> Vec<UsageBreakdownRow> {
    let mut out: Vec<UsageBreakdownRow> = map
        .into_iter()
        .map(|(provider_id, acc)| {
            let provider = interner.resolve(provider_id).to_owned();
            UsageBreakdownRow {
                key: provider.clone(),
                provider,
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: Some(u64::try_from(acc.distinct_models.len()).unwrap_or(u64::MAX)),
                requests: acc.counters.requests,
                input_tokens: acc.counters.input_tokens,
                cached_tokens: acc.counters.cached_tokens,
                cache_write_tokens: acc.counters.cache_write_tokens,
                output_tokens: acc.counters.output_tokens,
                reasoning_tokens: acc.counters.reasoning_tokens,
                avg_latency_ms: acc.counters.avg_latency_ms(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.input_tokens
            .cmp(&a.input_tokens)
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.provider.cmp(&b.provider))
    });
    out.truncate(MAX_BREAKDOWN_PROVIDERS);
    out
}

fn finalize_by_project(
    interner: &StringInterner,
    map: HashMap<u32, DistinctAggAcc>,
) -> Vec<UsageBreakdownRow> {
    let mut out: Vec<UsageBreakdownRow> = map
        .into_iter()
        .map(|(project_id, acc)| UsageBreakdownRow {
            key: interner.resolve(project_id).to_owned(),
            provider: String::new(),
            source: None,
            model_display_name: None,
            project_display_name: None,
            model_count: Some(u64::try_from(acc.distinct_models.len()).unwrap_or(u64::MAX)),
            requests: acc.counters.requests,
            input_tokens: acc.counters.input_tokens,
            cached_tokens: acc.counters.cached_tokens,
            cache_write_tokens: acc.counters.cache_write_tokens,
            output_tokens: acc.counters.output_tokens,
            reasoning_tokens: acc.counters.reasoning_tokens,
            avg_latency_ms: acc.counters.avg_latency_ms(),
        })
        .collect();
    out.sort_by(|a, b| {
        b.input_tokens
            .saturating_add(b.output_tokens)
            .cmp(&a.input_tokens.saturating_add(a.output_tokens))
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.key.cmp(&b.key))
    });
    out.truncate(MAX_BREAKDOWN_PROJECTS);
    out
}

fn finalize_by_project_models(
    interner: &StringInterner,
    map: HashMap<(u32, u32, u32, u32), ProjectModelAcc>,
) -> Vec<UsageProjectModelRow> {
    let mut out: Vec<UsageProjectModelRow> = map
        .into_iter()
        .map(
            |((project_id, provider_id, source_id, model_id), acc)| UsageProjectModelRow {
                project: interner.resolve(project_id).to_owned(),
                provider: interner.resolve(provider_id).to_owned(),
                source: interner.resolve(source_id).to_owned(),
                model: interner.resolve(model_id).to_owned(),
                input_tokens: acc.input_tokens,
                cached_tokens: acc.cached_tokens,
                cache_write_tokens: acc.cache_write_tokens,
                output_tokens: acc.output_tokens,
                reasoning_tokens: acc.reasoning_tokens,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        b.input_tokens
            .saturating_add(b.output_tokens)
            .cmp(&a.input_tokens.saturating_add(a.output_tokens))
            .then_with(|| a.project.cmp(&b.project))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.model.cmp(&b.model))
    });
    out.truncate(MAX_BREAKDOWN_PROJECT_MODELS);
    out
}

#[cfg(test)]
mod tests;
