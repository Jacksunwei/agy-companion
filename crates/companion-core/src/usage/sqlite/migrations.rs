use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, TransactionBehavior, params};

use super::SqliteUsageSink;
use crate::config::CoreError;
use crate::opencode_go::{OpenCodeGoApi, find_opencode_go_model, split_opencode_go_effort_suffix};
use crate::usage::canonicalize_usage_model_for_provider;

pub(super) const FIX_OPENAI_REASONING_DOUBLE_COUNT_V1: &str =
    "fix_openai_reasoning_double_count_v1";

fn is_opencode_go_messages_model(raw_model: &str) -> bool {
    let lower = raw_model.to_ascii_lowercase();
    let canon = canonicalize_usage_model_for_provider("opencode-go", &lower);
    let (base, _) = split_opencode_go_effort_suffix(&canon);
    let base_lower = base.to_ascii_lowercase();
    base_lower == "claude"
        || base_lower.starts_with("claude-")
        || find_opencode_go_model(&base_lower).is_some_and(|m| m.api == OpenCodeGoApi::Messages)
        || matches!(
            base_lower.as_str(),
            "qwen4-max" | "qwen3.8-max" | "qwen3.8-flash" | "qwen3.7-plus" | "minimax-m3"
        )
}

impl SqliteUsageSink {
    pub(super) fn apply_usage_migrations_on_connection(
        &self,
        conn: &mut Connection,
    ) -> Result<(), CoreError> {
        let already_applied: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM usage_migrations WHERE name = ?1)",
                params![FIX_OPENAI_REASONING_DOUBLE_COUNT_V1],
                |row| row.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .map_err(|err| self.db_error(err))?;
        if already_applied {
            return Ok(());
        }

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|err| self.db_error(err))?;

        let applied_in_tx: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM usage_migrations WHERE name = ?1)",
                params![FIX_OPENAI_REASONING_DOUBLE_COUNT_V1],
                |row| row.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .map_err(|err| self.db_error(err))?;
        if applied_in_tx {
            return Ok(());
        }

        tx.execute(
            "UPDATE usage_events
             SET output_tokens = output_tokens - reasoning_tokens
             WHERE provider IN ('openai-codex', 'openrouter')
               AND reasoning_tokens > 0
               AND output_tokens >= reasoning_tokens",
            [],
        )
        .map_err(|err| self.db_error(err))?;

        let opencode_models_to_migrate: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT DISTINCT model
                     FROM usage_events
                     WHERE provider = 'opencode-go'
                       AND reasoning_tokens > 0
                       AND output_tokens >= reasoning_tokens",
                )
                .map_err(|err| self.db_error(err))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|err| self.db_error(err))?;
            let mut models = Vec::new();
            for row in rows {
                let raw_model = row.map_err(|err| self.db_error(err))?;
                if !is_opencode_go_messages_model(&raw_model) {
                    models.push(raw_model);
                }
            }
            models
        };

        if !opencode_models_to_migrate.is_empty() {
            let mut update_stmt = tx
                .prepare(
                    "UPDATE usage_events
                     SET output_tokens = output_tokens - reasoning_tokens
                     WHERE provider = 'opencode-go'
                       AND model = ?1
                       AND reasoning_tokens > 0
                       AND output_tokens >= reasoning_tokens",
                )
                .map_err(|err| self.db_error(err))?;
            for raw_model in opencode_models_to_migrate {
                update_stmt
                    .execute(params![raw_model])
                    .map_err(|err| self.db_error(err))?;
            }
        }

        let now_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        tx.execute(
            "INSERT INTO usage_migrations (name, applied_at_utc) VALUES (?1, ?2)",
            params![FIX_OPENAI_REASONING_DOUBLE_COUNT_V1, now_utc],
        )
        .map_err(|err| self.db_error(err))?;

        tx.commit().map_err(|err| self.db_error(err))?;
        Ok(())
    }
}
