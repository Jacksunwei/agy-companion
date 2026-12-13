use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Timelike, Utc};
use rusqlite::{Connection, OpenFlags, params};

use super::sqlite::{
    SQLITE_BUSY_TIMEOUT_MS, check_schema_version, db_error, read_user_version_with_busy_retry,
    sqlite_i64_to_u64, validate_sqlite_paths,
};
use super::{
    USAGE_DB_FILENAME, UsageBreakdownRow, UsageBucket, UsageProjectModelRow, UsageRange,
    UsageSummary, canonicalize_usage_model_for_provider, is_agy_project_key,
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

fn until_utc_at(now: DateTime<Utc>) -> String {
    let today = now.date_naive();
    let next_day = today.succ_opt().unwrap_or(today);
    next_day
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid")
        .and_utc()
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn query_usage_summary(usage_dir: &Path, range: UsageRange) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, Utc::now(), None)
}

pub fn query_usage_summary_now_with_projects_dir(
    usage_dir: &Path,
    range: UsageRange,
    agy_projects_dir: Option<&Path>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, Utc::now(), agy_projects_dir)
}

pub fn query_usage_summary_at(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Utc>,
) -> Result<UsageSummary, CoreError> {
    query_usage_summary_with_projects_dir(usage_dir, range, now, None)
}

pub fn query_usage_summary_with_projects_dir(
    usage_dir: &Path,
    range: UsageRange,
    now: DateTime<Utc>,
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

    let since_utc = range.since_utc_at(now);
    let until_utc = until_utc_at(now);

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
        now,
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

fn query_buckets(
    db_path: &Path,
    conn: &Connection,
    range: UsageRange,
    now: DateTime<Utc>,
    since_utc: &str,
    until_utc: &str,
    has_cache_write_col: bool,
) -> Result<Vec<UsageBucket>, CoreError> {
    let key_expr = match range {
        UsageRange::Today => "substr(timestamp_utc, 12, 2)",
        UsageRange::Days7 | UsageRange::Days30 => "substr(timestamp_utc, 1, 10)",
    };
    let cache_write_expr = cache_write_sum_expr(has_cache_write_col);
    let sql = format!(
        "SELECT {key_expr} AS bucket_key, \
         COUNT(*), \
         COALESCE(SUM(input_tokens), 0), \
         COALESCE(SUM(cached_tokens), 0), \
         {cache_write_expr}, \
         COALESCE(SUM(output_tokens), 0), \
         COALESCE(SUM(reasoning_tokens), 0) \
         FROM usage_events WHERE {WINDOW_FILTER_SQL} \
         GROUP BY bucket_key"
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

    let mut by_key: HashMap<String, UsageBucket> = HashMap::new();
    for row in rows {
        let (key, bucket) = row.map_err(|err| db_error(db_path, err))?;
        by_key.insert(key, bucket);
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
            let start_date = range.start_date_at(now);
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
        entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(item.cache_write_tokens);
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
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::fs_safe::FsError;
    use crate::usage::{SqliteUsageSink, TelemetrySource, UsageEvent};

    fn parse_utc(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts)
            .expect("valid rfc3339")
            .with_timezone(&Utc)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_event(
        ts: &str,
        id: &str,
        provider: &str,
        source: &str,
        model: &str,
        input: u64,
        cached: u64,
        output: u64,
        reasoning: u64,
        latency: u64,
    ) -> UsageEvent {
        UsageEvent {
            timestamp_utc: ts.to_string(),
            request_id: id.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: output,
            cached_tokens: cached,
            reasoning_tokens: reasoning,
            latency_ms: latency,
            source: source.to_string(),
            response_id: None,
            conversation_id: None,
            root_conversation_id: None,
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        }
    }

    #[test]
    fn missing_dir_and_missing_db_return_empty_without_creating_files() {
        let tmp = TempDir::new().expect("tempdir");
        let missing_dir = tmp.path().join("does-not-exist");
        let now = parse_utc("2026-05-15T14:30:00Z");

        let summary = query_usage_summary_at(&missing_dir, UsageRange::Days7, now)
            .expect("missing dir returns empty");
        assert_eq!(summary, UsageSummary::empty_at(UsageRange::Days7, now));
        assert!(!missing_dir.exists(), "must not create usage_dir");

        let existing_dir = tmp.path().join("empty-dir");
        fs::create_dir_all(&existing_dir).expect("mkdir");
        let summary2 = query_usage_summary_at(&existing_dir, UsageRange::Today, now)
            .expect("missing db returns empty");
        assert_eq!(summary2, UsageSummary::empty_at(UsageRange::Today, now));
        assert!(
            !existing_dir.join(USAGE_DB_FILENAME).exists(),
            "must not create usage.db"
        );
    }

    #[test]
    fn schema_version_and_corrupt_db_handling() {
        let tmp = TempDir::new().expect("tempdir");
        let now = parse_utc("2026-05-15T14:30:00Z");

        // user_version == 0 empty DB returns empty summary
        let v0_dir = tmp.path().join("v0");
        fs::create_dir_all(&v0_dir).expect("mkdir");
        {
            let conn = Connection::open(v0_dir.join(USAGE_DB_FILENAME)).expect("create v0 db");
            conn.execute_batch("PRAGMA user_version = 0;").expect("v0");
        }
        let s0 = query_usage_summary_at(&v0_dir, UsageRange::Days7, now)
            .expect("v0 returns empty summary");
        assert_eq!(s0.totals.requests, 0);
        assert!(s0.buckets.is_empty());

        // user_version == 5 fails closed (future schema version)
        let v5_dir = tmp.path().join("v5");
        fs::create_dir_all(&v5_dir).expect("mkdir");
        {
            let conn = Connection::open(v5_dir.join(USAGE_DB_FILENAME)).expect("create v5 db");
            conn.execute_batch("PRAGMA user_version = 5;").expect("v5");
        }
        let err_v5 = query_usage_summary_at(&v5_dir, UsageRange::Days7, now)
            .expect_err("v5 must fail closed");
        assert!(matches!(err_v5, CoreError::UsageDatabase { .. }));

        // negative user_version fails closed
        let neg_dir = tmp.path().join("neg");
        fs::create_dir_all(&neg_dir).expect("mkdir");
        {
            let conn = Connection::open(neg_dir.join(USAGE_DB_FILENAME)).expect("create neg db");
            conn.execute_batch("PRAGMA user_version = -1;")
                .expect("neg");
        }
        let err_neg = query_usage_summary_at(&neg_dir, UsageRange::Days7, now)
            .expect_err("negative user_version must fail closed");
        assert!(matches!(err_neg, CoreError::UsageDatabase { .. }));

        // corrupt non-sqlite file fails closed
        let corrupt_dir = tmp.path().join("corrupt");
        fs::create_dir_all(&corrupt_dir).expect("mkdir");
        fs::write(corrupt_dir.join(USAGE_DB_FILENAME), b"not a sqlite file").expect("write");
        let err_corrupt = query_usage_summary_at(&corrupt_dir, UsageRange::Days7, now)
            .expect_err("corrupt db must fail closed");
        assert!(matches!(err_corrupt, CoreError::UsageDatabase { .. }));
    }

    #[test]
    fn traversal_and_nul_paths_rejected() {
        let now = parse_utc("2026-05-15T14:30:00Z");
        let err_dotdot = query_usage_summary_at(Path::new("/tmp/../etc"), UsageRange::Days7, now)
            .expect_err(".. traversal rejected");
        assert!(matches!(
            err_dotdot,
            CoreError::Fs(FsError::ParentDirTraversal)
        ));

        let err_nul =
            query_usage_summary_at(&PathBuf::from("/tmp/bad\0dir"), UsageRange::Days7, now)
                .expect_err("NUL rejected");
        assert!(matches!(err_nul, CoreError::Fs(FsError::ContainsNul)));
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlinks_and_fifos_rejected_without_blocking() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let tmp = TempDir::new().expect("tempdir");
        let now = parse_utc("2026-05-15T14:30:00Z");

        // Symlinked usage_dir
        let real_dir = tmp.path().join("real");
        fs::create_dir_all(&real_dir).expect("mkdir");
        let link_dir = tmp.path().join("link_dir");
        symlink(&real_dir, &link_dir).expect("symlink dir");
        let err = query_usage_summary_at(&link_dir, UsageRange::Days7, now)
            .expect_err("symlink dir rejected");
        assert!(matches!(
            err,
            CoreError::Fs(FsError::SymlinkRejected { .. })
        ));

        // Symlinked usage.db
        let db_dir = tmp.path().join("db_link");
        fs::create_dir_all(&db_dir).expect("mkdir");
        let target_file = tmp.path().join("target.db");
        fs::write(&target_file, b"").expect("write");
        symlink(&target_file, db_dir.join(USAGE_DB_FILENAME)).expect("symlink db");
        let err = query_usage_summary_at(&db_dir, UsageRange::Days7, now)
            .expect_err("symlink db rejected");
        assert!(matches!(
            err,
            CoreError::Fs(FsError::SymlinkRejected { .. })
        ));

        // Symlinked -wal sidecar
        let wal_dir = tmp.path().join("wal_link");
        fs::create_dir_all(&wal_dir).expect("mkdir");
        let sink = SqliteUsageSink::new(&wal_dir).expect("sink");
        sink.record_checked(&make_event(
            "2026-05-15T10:00:00Z",
            "req-wal",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            100,
            0,
            10,
            0,
            50,
        ))
        .expect("seed");
        drop(sink);
        let wal_path = fs_safe::append_os_suffix(&wal_dir.join(USAGE_DB_FILENAME), "-wal");
        let _ = fs::remove_file(&wal_path);
        symlink(&target_file, &wal_path).expect("symlink wal");
        let err = query_usage_summary_at(&wal_dir, UsageRange::Days7, now)
            .expect_err("symlink wal rejected");
        assert!(matches!(
            err,
            CoreError::Fs(FsError::SymlinkRejected { .. })
        ));

        // FIFO usage.db must fail immediately without blocking
        let fifo_dir = tmp.path().join("fifo_db");
        fs::create_dir_all(&fifo_dir).expect("mkdir");
        let fifo_path = fifo_dir.join(USAGE_DB_FILENAME);
        let status = Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        let err = query_usage_summary_at(&fifo_dir, UsageRange::Days7, now)
            .expect_err("fifo db rejected");
        assert!(matches!(err, CoreError::Fs(FsError::NotRegularFile { .. })));
    }

    #[test]
    fn aggregates_today_7d_30d_and_excludes_out_of_range_and_corrupt_timestamps() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
        let now = parse_utc("2026-05-15T14:30:00Z");

        let events = [
            // Today hour 09 — built-in Antigravity
            make_event(
                "2026-05-15T09:15:00Z",
                "r1",
                "antigravity",
                "builtin",
                "gemini-3.8-pro",
                1000,
                400,
                200,
                50,
                300,
            ),
            // Today hour 14 — BYOM Gemini
            make_event(
                "2026-05-15T14:05:00Z",
                "r2",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                2000,
                1500,
                500,
                100,
                500,
            ),
            // 3 days ago — BYOM Gemini second model
            make_event(
                "2026-05-12T11:00:00Z",
                "r3",
                "gemini",
                "proxy",
                "gemini-4-neon",
                500,
                100,
                150,
                20,
                100,
            ),
            // 20 days ago — inside 30d, outside 7d
            make_event(
                "2026-04-25T08:00:00Z",
                "r4",
                "antigravity",
                "builtin",
                "gemini-3.8-pro",
                400,
                0,
                80,
                0,
                200,
            ),
            // 40 days ago — outside 30d
            make_event(
                "2026-04-05T08:00:00Z",
                "r5",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                9999,
                0,
                999,
                0,
                999,
            ),
            // Extreme future / garbage timestamps — MUST be excluded
            make_event(
                "9999-12-31T23:59:59Z",
                "r6",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                8888,
                0,
                888,
                0,
                888,
            ),
            make_event(
                "../../etc/passwd",
                "r7",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                7777,
                0,
                777,
                0,
                777,
            ),
        ];

        for ev in &events {
            sink.record_checked(ev).expect("record");
        }

        // 1d (Today): r1 + r2, 15 hourly buckets ("00:00"..="14:00")
        let s1d = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("1d");
        assert_eq!(s1d.range, UsageRange::Today);
        assert_eq!(s1d.since_utc, "2026-05-15T00:00:00Z");
        assert_eq!(s1d.totals.requests, 2);
        assert_eq!(s1d.totals.input_tokens, 3000);
        assert_eq!(s1d.totals.cached_tokens, 1900);
        assert_eq!(s1d.totals.output_tokens, 700);
        assert_eq!(s1d.totals.reasoning_tokens, 150);
        assert_eq!(s1d.buckets.len(), 15);
        assert_eq!(s1d.buckets[0].label, "00:00");
        assert_eq!(s1d.buckets[9].label, "09:00");
        assert_eq!(s1d.buckets[9].requests, 1);
        assert_eq!(s1d.buckets[14].label, "14:00");
        assert_eq!(s1d.buckets[14].requests, 1);
        assert_eq!(s1d.by_model.len(), 2);
        assert_eq!(s1d.by_model[0].key, "gemini-4-carbon");
        assert_eq!(s1d.by_model[0].provider, "gemini");
        assert_eq!(s1d.by_model[0].source.as_deref(), Some("proxy"));
        assert_eq!(s1d.by_model[0].model_count, None);
        assert_eq!(s1d.by_model[0].avg_latency_ms, 500);
        assert_eq!(s1d.by_model[1].key, "gemini-3.8-pro");
        assert_eq!(s1d.by_model[1].provider, "antigravity");
        assert_eq!(s1d.by_model[1].source.as_deref(), Some("builtin"));

        // 7d: r1 + r2 + r3, 7 daily buckets ("2026-05-09"..="2026-05-15")
        let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, now).expect("7d");
        assert_eq!(s7d.totals.requests, 3);
        assert_eq!(s7d.totals.input_tokens, 3500);
        assert_eq!(s7d.buckets.len(), 7);
        assert_eq!(s7d.buckets[0].label, "2026-05-09");
        assert_eq!(s7d.buckets[3].label, "2026-05-12");
        assert_eq!(s7d.buckets[3].requests, 1);
        assert_eq!(s7d.buckets[6].label, "2026-05-15");
        assert_eq!(s7d.buckets[6].requests, 2);
        assert_eq!(s7d.by_provider.len(), 2);
        assert_eq!(s7d.by_provider[0].key, "gemini");
        assert_eq!(s7d.by_provider[0].source, None);
        assert_eq!(s7d.by_provider[0].model_count, Some(2));
        assert_eq!(s7d.by_provider[0].avg_latency_ms, 300); // (500 + 100) / 2
        assert_eq!(s7d.by_provider[1].key, "antigravity");
        assert_eq!(s7d.by_provider[1].model_count, Some(1));

        // 30d: r1 + r2 + r3 + r4, 30 daily buckets
        let s30d = query_usage_summary_at(tmp.path(), UsageRange::Days30, now).expect("30d");
        assert_eq!(s30d.totals.requests, 4);
        assert_eq!(s30d.totals.input_tokens, 3900);
        assert_eq!(s30d.buckets.len(), 30);
        assert_eq!(s30d.buckets[0].label, "2026-04-16");
        assert_eq!(s30d.buckets[29].label, "2026-05-15");
        assert_eq!(s30d.by_provider[1].avg_latency_ms, 250); // (300 + 200) / 2
    }

    #[test]
    fn corrupt_hour_and_date_timestamps_excluded_consistently_across_ranges() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
        let now = parse_utc("2026-06-02T14:30:00Z");

        let events = [
            // Valid today
            make_event(
                "2026-06-02T09:00:00Z",
                "ok-1",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                1000,
                500,
                200,
                10,
                100,
            ),
            // Valid today with fractional seconds
            make_event(
                "2026-06-02T14:15:30.456Z",
                "ok-2",
                "antigravity",
                "builtin",
                "gemini-3.8-pro",
                500,
                100,
                100,
                0,
                200,
            ),
            // Valid 3 days ago (in 7d & 30d)
            make_event(
                "2026-05-30T10:00:00Z",
                "ok-3",
                "gemini",
                "proxy",
                "gemini-4-neon",
                300,
                0,
                50,
                0,
                150,
            ),
            // Corrupt hour 99:99:99 today — MUST be excluded from totals, buckets, by_model, by_provider
            make_event(
                "2026-06-02T99:99:99Z",
                "bad-hour-99",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                9999,
                0,
                999,
                0,
                999,
            ),
            // Corrupt hour 24:00:00 today — MUST be excluded
            make_event(
                "2026-06-02T24:00:00Z",
                "bad-hour-24",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                8888,
                0,
                888,
                0,
                888,
            ),
            // Corrupt cross-month day 2026-05-99 inside 7d/30d lexicographic window — MUST be excluded
            make_event(
                "2026-05-99T12:00:00Z",
                "bad-date-99",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                7777,
                0,
                777,
                0,
                777,
            ),
        ];
        for ev in &events {
            sink.record_checked(ev).expect("record");
        }

        for (range, expected_requests, expected_input) in [
            (UsageRange::Today, 2u64, 1500u64),
            (UsageRange::Days7, 3u64, 1800u64),
            (UsageRange::Days30, 3u64, 1800u64),
        ] {
            let summary = query_usage_summary_at(tmp.path(), range, now).expect("summary");
            let bucket_requests: u64 = summary.buckets.iter().map(|b| b.requests).sum();
            let bucket_input: u64 = summary.buckets.iter().map(|b| b.input_tokens).sum();
            let model_requests: u64 = summary.by_model.iter().map(|m| m.requests).sum();
            let provider_requests: u64 = summary.by_provider.iter().map(|p| p.requests).sum();

            assert_eq!(summary.totals.requests, expected_requests, "{range:?}");
            assert_eq!(summary.totals.input_tokens, expected_input, "{range:?}");
            assert_eq!(
                summary.totals.requests, bucket_requests,
                "totals.requests must equal sum(buckets) for {range:?}"
            );
            assert_eq!(
                summary.totals.input_tokens, bucket_input,
                "totals.input_tokens must equal sum(buckets) for {range:?}"
            );
            assert_eq!(summary.totals.requests, model_requests, "{range:?}");
            assert_eq!(summary.totals.requests, provider_requests, "{range:?}");
        }
    }

    #[test]
    fn v2_reconciled_and_normalized_utc_rows_aggregate_without_double_counting() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
        let now = parse_utc("2026-05-15T20:00:00Z");

        // 1. Proxy row followed by matching LS row -> reconciles to 1 row (no double-count).
        let mut proxy_ev = make_event(
            "2026-05-15T10:15:30.999Z",
            "proxy:resp-1",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            1000,
            600,
            200,
            50,
            400,
        );
        proxy_ev.response_id = Some("G4EIa-q1".to_string());
        proxy_ev.telemetry_source = TelemetrySource::Proxy;

        let mut ls_match = make_event(
            "2026-05-15T10:15:31.123Z",
            "ls:conv_q1:1:0",
            "antigravity",
            "builtin",
            "gemini-4-carbon",
            1000,
            600,
            200,
            50,
            420,
        );
        ls_match.response_id = Some("G4EIa-q1".to_string());
        ls_match.conversation_id = Some("conv_q1".to_string());
        ls_match.telemetry_source = TelemetrySource::Ls;

        // 2. LS-only row with non-UTC offset (-07:00) -> normalized to 2026-05-15T18:00:00Z.
        let mut ls_offset = make_event(
            "2026-05-15T11:00:00.456-07:00",
            "ls:conv_q2:2:0",
            "antigravity",
            "builtin",
            "claude-sonnet-4-6",
            2000,
            1000,
            300,
            0,
            600,
        );
        ls_offset.response_id = Some("AJ8Ia-q2".to_string());
        ls_offset.conversation_id = Some("conv_q2".to_string());
        ls_offset.telemetry_source = TelemetrySource::Ls;

        // 3. SIDE_QUESTION clone of ls_offset -> must not double-count.
        let mut side_q = ls_offset.clone();
        side_q.request_id = "ls:conv_sideq:2:0".to_string();
        side_q.conversation_id = Some("conv_sideq".to_string());

        sink.record_batch_checked(&[proxy_ev, ls_match, ls_offset, side_q], None)
            .expect("record v2 batch");

        let s1d = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("1d");
        assert_eq!(s1d.totals.requests, 2);
        assert_eq!(s1d.totals.input_tokens, 3000);
        assert_eq!(s1d.totals.cached_tokens, 1600);
        assert_eq!(s1d.buckets[10].label, "10:00");
        assert_eq!(s1d.buckets[10].requests, 1);
        assert_eq!(s1d.buckets[18].label, "18:00");
        assert_eq!(s1d.buckets[18].requests, 1);

        let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, now).expect("7d");
        assert_eq!(s7d.totals.requests, 2);
        let s30d = query_usage_summary_at(tmp.path(), UsageRange::Days30, now).expect("30d");
        assert_eq!(s30d.totals.requests, 2);
    }

    #[test]
    fn query_by_model_and_provider_groups_all_builtin_models_under_antigravity_separately_from_proxy()
     {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
        let now = parse_utc("2026-05-15T18:00:00Z");

        let events = vec![
            make_event(
                "2026-05-15T10:00:00Z",
                "req-ag-gemini",
                "antigravity",
                "builtin",
                "gemini-4-neon",
                1000,
                500,
                100,
                0,
                200,
            ),
            make_event(
                "2026-05-15T10:01:00Z",
                "req-ag-claude",
                "antigravity",
                "builtin",
                "claude-sonnet-5-5",
                2000,
                1500,
                200,
                0,
                300,
            ),
            make_event(
                "2026-05-15T10:02:00Z",
                "req-ag-openai",
                "antigravity",
                "builtin",
                "gpt-5.2",
                500,
                100,
                50,
                0,
                250,
            ),
            make_event(
                "2026-05-15T10:03:00Z",
                "req-proxy-gemini",
                "gemini",
                "proxy",
                "gemini-4-neon",
                1200,
                600,
                120,
                0,
                180,
            ),
            make_event(
                "2026-05-15T10:04:00Z",
                "req-proxy-codex",
                "openai-codex",
                "proxy",
                "gpt-6.2-sol",
                800,
                200,
                80,
                0,
                220,
            ),
        ];
        sink.record_batch_checked(&events, None).expect("record");

        let summary = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("summary");

        // By provider: single "antigravity" row with all 3 built-in models, plus separate proxy rows.
        assert_eq!(summary.by_provider.len(), 3);
        let ag_prov = summary
            .by_provider
            .iter()
            .find(|r| r.provider == "antigravity")
            .expect("antigravity provider row");
        assert_eq!(ag_prov.model_count, Some(3));
        assert_eq!(ag_prov.requests, 3);
        assert_eq!(ag_prov.input_tokens, 3500);

        let gem_prov = summary
            .by_provider
            .iter()
            .find(|r| r.provider == "gemini")
            .expect("gemini provider row");
        assert_eq!(gem_prov.model_count, Some(1));
        assert_eq!(gem_prov.requests, 1);

        let codex_prov = summary
            .by_provider
            .iter()
            .find(|r| r.provider == "openai-codex")
            .expect("openai-codex provider row");
        assert_eq!(codex_prov.model_count, Some(1));
        assert_eq!(codex_prov.requests, 1);

        // By model: 5 distinct (provider, source, model) rows, keeping builtin vs proxy gemini-4-neon separate.
        assert_eq!(summary.by_model.len(), 5);
        assert!(summary.by_model.iter().any(|r| {
            r.provider == "antigravity"
                && r.source.as_deref() == Some("builtin")
                && r.key == "claude-sonnet-5-5"
        }));
        assert!(summary.by_model.iter().any(|r| {
            r.provider == "antigravity"
                && r.source.as_deref() == Some("builtin")
                && r.key == "gpt-5.2"
        }));
        assert!(summary.by_model.iter().any(|r| {
            r.provider == "antigravity"
                && r.source.as_deref() == Some("builtin")
                && r.key == "gemini-4-neon"
        }));
        assert!(summary.by_model.iter().any(|r| {
            r.provider == "gemini"
                && r.source.as_deref() == Some("proxy")
                && r.key == "gemini-4-neon"
        }));
        assert!(summary.by_model.iter().any(|r| {
            r.provider == "openai-codex"
                && r.source.as_deref() == Some("proxy")
                && r.key == "gpt-6.2-sol"
        }));
    }

    #[test]
    fn query_by_project_and_project_models_match_totals_including_unattributed() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
        let now = parse_utc("2026-05-15T18:00:00Z");

        let events = vec![
            make_event(
                "2026-05-15T10:00:00Z",
                "p-web-1",
                "gemini",
                "proxy",
                "gemini-4-carbon",
                2000,
                1500,
                500,
                100,
                500,
            )
            .with_project(Some("/workspace/acme-web".to_string())),
            make_event(
                "2026-05-15T10:05:00Z",
                "p-web-2",
                "antigravity",
                "builtin",
                "claude-sonnet-5-5",
                1200,
                600,
                300,
                20,
                300,
            )
            .with_project(Some("file:///workspace/acme-web/".to_string())),
            make_event(
                "2026-05-15T10:10:00Z",
                "p-api-1",
                "antigravity",
                "builtin",
                "gemini-3.8-pro",
                1000,
                400,
                200,
                50,
                300,
            )
            .with_project(Some("/workspace/acme-api".to_string())),
            make_event(
                "2026-05-15T10:15:00Z",
                "p-none-1",
                "gemini",
                "proxy",
                "gemini-4-neon",
                500,
                100,
                150,
                20,
                100,
            ),
        ];
        sink.record_batch_checked(&events, None).expect("record");

        let summary = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("summary");

        // Ordered by (input_tokens + output_tokens) DESC: acme-web (4000), acme-api (1200), "" (650)
        assert_eq!(summary.by_project.len(), 3);
        assert_eq!(summary.by_project[0].key, "/workspace/acme-web");
        assert_eq!(summary.by_project[0].provider, "");
        assert_eq!(summary.by_project[0].source, None);
        assert_eq!(summary.by_project[0].model_count, Some(2));
        assert_eq!(summary.by_project[0].requests, 2);
        assert_eq!(summary.by_project[0].input_tokens, 3200);
        assert_eq!(summary.by_project[0].output_tokens, 800);
        assert_eq!(summary.by_project[0].avg_latency_ms, 400);

        assert_eq!(summary.by_project[1].key, "/workspace/acme-api");
        assert_eq!(summary.by_project[1].model_count, Some(1));
        assert_eq!(summary.by_project[1].requests, 1);

        assert_eq!(summary.by_project[2].key, "");
        assert_eq!(summary.by_project[2].model_count, Some(1));
        assert_eq!(summary.by_project[2].requests, 1);

        // Invariant: sum(by_project) == totals across requests & all token dimensions.
        assert_eq!(
            summary.by_project.iter().map(|r| r.requests).sum::<u64>(),
            summary.totals.requests
        );
        assert_eq!(
            summary
                .by_project
                .iter()
                .map(|r| r.input_tokens)
                .sum::<u64>(),
            summary.totals.input_tokens
        );
        assert_eq!(
            summary
                .by_project
                .iter()
                .map(|r| r.cached_tokens)
                .sum::<u64>(),
            summary.totals.cached_tokens
        );
        assert_eq!(
            summary
                .by_project
                .iter()
                .map(|r| r.output_tokens)
                .sum::<u64>(),
            summary.totals.output_tokens
        );
        assert_eq!(
            summary
                .by_project
                .iter()
                .map(|r| r.reasoning_tokens)
                .sum::<u64>(),
            summary.totals.reasoning_tokens
        );

        // by_project_models preserves (project, provider, source, model) granularity for exact USD.
        assert_eq!(summary.by_project_models.len(), 4);
        assert_eq!(
            summary
                .by_project_models
                .iter()
                .map(|r| r.input_tokens)
                .sum::<u64>(),
            summary.totals.input_tokens
        );
        assert!(summary.by_project_models.iter().any(|r| {
            r.project == "/workspace/acme-web"
                && r.provider == "gemini"
                && r.source == "proxy"
                && r.model == "gemini-4-carbon"
                && r.input_tokens == 2000
        }));
        assert!(summary.by_project_models.iter().any(|r| {
            r.project.is_empty()
                && r.provider == "gemini"
                && r.source == "proxy"
                && r.model == "gemini-4-neon"
                && r.input_tokens == 500
        }));
    }

    #[test]
    fn query_usage_summary_with_projects_dir_enriches_agy_display_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_dir = dir.path().join("usage");
        let projects_dir = dir.path().join("projects");
        std::fs::create_dir_all(&projects_dir).expect("mkdir projects");
        std::fs::write(
            projects_dir.join("proj-acme-web.json"),
            r#"{"id":"proj-acme-web","name":"acme-web"}"#,
        )
        .expect("write web json");
        std::fs::write(
            projects_dir.join("proj-acme-cloud.json"),
            r#"{"id":"proj-acme-cloud","name":"acme-org/cloud-app"}"#,
        )
        .expect("write cloud json");

        let sink = SqliteUsageSink::new(usage_dir.clone()).expect("sink");
        let now = DateTime::parse_from_rfc3339("2026-05-15T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);

        let mut e1 = make_event(
            "2026-05-15T10:00:00Z",
            "req-web",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            2000,
            1000,
            400,
            50,
            200,
        );
        e1.project = Some("agy:proj-acme-web".to_string());
        let mut e2 = make_event(
            "2026-05-15T10:05:00Z",
            "req-cloud",
            "antigravity",
            "builtin",
            "gemini-3.8-pro",
            1000,
            400,
            200,
            20,
            150,
        );
        e2.project = Some("agy:proj-acme-cloud".to_string());
        let mut e3 = make_event(
            "2026-05-15T10:10:00Z",
            "req-deleted",
            "gemini",
            "proxy",
            "gemini-4-neon",
            500,
            100,
            100,
            10,
            100,
        );
        e3.project = Some("agy:proj-deleted".to_string());
        let mut e4 = make_event(
            "2026-05-15T10:15:00Z",
            "req-path",
            "gemini",
            "proxy",
            "gemini-4-neon",
            300,
            50,
            50,
            5,
            80,
        );
        e4.project = Some("/workspace/cli-repo".to_string());
        let e5 = make_event(
            "2026-05-15T10:20:00Z",
            "req-none",
            "gemini",
            "proxy",
            "gemini-4-neon",
            100,
            0,
            20,
            0,
            50,
        );

        sink.record_batch_checked(&[e1, e2, e3, e4, e5], None)
            .expect("record events");

        // Enriched query resolves agy: project display names from projects_dir.
        let enriched = query_usage_summary_with_projects_dir(
            &usage_dir,
            UsageRange::Days7,
            now,
            Some(&projects_dir),
        )
        .expect("enriched summary");
        let name_for = |key: &str| {
            enriched
                .by_project
                .iter()
                .find(|r| r.key == key)
                .expect("project row")
                .project_display_name
                .as_deref()
        };
        assert_eq!(name_for("agy:proj-acme-web"), Some("acme-web"));
        assert_eq!(name_for("agy:proj-acme-cloud"), Some("acme-org/cloud-app"));
        assert_eq!(name_for("agy:proj-deleted"), None);
        assert_eq!(name_for("/workspace/cli-repo"), None);
        assert_eq!(name_for(""), None);

        // Hermetic default query_usage_summary_at passes None -> project_display_name stays None.
        let hermetic =
            query_usage_summary_at(&usage_dir, UsageRange::Days7, now).expect("hermetic summary");
        assert!(
            hermetic
                .by_project
                .iter()
                .all(|r| r.project_display_name.is_none())
        );
    }

    #[test]
    fn aggregates_cache_write_tokens_on_v4_and_v2_falls_back_to_zero_on_v1_and_omits_zero_from_json()
     {
        let dir = TempDir::new().expect("temp dir");
        let usage_dir = dir.path().join("v4");
        let sink = SqliteUsageSink::new(usage_dir.clone()).expect("sink");
        let mut e1 = make_event(
            "2026-05-15T10:00:00Z",
            "req-cw-1",
            "opencode-go",
            "proxy",
            "ocgo-claude-haiku-5-5",
            6003,
            0,
            79,
            20,
            120,
        )
        .with_cache_write_tokens(5983);
        e1.project = Some("/workspace/demo".to_string());
        let mut e2 = make_event(
            "2026-05-15T10:05:00Z",
            "req-cw-2",
            "opencode-go",
            "proxy",
            "ocgo-claude-haiku-5-5",
            6003,
            5983,
            79,
            20,
            80,
        );
        e2.project = Some("/workspace/demo".to_string());
        sink.record_batch_checked(&[e1, e2], None)
            .expect("record batch");

        let now = chrono::DateTime::parse_from_rfc3339("2026-05-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let summary = query_usage_summary_at(&usage_dir, UsageRange::Days7, now).expect("v4");
        assert_eq!(summary.totals.cache_write_tokens, 5983);
        assert_eq!(
            summary
                .buckets
                .iter()
                .find(|b| b.label == "2026-05-15")
                .unwrap()
                .cache_write_tokens,
            5983
        );
        assert_eq!(summary.by_model[0].cache_write_tokens, 5983);
        assert_eq!(summary.by_provider[0].cache_write_tokens, 5983);
        assert_eq!(summary.by_project[0].cache_write_tokens, 5983);
        assert_eq!(summary.by_project_models[0].cache_write_tokens, 5983);

        let json_val = serde_json::to_value(&summary).expect("serialize v4");
        assert_eq!(json_val["totals"]["cache_write_tokens"], 5983);
        assert_eq!(json_val["by_model"][0]["cache_write_tokens"], 5983);
        // Zero day bucket omits `cache_write_tokens`.
        assert!(json_val["buckets"][0].get("cache_write_tokens").is_none());

        // Real legacy v2 database (HAS `cache_write_tokens`, no `project` column) preserves values.
        let v2_dir = dir.path().join("v2");
        fs::create_dir_all(&v2_dir).unwrap();
        let v2_db = v2_dir.join(USAGE_DB_FILENAME);
        let conn_v2 = Connection::open(&v2_db).unwrap();
        conn_v2
            .execute_batch(
                "PRAGMA user_version = 2;
                 CREATE TABLE usage_events (
                     id                      INTEGER PRIMARY KEY AUTOINCREMENT,
                     timestamp_utc           TEXT    NOT NULL,
                     request_id              TEXT    NOT NULL UNIQUE,
                     provider                TEXT    NOT NULL,
                     model                   TEXT    NOT NULL,
                     input_tokens            INTEGER NOT NULL CHECK (input_tokens >= 0),
                     output_tokens           INTEGER NOT NULL CHECK (output_tokens >= 0),
                     cached_tokens           INTEGER NOT NULL CHECK (cached_tokens >= 0),
                     reasoning_tokens        INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
                     latency_ms              INTEGER NOT NULL CHECK (latency_ms >= 0),
                     source                  TEXT    NOT NULL,
                     response_id             TEXT,
                     conversation_id         TEXT,
                     root_conversation_id    TEXT,
                     parent_conversation_id  TEXT,
                     cache_write_tokens      INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0),
                     ttft_ms                 INTEGER CHECK (ttft_ms IS NULL OR ttft_ms >= 0),
                     model_display_name      TEXT,
                     telemetry_source        TEXT    NOT NULL DEFAULT 'proxy'
                                             CHECK (telemetry_source IN ('proxy', 'ls', 'reconciled')),
                     cascade_step_index      INTEGER CHECK (cascade_step_index IS NULL OR cascade_step_index >= 0)
                 );
                 INSERT INTO usage_events (
                     request_id, timestamp_utc, provider, model, input_tokens, output_tokens,
                     cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens
                 ) VALUES (
                     'req-v2', '2026-05-15T10:00:00Z', 'opencode-go', 'ocgo-claude-haiku-5-5',
                     500, 20, 50, 5, 40, 'proxy', 321
                 );",
            )
            .unwrap();
        drop(conn_v2);

        let v2_summary = query_usage_summary_at(&v2_dir, UsageRange::Days7, now).expect("v2");
        assert_eq!(v2_summary.totals.cache_write_tokens, 321);
        assert_eq!(
            v2_summary
                .buckets
                .iter()
                .find(|b| b.label == "2026-05-15")
                .unwrap()
                .cache_write_tokens,
            321
        );
        assert_eq!(v2_summary.by_model[0].cache_write_tokens, 321);
        assert_eq!(v2_summary.by_provider[0].cache_write_tokens, 321);
        assert_eq!(v2_summary.by_project[0].cache_write_tokens, 321);
        assert_eq!(v2_summary.by_project_models[0].cache_write_tokens, 321);

        // Real legacy v1 database (no `cache_write_tokens` or `project` column) returns 0 cleanly.
        let v1_dir = dir.path().join("v1");
        fs::create_dir_all(&v1_dir).unwrap();
        let v1_db = v1_dir.join(USAGE_DB_FILENAME);
        let conn_v1 = Connection::open(&v1_db).unwrap();
        conn_v1
            .execute_batch(
                "PRAGMA user_version = 1;
                 CREATE TABLE usage_events (
                     id               INTEGER PRIMARY KEY AUTOINCREMENT,
                     timestamp_utc    TEXT    NOT NULL,
                     request_id       TEXT    NOT NULL UNIQUE,
                     provider         TEXT    NOT NULL,
                     model            TEXT    NOT NULL,
                     input_tokens     INTEGER NOT NULL CHECK (input_tokens >= 0),
                     output_tokens    INTEGER NOT NULL CHECK (output_tokens >= 0),
                     cached_tokens    INTEGER NOT NULL CHECK (cached_tokens >= 0),
                     reasoning_tokens INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
                     latency_ms       INTEGER NOT NULL CHECK (latency_ms >= 0),
                     source           TEXT    NOT NULL
                 );
                 INSERT INTO usage_events (
                     request_id, timestamp_utc, provider, model, input_tokens, output_tokens,
                     cached_tokens, reasoning_tokens, latency_ms, source
                 ) VALUES (
                     'req-v1', '2026-05-15T10:00:00Z', 'gemini', 'gemini-4-neon',
                     100, 20, 50, 5, 40, 'proxy'
                 );",
            )
            .unwrap();
        drop(conn_v1);

        let v1_summary = query_usage_summary_at(&v1_dir, UsageRange::Days7, now).expect("v1");
        assert_eq!(v1_summary.totals.cache_write_tokens, 0);
        assert_eq!(v1_summary.by_model[0].cache_write_tokens, 0);
        assert_eq!(v1_summary.by_provider[0].cache_write_tokens, 0);
        assert_eq!(v1_summary.by_project[0].cache_write_tokens, 0);
        assert_eq!(v1_summary.by_project_models[0].cache_write_tokens, 0);
        let v1_json = serde_json::to_value(&v1_summary).expect("serialize v1");
        assert!(v1_json["totals"].get("cache_write_tokens").is_none());
        assert!(v1_json["by_model"][0].get("cache_write_tokens").is_none());
    }
}
