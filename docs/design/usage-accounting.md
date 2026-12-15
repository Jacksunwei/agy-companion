---
status: canonical
last_verified: 2026-12-15
---

# Usage accounting

How the Monitor decides what a conversation has cost, and which parts of the system are
allowed to answer that question.

## The invariant

`usage_events` in `usage.db` is the only source of a session number, and stores **metadata and counters only** — never prompt, response, tool, or conversation summary text (per [`docs/CHARTER.md`](../CHARTER.md) `C1`/`S9`). One function reads it
for a scope — `companion_core::usage::session::query_session_usage` — and everything the
panel prints (calls, input, cached %, output, reasoning, by-model rows, cost) is derived
from its result. Within one result, `totals ≡ Σ by_model`, so the footer can never disagree
with the rows above it.

The in-memory fold (`crates/companion-cli/src/ls_collector.rs`) is demoted to **gauges**: the
latest prompt's occupancy, the context/compaction window, the cache-hit / cold-start /
cache-break dots, and model display names. It must never produce a total. The renderer
enforces this by shape: `buildConversationCard(sessionUsage)` and `buildByModelCard(sessionUsage)`
are handed the log payload and have no access to `stats`.

## Scope

A session is the focused conversation **plus its descendant set, over all history**:

```sql
WITH RECURSIVE tree(cid) AS (
    SELECT ?1 WHERE EXISTS (SELECT 1 FROM usage_events
                             WHERE conversation_id = ?1 OR parent_conversation_id = ?1)
    UNION
    SELECT e.conversation_id FROM usage_events e
      JOIN tree t ON e.parent_conversation_id = t.cid
     WHERE e.conversation_id IS NOT NULL
)
SELECT … FROM usage_events WHERE conversation_id IN (SELECT cid FROM tree)
```

There is no `timestamp_utc` predicate and no `LIMIT`. A window is what made the old numbers
shrink mid-session; a cap is what made them shrink as sub-agents spawned.

## Why parent edges, not `root_conversation_id`

`root_conversation_id` is a derivation written from the spawning summary, and when the
summary omits the root the writer stored the **direct parent** instead — 26% of legacy rows
on the reporting user's log. A `WHERE root_conversation_id = ?` query therefore returns 651
of 1 321 calls and silently drops depth-2+ sub-agents. `parent_conversation_id` is a fact
about the child, correct regardless of ingestion order, so membership is resolved from the
edges and no row's own attribution decides it. New rows write the true root or `NULL`
never the parent; `NULL` is detectable and repairable, a wrong root is not.

## States

| Cause | Payload | Label |
|---|---|---|
| no telemetry yet | `null` (unscoped) | `Waiting for Antigravity to connect` |
| no conversation scope | `null` | `No calls yet · waiting for your first response` |
| log exists, unreadable | `null` | `Usage log unavailable · partial` — no numbers, no `$0.00`, no `0%` |
| fresh install / no calls | `Some`, `totals.requests == 0` | `No calls yet · waiting for your first response` |
| totals present | `Some` | the numbers |

Two scopes are on screen, each with one figure: the top card's **main thread** (its foot,
`Est. cost`) and the by-model card's **whole tree** (its header, next to
`Overall usage`). `main = Σ(row.total − row.subagent)`, `tree = Σ(row.total)`. A partially
priced session renders `≥ $X` and carries the unpriced count in the element's title. There is
no freshness line: the cost foot does not narrate when the log was last written.

A sub-agent focus is labelled `Sub-agent of <root>`. Totals are never clamped: a shrinking
number is a scope bug and must be visible.

## Performance envelope

Cost tracks the **session's** rows, not the log's. A conversation with ~1.5k calls reads in
1–2 ms at any DB size; a single session of ~100k rows is the knee (~85 ms) and would justify
a rebuildable per-conversation rollup. Two partial indexes back the walk
(`idx_usage_events_parent_conv`, plus the existing conversation/root indexes) and are applied
on read-write open, so `USAGE_DB_SCHEMA_VERSION` stays at 4 — a bump would lock older builds
out of the user's log. Every change here reverts with `git revert` and no data migration.

## Canonical routing attribution & OpenCode Go normalization

With unified `<provider_code>--<escaped>[~e<effort>]` routing slugs ([ADR 0003](../decisions/0003-canonical-model-routing-slug.md)), all providers persist `(provider, bare_upstream_model)` cleanly into `usage_events` and `observed_models` without leaking routing prefixes or corrupting hyphenated model names:

- **Proxy & `ProxyStats` write path:** `routes/gemini.rs` (`UsageTeeStream`) and `stats.rs` (`ProxyStats::record_call_for_session`) resolve rolling aliases via `companion_core::resolve_upstream_model(provider, &upstream_model)` and normalize via `companion_core::canonicalize_usage_model_for_provider(provider, raw)`:
  - For `"opencode-go"`, it strips `gemini-api://`/`companion/`/`models/` wrappers, decodes `ocgo--<escaped>[~e<effort>]` via `parse_routing_slug()`, and strips legacy `ocgo-` + picker effort suffixes only when `ocgo-` prefixed — recording bare `upstream_model` while keeping bare IDs like `qwen4-max` intact.
  - For Gemini, Codex, Ollama, and OpenRouter, `UsageTeeStream` and `ProxyStats` record the resolved concrete upstream checkpoint (`canonicalize_model_id(&concrete_upstream)` for Gemini/Codex/Ollama, e.g. `deepseek-v4.1-flash:1214`, and concrete `deepseek/deepseek-v4.1-flash-1214` for OpenRouter).
- **LS collector attribution (`crates/companion-cli/src/ls_collector/catalog.rs`):** `resolve_attribution` evaluates `parse_routing_slug()` first on `gemini-api://` `model_url`s to derive `provider = routed.target.provider.db_provider()` structurally and `model` via `resolve_upstream_model()` (`canonicalize_model_id` for Gemini; concrete `upstream_model` for Codex/Ollama/OpenRouter/OpenCode Go), falling back to legacy candidate heuristics only for pre-canonical entries (including `or--` payloads without `modelUrl` and stripping legacy `ocgo-` when `provider == "opencode-go"`).
- **Zero-migration read-side normalization (`usage.db` stays `v4`):** Historical `provider = 'opencode-go', model = 'ocgo-*'` rows and historical concrete DeepSeek snapshots (`deepseek-v4.1-flash:1017`, `deepseek/deepseek-v4.1-flash`, `deepseek/deepseek-v4.1-flash-1017`) remain untouched on disk (`sqlite/normalize.rs` skips `canonicalize_usage_model_or_display` for `provider == "opencode-go"` so `qwen4-max` is never truncated to `qwen4`, while preserving `provider = 'gemini'` `ocgo-*` re-attribution). Read paths (`sqlite/reads.rs`, `session.rs`, and `query.rs` across `query_by_model`, `query_by_provider`, `query_by_project`, and `query_by_project_models`) normalize `ocgo-` on read and preserve actual concrete historical DeepSeek snapshots so old rows remain queryable and accurately priced.
- **Provider-aware UI pricing & suffix-free formatting (`ui/src/pricing.ts`, `ui/src/model_prices.ts`, `ui/src/placeholder_models.ts`):** `unwrapRoutingSlug()` decodes `<provider_code>--<escaped>[~e<effort>]` slugs and propagates `providerFromSlug` inside `resolveModelContext()` when `provider` is omitted; `getModelListPrice`, `getModelContextWindow`, `estimateTokensCost`, and `formatModelLabel` accept an optional `provider?: string` parameter so:
  - OpenCode Go IDs (`deepseek-v4.1-flash`, `qwen4-max`) resolve against `liveOpenCodeGoPrices` / `OPENCODE_GO_LIST_PRICES` / `CURATED_OPENCODE_GO_MODELS` before shared tables;
  - Canonical `"deepseek-v4.1-flash"` resolves per provider to the active concrete checkpoint (`deepseek-v4.1-flash:1214` for `"ollama"`, `deepseek/deepseek-v4.1-flash-1214` against `liveOpenRouterPrices` then `MODEL_LIST_PRICES` for `"openrouter"`), while retired snapshot IDs remain in `MODEL_LIST_PRICES` and `EXTRA_MODEL_DISPLAY_NAMES` so historical `usage.db` rows stay priced and labeled;
  - `formatModelLabel()` runs `stripPickerProviderSuffix()` across every return path (`isOpenCodeGo`, catalog hits, and `row.model_display_name` fallback) to strip trailing backend picker suffixes (` (AI Studio)`, ` (Codex)`, ` (Ollama)`, ` (OpenRouter)`, ` (OpenCode Go)`) without altering model variants like ` (TEE)`, ensuring all UI surfaces render clean `"DeepSeek V4.1 Flash"`.

## Related attribution & sibling quota stores

- **Workspace project attribution (`crates/companion-core/src/usage/agy_projects.rs`):** Enriches the **Usage** tab's `Project` breakdown with friendly workspace names from `~/.gemini/config/projects/*.json` and `~/.gemini/antigravity/conversation_summaries.db` via bounded `fs_safe` / read-only lookups.
- **Sibling quota & pricing caches (`usage.db` stays at `v4`):** Codex rate-limit headers (`crates/companion-core/src/codex_quota/`), Ollama Cloud balance/cooldown state (`crates/companion-core/src/ollama_quota/`), and OpenRouter spend/rate/cost data (`crates/companion-core/src/openrouter_quota/`) live in dedicated `0600` SQLite databases (`codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db`) beside `usage.db` so provider-specific quota or billing metadata never bumps `USAGE_DB_SCHEMA_VERSION` beyond `4`.
- **OpenRouter 3-tier cost resolution (`openrouter-quota.db`, see [ADR 0002](../decisions/0002-chat-completions-adapter-and-openrouter.md)):** `usage_events` records OpenRouter token counts and `response_id` under `provider = "openrouter"`, `source = "proxy"`, while `openrouter-quota.db` stores `openrouter_key_status` (`GET /api/v1/key`), `openrouter_model_prices` (`GET /api/v1/models` live rates), and `openrouter_call_costs` (exact `usage.cost` and BYOK `upstream_inference_cost` keyed by `response_id`). Cost resolution follows three ordered tiers:
  1. **Exact call cost:** `openrouter_call_costs.cost_usd` matched by `response_id` (displaying `upstream_inference_cost_usd` distinctly when `is_byok == true`; never double-adding it when `is_byok == false`).
  2. **Live-rate estimate fallback:** Multiply `usage_events` tokens by cached `openrouter_model_prices` rates (`prompt`, `completion`, `cache_read`, `cache_write`) when exact `usage.cost` is absent.
  3. **Unpriced fallback:** Render unpriced (`—`) rather than fabricating a stale static rate.
