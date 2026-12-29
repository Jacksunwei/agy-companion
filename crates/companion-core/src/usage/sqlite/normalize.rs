use rusqlite::{Connection, TransactionBehavior, params};

use super::SqliteUsageSink;
use crate::config::CoreError;
use crate::fs_safe;
use crate::models::lookup_static_placeholder;
use crate::usage::{
    canonicalize_project_path, canonicalize_usage_model_or_display, is_custom_provider_key,
};

fn canonicalize_persisted_model(raw: &str) -> Option<String> {
    let canonical = canonicalize_usage_model_or_display(raw);
    (canonical != raw).then_some(canonical)
}

impl SqliteUsageSink {
    pub(super) fn normalize_historical_rows_on_connection(
        &self,
        conn: &mut Connection,
    ) -> Result<usize, CoreError> {
        let has_legacy_provider_or_placeholder: bool = conn
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM usage_events
                    WHERE (
                        telemetry_source IN ('ls', 'reconciled')
                        AND provider = 'gemini'
                        AND (
                            (
                                (LOWER(model) LIKE 'gpt-%' OR LOWER(model) LIKE 'companion/gpt-%')
                                AND LOWER(model) NOT LIKE 'gpt-oss%'
                                AND LOWER(model) NOT LIKE 'companion/gpt-oss%'
                            )
                            OR LOWER(model) LIKE 'codex-%'
                            OR LOWER(model) LIKE 'companion/codex-%'
                            OR LOWER(model) LIKE 'ocgo-%'
                            OR LOWER(model) LIKE 'companion/ocgo-%'
                        )
                    )
                    OR provider IN ('vertex_claude', 'vertex_openai')
                    OR model LIKE 'MODEL_PLACEHOLDER_M%'
                    OR (model != '' AND model NOT GLOB '*[^0-9]*')
                ) OR EXISTS(
                    SELECT 1 FROM observed_models
                    WHERE provider IN ('vertex_claude', 'vertex_openai')
                )",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .map_err(|err| self.db_error(err))?;

        let collect_model_rewrites =
            |table: &str| -> Result<Vec<(String, String, String)>, CoreError> {
                let sql = format!("SELECT DISTINCT provider, model FROM {table}");
                let mut stmt = conn.prepare(&sql).map_err(|err| self.db_error(err))?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| self.db_error(err))?;
                let mut rewrites = Vec::new();
                for row in rows {
                    let (provider, raw_model) = row.map_err(|err| self.db_error(err))?;
                    if provider == "opencode-go" || is_custom_provider_key(&provider) {
                        continue;
                    }
                    if let Some(canonical) = canonicalize_persisted_model(&raw_model) {
                        rewrites.push((canonical, provider, raw_model));
                    }
                }
                Ok(rewrites)
            };

        let usage_model_rewrites = collect_model_rewrites("usage_events")?;
        let observed_model_rewrites = collect_model_rewrites("observed_models")?;

        let mut total_updated = 0usize;
        if has_legacy_provider_or_placeholder
            || !usage_model_rewrites.is_empty()
            || !observed_model_rewrites.is_empty()
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| self.db_error(err))?;

            let mut updated = 0usize;

            if !usage_model_rewrites.is_empty() {
                let mut update_model_stmt = tx
                    .prepare(
                        "UPDATE usage_events SET model = ?1 WHERE provider = ?2 AND model = ?3",
                    )
                    .map_err(|err| self.db_error(err))?;
                for (canonical, provider, raw_model) in usage_model_rewrites {
                    let count = update_model_stmt
                        .execute(params![canonical, provider, raw_model])
                        .map_err(|err| self.db_error(err))?;
                    updated = updated.saturating_add(count);
                }
            }

            updated = updated.saturating_add(
                tx.execute(
                    "UPDATE usage_events
                     SET provider = 'openai-codex'
                     WHERE telemetry_source IN ('ls', 'reconciled')
                       AND provider = 'gemini'
                       AND (
                           (
                               (LOWER(model) LIKE 'gpt-%' OR LOWER(model) LIKE 'companion/gpt-%')
                               AND LOWER(model) NOT LIKE 'gpt-oss%'
                               AND LOWER(model) NOT LIKE 'companion/gpt-oss%'
                           )
                           OR LOWER(model) LIKE 'codex-%'
                           OR LOWER(model) LIKE 'companion/codex-%'
                       )",
                    [],
                )
                .map_err(|err| self.db_error(err))?,
            );

            updated = updated.saturating_add(
                tx.execute(
                    "UPDATE usage_events
                     SET provider = 'opencode-go'
                     WHERE telemetry_source IN ('ls', 'reconciled')
                       AND provider = 'gemini'
                       AND (
                           LOWER(model) LIKE 'ocgo-%'
                           OR LOWER(model) LIKE 'companion/ocgo-%'
                       )",
                    [],
                )
                .map_err(|err| self.db_error(err))?,
            );

            updated = updated.saturating_add(
                tx.execute(
                    "UPDATE usage_events
                     SET provider = 'antigravity'
                     WHERE provider IN ('vertex_claude', 'vertex_openai')",
                    [],
                )
                .map_err(|err| self.db_error(err))?,
            );

            tx.execute(
                "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc)
                 SELECT 'antigravity', model, MAX(compaction_limit_tokens), MAX(updated_at_utc)
                 FROM observed_models
                 WHERE provider IN ('vertex_claude', 'vertex_openai')
                 GROUP BY model
                 ON CONFLICT(provider, model) DO UPDATE SET
                     compaction_limit_tokens = CASE
                         WHEN observed_models.compaction_limit_tokens IS NULL THEN excluded.compaction_limit_tokens
                         WHEN excluded.compaction_limit_tokens IS NULL THEN observed_models.compaction_limit_tokens
                         ELSE MAX(observed_models.compaction_limit_tokens, excluded.compaction_limit_tokens)
                     END,
                     updated_at_utc = MAX(observed_models.updated_at_utc, excluded.updated_at_utc)",
                [],
            )
            .map_err(|err| self.db_error(err))?;
            updated = updated.saturating_add(
                tx.execute(
                    "DELETE FROM observed_models
                     WHERE provider IN ('vertex_claude', 'vertex_openai')",
                    [],
                )
                .map_err(|err| self.db_error(err))?,
            );

            let placeholder_models: Vec<String> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT DISTINCT model FROM usage_events
                         WHERE model LIKE 'MODEL_PLACEHOLDER_M%'
                            OR (model != '' AND model NOT GLOB '*[^0-9]*')",
                    )
                    .map_err(|err| self.db_error(err))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|err| self.db_error(err))?;
                let mut list = Vec::new();
                for row in rows {
                    list.push(row.map_err(|err| self.db_error(err))?);
                }
                list
            };

            if !placeholder_models.is_empty() {
                let mut update_stmt = tx
                    .prepare(
                        "UPDATE usage_events
                         SET model = ?1,
                             model_display_name = COALESCE(model_display_name, ?2)
                         WHERE model = ?3",
                    )
                    .map_err(|err| self.db_error(err))?;
                for raw_model in placeholder_models {
                    if let Some(mapped) = lookup_static_placeholder(&raw_model) {
                        let count = update_stmt
                            .execute(params![mapped.model_id, mapped.display_name, raw_model])
                            .map_err(|err| self.db_error(err))?;
                        updated = updated.saturating_add(count);
                    }
                }
            }

            if !observed_model_rewrites.is_empty() {
                let mut upsert_obs_stmt = tx
                    .prepare(
                        "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc)
                         SELECT provider, ?1, compaction_limit_tokens, updated_at_utc
                         FROM observed_models
                         WHERE provider = ?2 AND model = ?3
                         ON CONFLICT(provider, model) DO UPDATE SET
                             compaction_limit_tokens = CASE
                                 WHEN observed_models.compaction_limit_tokens IS NULL THEN excluded.compaction_limit_tokens
                                 WHEN excluded.compaction_limit_tokens IS NULL THEN observed_models.compaction_limit_tokens
                                 ELSE MAX(observed_models.compaction_limit_tokens, excluded.compaction_limit_tokens)
                             END,
                             updated_at_utc = MAX(observed_models.updated_at_utc, excluded.updated_at_utc)",
                    )
                    .map_err(|err| self.db_error(err))?;
                let mut delete_obs_stmt = tx
                    .prepare("DELETE FROM observed_models WHERE provider = ?1 AND model = ?2")
                    .map_err(|err| self.db_error(err))?;
                for (canonical, provider, raw_model) in observed_model_rewrites {
                    upsert_obs_stmt
                        .execute(params![canonical, provider, raw_model])
                        .map_err(|err| self.db_error(err))?;
                    let deleted = delete_obs_stmt
                        .execute(params![provider, raw_model])
                        .map_err(|err| self.db_error(err))?;
                    updated = updated.saturating_add(deleted);
                }
            }

            tx.commit().map_err(|err| self.db_error(err))?;
            total_updated = updated;
        }

        let worktree_updated = self.normalize_worktree_projects_on_connection(conn)?;
        Ok(total_updated.saturating_add(worktree_updated))
    }

    fn normalize_worktree_projects_on_connection(
        &self,
        conn: &mut Connection,
    ) -> Result<usize, CoreError> {
        let distinct_projects: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT DISTINCT project FROM usage_events WHERE project IS NOT NULL")
                .map_err(|err| self.db_error(err))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|err| self.db_error(err))?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row.map_err(|err| self.db_error(err))?);
            }
            list
        };

        let mut rewrites: Vec<(String, String)> = Vec::new();
        for raw_project in distinct_projects {
            if let Some(canonical) = canonicalize_project_path(&raw_project)
                && canonical != raw_project
            {
                rewrites.push((canonical, raw_project));
            }
        }

        if rewrites.is_empty() {
            return Ok(0);
        }

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| self.db_error(err))?;
        let mut updated = 0usize;
        {
            let mut update_stmt = tx
                .prepare("UPDATE usage_events SET project = ?1 WHERE project = ?2")
                .map_err(|err| self.db_error(err))?;
            for (canonical, raw_project) in rewrites {
                let count = update_stmt
                    .execute(params![canonical, raw_project])
                    .map_err(|err| self.db_error(err))?;
                updated = updated.saturating_add(count);
            }
        }
        tx.commit().map_err(|err| self.db_error(err))?;
        Ok(updated)
    }

    pub fn normalize_historical_rows(&self) -> Result<usize, CoreError> {
        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(ref mut conn) = *conn_guard {
            let updated = self.normalize_historical_rows_on_connection(conn)?;
            if updated > 0 {
                self.tighten_sqlite_file_permissions(true)?;
            }
            return Ok(updated);
        }

        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(0);
        }
        if self.validate_sqlite_paths()?.is_none() {
            return Ok(0);
        }

        let (conn, updated) = self.open_rw_connection_with_normalize_count()?;
        *conn_guard = Some(conn);
        if updated > 0 {
            self.tighten_sqlite_file_permissions(true)?;
        }
        Ok(updated)
    }
}
