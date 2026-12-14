use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone, Timelike};
use rusqlite::{Connection, OpenFlags, params};

use super::sqlite::{
    SQLITE_BUSY_TIMEOUT_MS, check_schema_version, db_error, read_user_version_with_busy_retry,
    sqlite_i64_to_u64, validate_sqlite_paths,
};
use super::{
    USAGE_DB_FILENAME, UsageBreakdownRow, UsageBucket, UsageProjectModelRow, UsageRange,
    UsageSummary, canonicalize_usage_model_for_provider, is_agy_project_key, local_midnight_to_utc,
};
use crate::config::CoreError;
use crate::fs_safe;

const MAX_BREAKDOWN_MODELS: usize = 64;
const MAX_BREAKDOWN_PROVIDERS: usize = 32;
const MAX_BREAKDOWN_PROJECTS: usize = 64;
const MAX_BREAKDOWN_PROJECT_MODELS: usize = 512;

const WINDOW_FILTER_SQL: &str = "timestamp_utc >= ?1 AND timestamp_utc < ?2 \
    AND timestamp_utc GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-2][0-9]:[0-5][0-9]:[0-5][0-9]*' \
    AND substr(timestamp_utc, 12, 2) BETWEEN '00' AND '23' \
    AND date(substr(timestamp_utc, 1, 10)) = substr(timestamp_utc, 1, 10)";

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

    let since_utc = range.since_utc_at(now.clone());
    let until_utc = until_utc_at(&now);

    let has_v2_cols = version >= 2;
    let has_cache_write_col = has_v2_cols;
    let totals = query_totals(&db_path, &conn, &since_utc, &until_utc, has_cache_write_col)?;
    if totals.requests == 0 {
        return Ok(UsageSummary::empty_at(range, now));
    }

    let buckets = query_buckets(
        &db_path,
        &conn,
        range,
        &now,
        &since_utc,
        &until_utc,
        has_cache_write_col,
    )?;
    let by_model = query_by_model(
        &db_path,
        &conn,
        &since_utc,
        &until_utc,
        has_v2_cols,
        has_cache_write_col,
    )?;
    let by_provider =
        query_by_provider(&db_path, &conn, &since_utc, &until_utc, has_cache_write_col)?;
    let has_project_col = version >= 4;
    let mut by_project = query_by_project(
        &db_path,
        &conn,
        &since_utc,
        &until_utc,
        has_project_col,
        has_cache_write_col,
    )?;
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
    let by_project_models = query_by_project_models(
        &db_path,
        &conn,
        &since_utc,
        &until_utc,
        has_project_col,
        has_cache_write_col,
    )?;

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

fn cache_write_sum_expr(has_cache_write_col: bool) -> &'static str {
    if has_cache_write_col {
        "COALESCE(SUM(cache_write_tokens), 0)"
    } else {
        "0"
    }
}

fn query_totals(
    db_path: &Path,
    conn: &Connection,
    since_utc: &str,
    until_utc: &str,
    has_cache_write_col: bool,
) -> Result<UsageBucket, CoreError> {
    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT COUNT(*), \
         COALESCE(SUM(input_tokens), 0), \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0), \
         COALESCE(SUM(reasoning_tokens), 0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL}"
    );
    conn.query_row(&sql, params![since_utc, until_utc], |row| {
        Ok(UsageBucket {
            label: String::new(),
            requests: sqlite_i64_to_u64(row.get(0)?),
            input_tokens: sqlite_i64_to_u64(row.get(1)?),
            cached_tokens: sqlite_i64_to_u64(row.get(2)?),
            cache_write_tokens: sqlite_i64_to_u64(row.get(3)?),
            output_tokens: sqlite_i64_to_u64(row.get(4)?),
            reasoning_tokens: sqlite_i64_to_u64(row.get(5)?),
        })
    })
    .map_err(|err| db_error(db_path, err))
}

fn query_buckets<Tz: TimeZone>(
    db_path: &Path,
    conn: &Connection,
    range: UsageRange,
    now: &DateTime<Tz>,
    since_utc: &str,
    until_utc: &str,
    has_cache_write_col: bool,
) -> Result<Vec<UsageBucket>, CoreError> {
    let slot_expr = "substr(timestamp_utc, 1, 14) || printf('%02d', (CAST(substr(timestamp_utc, 15, 2) AS INTEGER) / 15) * 15)";
    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT {slot_expr} AS slot_key, \
         COUNT(*), \
         COALESCE(SUM(input_tokens), 0), \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0), \
         COALESCE(SUM(reasoning_tokens), 0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY slot_key"
    );

    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![since_utc, until_utc], |row| {
            Ok((
                row.get::<_, String>(0)?,
                UsageBucket {
                    label: String::new(),
                    requests: sqlite_i64_to_u64(row.get(1)?),
                    input_tokens: sqlite_i64_to_u64(row.get(2)?),
                    cached_tokens: sqlite_i64_to_u64(row.get(3)?),
                    cache_write_tokens: sqlite_i64_to_u64(row.get(4)?),
                    output_tokens: sqlite_i64_to_u64(row.get(5)?),
                    reasoning_tokens: sqlite_i64_to_u64(row.get(6)?),
                },
            ))
        })
        .map_err(|err| db_error(db_path, err))?;

    let tz = now.timezone();
    let mut by_key: HashMap<String, UsageBucket> = HashMap::new();
    for row in rows {
        let (slot_key, bucket) = row.map_err(|err| db_error(db_path, err))?;
        let Ok(naive_dt) = NaiveDateTime::parse_from_str(&slot_key, "%Y-%m-%dT%H:%M") else {
            continue;
        };
        let local_dt = naive_dt.and_utc().with_timezone(&tz);
        let key = match range {
            UsageRange::Today => format!("{:02}", local_dt.hour()),
            UsageRange::Days7 | UsageRange::Days30 => {
                local_dt.date_naive().format("%Y-%m-%d").to_string()
            }
        };
        let entry = by_key.entry(key).or_default();
        entry.requests = entry.requests.saturating_add(bucket.requests);
        entry.input_tokens = entry.input_tokens.saturating_add(bucket.input_tokens);
        entry.cached_tokens = entry.cached_tokens.saturating_add(bucket.cached_tokens);
        entry.cache_write_tokens = entry
            .cache_write_tokens
            .saturating_add(bucket.cache_write_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(bucket.output_tokens);
        entry.reasoning_tokens = entry
            .reasoning_tokens
            .saturating_add(bucket.reasoning_tokens);
    }

    match range {
        UsageRange::Today => {
            let max_seen_hour = by_key
                .keys()
                .filter_map(|k| k.parse::<u32>().ok())
                .filter(|&h| h <= 23)
                .max()
                .unwrap_or(0);
            let end_hour = now.hour().max(max_seen_hour).min(23);
            let mut buckets = Vec::with_capacity(usize::try_from(end_hour).unwrap_or(0) + 1);
            for hour in 0..=end_hour {
                let key = format!("{hour:02}");
                let mut bucket = by_key.remove(&key).unwrap_or_default();
                bucket.label = format!("{hour:02}:00");
                buckets.push(bucket);
            }
            Ok(buckets)
        }
        UsageRange::Days7 | UsageRange::Days30 => {
            let start_date = range.start_date_at(now.clone());
            let today = now.date_naive();
            let days = match range {
                UsageRange::Days7 => 7,
                UsageRange::Days30 => 30,
                UsageRange::Today => unreachable!(),
            };
            let mut buckets = Vec::with_capacity(days);
            let mut current = start_date;
            while current <= today {
                let key = current.format("%Y-%m-%d").to_string();
                let mut bucket = by_key.remove(&key).unwrap_or_default();
                bucket.label = key;
                buckets.push(bucket);
                match current.succ_opt() {
                    Some(next) => current = next,
                    None => break,
                }
            }
            Ok(buckets)
        }
    }
}

fn query_by_model(
    db_path: &Path,
    conn: &Connection,
    since_utc: &str,
    until_utc: &str,
    has_model_display_name_col: bool,
    has_cache_write_col: bool,
) -> Result<Vec<UsageBreakdownRow>, CoreError> {
    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let model_display_expr = if has_model_display_name_col {
        "MAX(model_display_name)"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT model, provider, source, \
         COUNT(*) AS requests, \
         COALESCE(SUM(input_tokens), 0) AS input_tokens, \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0), \
         COALESCE(SUM(reasoning_tokens), 0), \
         COALESCE(SUM(latency_ms), 0), \
         {model_display_expr} \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY provider, source, model"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![since_utc, until_utc], |row| {
            let raw_model: String = row.get(0)?;
            let provider: String = row.get(1)?;
            let source: String = row.get(2)?;
            let requests = sqlite_i64_to_u64(row.get(3)?);
            let input_tokens = sqlite_i64_to_u64(row.get(4)?);
            let cached_tokens = sqlite_i64_to_u64(row.get(5)?);
            let cache_write_tokens = sqlite_i64_to_u64(row.get(6)?);
            let output_tokens = sqlite_i64_to_u64(row.get(7)?);
            let reasoning_tokens = sqlite_i64_to_u64(row.get(8)?);
            let total_latency_ms = u128::from(sqlite_i64_to_u64(row.get(9)?));
            let model_display_name: Option<String> = row.get(10)?;
            Ok((
                raw_model,
                provider,
                source,
                requests,
                input_tokens,
                cached_tokens,
                cache_write_tokens,
                output_tokens,
                reasoning_tokens,
                total_latency_ms,
                model_display_name,
            ))
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut folded: HashMap<(String, String, String), (UsageBreakdownRow, u128)> = HashMap::new();
    for row in rows {
        let (
            raw_model,
            provider,
            source,
            requests,
            input_tokens,
            cached_tokens,
            cache_write_tokens,
            output_tokens,
            reasoning_tokens,
            total_latency_ms,
            model_display_name,
        ) = row.map_err(|err| db_error(db_path, err))?;
        let key = if provider == "opencode-go" {
            canonicalize_usage_model_for_provider(&provider, &raw_model)
        } else {
            raw_model
        };
        let map_key = (key.clone(), provider.clone(), source.clone());
        let (entry, latency_acc) = folded.entry(map_key).or_insert_with(|| {
            (
                UsageBreakdownRow {
                    key,
                    provider,
                    source: Some(source),
                    model_display_name: None,
                    project_display_name: None,
                    model_count: None,
                    requests: 0,
                    input_tokens: 0,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 0,
                    reasoning_tokens: 0,
                    avg_latency_ms: 0,
                },
                0,
            )
        });
        entry.requests = entry.requests.saturating_add(requests);
        entry.input_tokens = entry.input_tokens.saturating_add(input_tokens);
        entry.cached_tokens = entry.cached_tokens.saturating_add(cached_tokens);
        entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(cache_write_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(output_tokens);
        entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(reasoning_tokens);
        entry.model_display_name = entry.model_display_name.take().max(model_display_name);
        *latency_acc = latency_acc.saturating_add(total_latency_ms);
    }

    let mut out: Vec<UsageBreakdownRow> = folded
        .into_values()
        .map(|(mut entry, total_latency_ms)| {
            entry.avg_latency_ms = if entry.requests > 0 {
                avg_f64_to_u64(total_latency_ms as f64 / entry.requests as f64)
            } else {
                0
            };
            entry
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
    Ok(out)
}

fn query_by_provider(
    db_path: &Path,
    conn: &Connection,
    since_utc: &str,
    until_utc: &str,
    has_cache_write_col: bool,
) -> Result<Vec<UsageBreakdownRow>, CoreError> {
    let distinct_sql = format!(
        "SELECT DISTINCT provider, model \
         FROM usage_events WHERE {WINDOW_FILTER_SQL}"
    );
    let mut distinct_stmt = conn
        .prepare(&distinct_sql)
        .map_err(|err| db_error(db_path, err))?;
    let distinct_rows = distinct_stmt
        .query_map(params![since_utc, until_utc], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|err| db_error(db_path, err))?;
    let mut models_by_provider: HashMap<String, HashSet<String>> = HashMap::new();
    for row in distinct_rows {
        let (provider, model) = row.map_err(|err| db_error(db_path, err))?;
        let normalized = if provider == "opencode-go" {
            canonicalize_usage_model_for_provider(&provider, &model)
        } else {
            model
        };
        models_by_provider
            .entry(provider)
            .or_default()
            .insert(normalized);
    }

    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT provider, \
         COUNT(*) AS requests, \
         COALESCE(SUM(input_tokens), 0) AS input_tokens, \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0), \
         COALESCE(SUM(reasoning_tokens), 0), \
         COALESCE(AVG(latency_ms), 0.0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY provider \
         ORDER BY input_tokens DESC, requests DESC, provider ASC \
         LIMIT {MAX_BREAKDOWN_PROVIDERS}"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![since_utc, until_utc], |row| {
            let provider: String = row.get(0)?;
            Ok(UsageBreakdownRow {
                key: provider.clone(),
                provider,
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: None,
                requests: sqlite_i64_to_u64(row.get(1)?),
                input_tokens: sqlite_i64_to_u64(row.get(2)?),
                cached_tokens: sqlite_i64_to_u64(row.get(3)?),
                cache_write_tokens: sqlite_i64_to_u64(row.get(4)?),
                output_tokens: sqlite_i64_to_u64(row.get(5)?),
                reasoning_tokens: sqlite_i64_to_u64(row.get(6)?),
                avg_latency_ms: avg_f64_to_u64(row.get(7)?),
            })
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut out = Vec::new();
    for row in rows {
        let mut item = row.map_err(|err| db_error(db_path, err))?;
        let count = models_by_provider
            .get(&item.provider)
            .map_or(0, |models| u64::try_from(models.len()).unwrap_or(u64::MAX));
        item.model_count = Some(count);
        out.push(item);
    }
    Ok(out)
}

fn query_by_project(
    db_path: &Path,
    conn: &Connection,
    since_utc: &str,
    until_utc: &str,
    has_project_col: bool,
    has_cache_write_col: bool,
) -> Result<Vec<UsageBreakdownRow>, CoreError> {
    let project_expr = if has_project_col {
        "COALESCE(project, '')"
    } else {
        "''"
    };
    let distinct_sql = format!(
        "SELECT DISTINCT {project_expr} AS project_key, provider, model \
         FROM usage_events WHERE {WINDOW_FILTER_SQL}"
    );
    let mut distinct_stmt = conn
        .prepare(&distinct_sql)
        .map_err(|err| db_error(db_path, err))?;
    let distinct_rows = distinct_stmt
        .query_map(params![since_utc, until_utc], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|err| db_error(db_path, err))?;
    let mut models_by_project: HashMap<String, HashSet<String>> = HashMap::new();
    for row in distinct_rows {
        let (project_key, provider, model) = row.map_err(|err| db_error(db_path, err))?;
        let normalized = if provider == "opencode-go" {
            canonicalize_usage_model_for_provider(&provider, &model)
        } else {
            model
        };
        models_by_project
            .entry(project_key)
            .or_default()
            .insert(normalized);
    }

    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT {project_expr} AS project_key, \
         COUNT(*) AS requests, \
         COALESCE(SUM(input_tokens), 0) AS total_input_tokens, \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0) AS total_output_tokens, \
         COALESCE(SUM(reasoning_tokens), 0), \
         COALESCE(AVG(latency_ms), 0.0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY project_key \
         ORDER BY (total_input_tokens + total_output_tokens) DESC, requests DESC, project_key ASC \
         LIMIT {MAX_BREAKDOWN_PROJECTS}"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![since_utc, until_utc], |row| {
            Ok(UsageBreakdownRow {
                key: row.get(0)?,
                provider: String::new(),
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: None,
                requests: sqlite_i64_to_u64(row.get(1)?),
                input_tokens: sqlite_i64_to_u64(row.get(2)?),
                cached_tokens: sqlite_i64_to_u64(row.get(3)?),
                cache_write_tokens: sqlite_i64_to_u64(row.get(4)?),
                output_tokens: sqlite_i64_to_u64(row.get(5)?),
                reasoning_tokens: sqlite_i64_to_u64(row.get(6)?),
                avg_latency_ms: avg_f64_to_u64(row.get(7)?),
            })
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut out = Vec::new();
    for row in rows {
        let mut item = row.map_err(|err| db_error(db_path, err))?;
        let count = models_by_project
            .get(&item.key)
            .map_or(0, |models| u64::try_from(models.len()).unwrap_or(u64::MAX));
        item.model_count = Some(count);
        out.push(item);
    }
    Ok(out)
}

fn query_by_project_models(
    db_path: &Path,
    conn: &Connection,
    since_utc: &str,
    until_utc: &str,
    has_project_col: bool,
    has_cache_write_col: bool,
) -> Result<Vec<UsageProjectModelRow>, CoreError> {
    let project_expr = if has_project_col {
        "COALESCE(project, '')"
    } else {
        "''"
    };
    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT {project_expr} AS project_key, \
         provider, \
         source, \
         model, \
         COALESCE(SUM(input_tokens), 0) AS total_input_tokens, \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0) AS total_output_tokens, \
         COALESCE(SUM(reasoning_tokens), 0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY project_key, provider, source, model"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![since_utc, until_utc], |row| {
            Ok(UsageProjectModelRow {
                project: row.get(0)?,
                provider: row.get(1)?,
                source: row.get(2)?,
                model: row.get(3)?,
                input_tokens: sqlite_i64_to_u64(row.get(4)?),
                cached_tokens: sqlite_i64_to_u64(row.get(5)?),
                cache_write_tokens: sqlite_i64_to_u64(row.get(6)?),
                output_tokens: sqlite_i64_to_u64(row.get(7)?),
                reasoning_tokens: sqlite_i64_to_u64(row.get(8)?),
            })
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut folded: HashMap<(String, String, String, String), UsageProjectModelRow> =
        HashMap::new();
    for row in rows {
        let mut item = row.map_err(|err| db_error(db_path, err))?;
        if item.provider == "opencode-go" {
            item.model = canonicalize_usage_model_for_provider(&item.provider, &item.model);
        }
        let key = (
            item.project.clone(),
            item.provider.clone(),
            item.source.clone(),
            item.model.clone(),
        );
        let entry = folded.entry(key).or_insert_with(|| UsageProjectModelRow {
            project: item.project,
            provider: item.provider,
            source: item.source,
            model: item.model,
            input_tokens: 0,
            cached_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
        });
        entry.input_tokens = entry.input_tokens.saturating_add(item.input_tokens);
        entry.cached_tokens = entry.cached_tokens.saturating_add(item.cached_tokens);
        entry.cache_write_tokens = entry
            .cache_write_tokens
            .saturating_add(item.cache_write_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(item.output_tokens);
        entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(item.reasoning_tokens);
    }

    let mut out: Vec<UsageProjectModelRow> = folded.into_values().collect();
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
    Ok(out)
}

#[cfg(test)]
mod tests;
