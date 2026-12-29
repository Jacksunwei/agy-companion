use std::path::{Path, PathBuf};

use rusqlite::{TransactionBehavior, params};

use super::{SqliteUsageSink, should_invalidate_connection};
use crate::config::CoreError;
use crate::fs_safe;
use crate::usage::{
    canonicalize_project_path, is_agy_project_key, is_agy_worktree_path, normalize_utc_timestamp,
    sanitize_conversation_id,
};

impl SqliteUsageSink {
    pub fn prune_stale_watermarks(&self, cutoff_utc: &str) -> Result<usize, CoreError> {
        let cutoff = normalize_utc_timestamp(cutoff_utc).unwrap_or_else(|| cutoff_utc.to_string());

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if conn_guard.is_none() {
            if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
                return Ok(0);
            }
            if self.validate_sqlite_paths()?.is_none() {
                return Ok(0);
            }
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let delete_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let deleted = tx.execute(
                    "DELETE FROM ls_sync_watermarks WHERE updated_at_utc < ?1",
                    params![cutoff],
                )?;
                tx.commit()?;
                Ok(deleted)
            })()
        };

        let deleted = match delete_res {
            Ok(n) => n,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if let Err(err) = self.tighten_sqlite_file_permissions(true) {
            *conn_guard = None;
            return Err(err);
        }

        Ok(deleted)
    }

    /// Backfills `project` on existing `usage_events` rows matching `conversation_id` or
    /// `root_conversation_id`.
    ///
    /// - When `project` is an authoritative `agy:<project_id>` key, upgrades `NULL`, worktree
    ///   paths, and legacy raw repo paths (never downgrading an existing `agy:` key).
    /// - When `project` resolves to a canonical non-worktree path, upgrades both `project IS NULL`
    ///   rows and stale unresolved `/.gemini/antigravity/worktrees/%` rows (never downgrading an
    ///   existing `agy:` key).
    ///
    /// Lazy: returns `Ok(0)` without creating files if `usage_dir` or `usage.db` does not exist,
    /// or if either `conversation_id` or `project` fails sanitization.
    pub fn backfill_project_for_conversation(
        &self,
        conversation_id: &str,
        project: &str,
    ) -> Result<usize, CoreError> {
        let Some(sanitized_cid) = sanitize_conversation_id(conversation_id) else {
            return Ok(0);
        };
        let Some(canonical_project) = canonicalize_project_path(project) else {
            return Ok(0);
        };
        let is_agy = is_agy_project_key(&canonical_project);
        let upgrade_worktree = !is_agy_worktree_path(&canonical_project);

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if conn_guard.is_none() {
            if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
                return Ok(0);
            }
            if self.validate_sqlite_paths()?.is_none() {
                return Ok(0);
            }
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let update_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let sql = if is_agy {
                    "UPDATE usage_events SET project = ?1 \
                     WHERE (conversation_id = ?2 OR root_conversation_id = ?2) \
                       AND (project IS NULL OR project NOT LIKE 'agy:%')"
                } else if upgrade_worktree {
                    "UPDATE usage_events SET project = ?1 \
                     WHERE (conversation_id = ?2 OR root_conversation_id = ?2) \
                       AND (project IS NULL \
                            OR project LIKE '%/.gemini/antigravity/worktrees/%' \
                            OR project LIKE '%/.gemini/antigravity-cli/worktrees/%')"
                } else {
                    "UPDATE usage_events SET project = ?1 \
                     WHERE project IS NULL AND (conversation_id = ?2 OR root_conversation_id = ?2)"
                };
                let updated = tx.execute(sql, params![canonical_project, sanitized_cid])?;
                tx.commit()?;
                Ok(updated)
            })()
        };

        let updated = match update_res {
            Ok(n) => n,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if updated > 0
            && let Err(err) = self.tighten_sqlite_file_permissions(true)
        {
            *conn_guard = None;
            return Err(err);
        }

        Ok(updated)
    }

    /// Repairs `root_conversation_id` on the rows of `conversation_id`.
    ///
    /// Used when a child's root becomes knowable only after its parent's summary arrives: the
    /// child's rows were written with a NULL root and are corrected here. Indexed single-
    /// conversation `UPDATE`, idempotent via `IS NOT`, and scoped so no other conversation's
    /// rows are ever rewritten. Lazy: returns `Ok(0)` without creating files if `usage_dir` or
    /// `usage.db` does not exist, or if either id fails sanitization.
    ///
    /// `root_conversation_id` may equal `conversation_id`: that is the root of a parentless
    /// conversation, which is exactly what the read model derives for it.
    pub fn repair_root_for_conversation(
        &self,
        conversation_id: &str,
        root_conversation_id: &str,
    ) -> Result<usize, CoreError> {
        let Some(sanitized_cid) = sanitize_conversation_id(conversation_id) else {
            return Ok(0);
        };
        let Some(sanitized_root) = sanitize_conversation_id(root_conversation_id) else {
            return Ok(0);
        };
        // `root == conversation` is the correct value for a parentless conversation — it is
        // what the read model derives — so it is written, not rejected.

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if conn_guard.is_none() {
            if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
                return Ok(0);
            }
            if self.validate_sqlite_paths()?.is_none() {
                return Ok(0);
            }
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let update_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let updated = tx.execute(
                    "UPDATE usage_events SET root_conversation_id = ?1 \
                     WHERE conversation_id = ?2 AND root_conversation_id IS NOT ?1",
                    params![sanitized_root, sanitized_cid],
                )?;
                tx.commit()?;
                Ok(updated)
            })()
        };

        let updated = match update_res {
            Ok(n) => n,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if updated > 0
            && let Err(err) = self.tighten_sqlite_file_permissions(true)
        {
            *conn_guard = None;
            return Err(err);
        }

        Ok(updated)
    }

    /// Batch-backfills historical `usage_events` rows whose `project` is `NULL` or not yet an
    /// authoritative `agy:<project_id>` key using Antigravity's read-only
    /// `conversation_summaries.db` files in priority order.
    ///
    /// Lazy & fail-open: returns `Ok(0)` without creating files if `usage.db` or all `summaries_dbs`
    /// are missing or have no matching rows.
    pub fn backfill_agy_projects_from_summaries_dbs(
        &self,
        summaries_dbs: &[PathBuf],
    ) -> Result<usize, CoreError> {
        if summaries_dbs.is_empty() {
            return Ok(0);
        }

        let candidate_ids: Vec<String> = {
            let mut conn_guard = self
                .conn
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            if conn_guard.is_none() {
                if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
                    return Ok(0);
                }
                if self.validate_sqlite_paths()?.is_none() {
                    return Ok(0);
                }
                *conn_guard = Some(self.open_rw_connection()?);
            }

            let conn = conn_guard
                .as_ref()
                .expect("connection initialized immediately above");
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT cid FROM ( \
                         SELECT conversation_id AS cid FROM usage_events \
                          WHERE conversation_id IS NOT NULL \
                            AND (project IS NULL OR project NOT LIKE 'agy:%') \
                         UNION \
                         SELECT root_conversation_id AS cid FROM usage_events \
                          WHERE root_conversation_id IS NOT NULL \
                            AND (project IS NULL OR project NOT LIKE 'agy:%') \
                     )",
                )
                .map_err(|err| self.db_error(err))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|err| self.db_error(err))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row.map_err(|err| self.db_error(err))?);
            }
            ids
        };

        if candidate_ids.is_empty() {
            return Ok(0);
        }

        let resolved = crate::usage::agy_projects::load_conversation_agy_projects_from_dbs(
            summaries_dbs,
            &candidate_ids,
        );
        if resolved.is_empty() {
            return Ok(0);
        }

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if conn_guard.is_none() {
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let update_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut updated = 0usize;
                {
                    let mut by_conv_stmt = tx.prepare(
                        "UPDATE usage_events SET project = ?1 \
                         WHERE conversation_id = ?2 \
                           AND (project IS NULL OR project NOT LIKE 'agy:%')",
                    )?;
                    for (cid, agy_key) in &resolved {
                        updated =
                            updated.saturating_add(by_conv_stmt.execute(params![agy_key, cid])?);
                    }
                }
                {
                    let mut by_root_stmt = tx.prepare(
                        "UPDATE usage_events SET project = ?1 \
                         WHERE root_conversation_id = ?2 \
                           AND (project IS NULL OR project NOT LIKE 'agy:%')",
                    )?;
                    for (cid, agy_key) in &resolved {
                        updated =
                            updated.saturating_add(by_root_stmt.execute(params![agy_key, cid])?);
                    }
                }
                tx.commit()?;
                Ok(updated)
            })()
        };

        let updated = match update_res {
            Ok(n) => n,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if updated > 0
            && let Err(err) = self.tighten_sqlite_file_permissions(true)
        {
            *conn_guard = None;
            return Err(err);
        }

        Ok(updated)
    }

    /// Batch-backfills historical `usage_events` rows from a single `conversation_summaries.db`.
    pub fn backfill_agy_projects_from_summaries_db(
        &self,
        summaries_db: &Path,
    ) -> Result<usize, CoreError> {
        self.backfill_agy_projects_from_summaries_dbs(&[summaries_db.to_path_buf()])
    }
}
