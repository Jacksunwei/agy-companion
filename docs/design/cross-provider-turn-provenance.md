# Cross-Provider Per-Turn Provenance & Mid-Conversation Model Switching

> **Status:** Proposed (deferred — no runtime code changes yet).  
> **Current behavior:** Mid-conversation switches into Google AI Studio Gemini 3.8+/4+ from an incompatible signature domain (OpenAI Codex or Built-in CloudCode) fail on tool-call follow-up turns. Single-provider sessions, AI Studio ↔ AI Studio switches under the same `(base_url, api_key)`, and any-provider → OpenAI Codex switches already work.

---

## 1. Problem & Current Failure Trace

Antigravity keeps a single Gemini-schema `contents[]` transcript when a user switches models mid-conversation, while `agy-companion` bridges incompatible reasoning-signature domains:

| Provider | Wire `thoughtSignature` Format | Cryptographic Scope |
| --- | --- | --- |
| **Google AI Studio (`gemini`)** | Opaque base64 bytes | Encrypted by AI Studio for `(base_url, api_key)` |
| **Built-in Antigravity (`antigravity`)** | Opaque base64 bytes | Encrypted by CloudCode / Vertex |
| **OpenAI Codex (`openai-codex`)** | Base64-encoded `agyc:codex:v1:<json>` (legacy raw prefix also decoded) | Owned by `companion-providers/src/codex/translate.rs` |
| **Claude (`claude`, future)** | Base64-encoded `agyc:claude:v1:<json>` | Owned by future Anthropic adapter (`thinking.signature`) |
| **Ollama / local (`ollama`, future)** | None (unsigned `functionCall` turns) | None |

### Exact Failure Trace at `HEAD`

In `crates/companion-proxy/src/routes/gemini.rs` (`proxy_gemini_handler`) and `crates/companion-proxy/src/routes/thought_sig.rs`:

1. **Turn 1 after switch** (user prompt; history contains a foreign `thoughtSignature` from Codex or CloudCode):
   - `proxy_gemini_handler` computes `has_thought_sig = is_gemini && body_contains_thought_signature(&body)` and forwards raw `body` untouched to `GeminiProvider::forward_gemini`.
   - AI Studio rejects the foreign signature with HTTP `400` (`INVALID_THOUGHT_SIGNATURE` / `Corrupted thought signature` / `TYPE_BYTES` / `Base64 decoding failed`).
   - `sniff_error_prefix` (64 KiB cap, `THOUGHT_SIG_ERROR_SNIFF_MAX_BYTES`) matches `is_invalid_thought_signature_error(&sniffed)`.
   - `strip_thought_signatures_from_json(&body)` recursively deletes **every** `thoughtSignature` and `thought_signature` key in the payload and drops now-empty thought-only carrier parts (`is_empty_or_thought_only_part`). It does not prune now-empty `contents[]` turns.
   - Because Turn 1 has no active-turn `functionCall` yet, the stripped retry returns `200`, and Gemini emits a `functionCall` carrying **AI Studio's own valid `thoughtSignature`**.
2. **Turn 2 (`functionResponse` after tool execution):**
   - `contents[]` now contains Turn 0's foreign signature **and** Turn 1's valid AI Studio `thoughtSignature` on the `functionCall`.
   - Attempt 1 again returns `400 INVALID_THOUGHT_SIGNATURE` because of Turn 0.
   - `strip_thought_signatures_from_json(&body)` strips **all** signatures indiscriminately—destroying AI Studio's own valid Turn 1 signature.
   - Gemini 3+/4+ thinking models require a `thoughtSignature` on active-turn `functionCall` parts, so the retry fails with a non-retryable `400 INVALID_ARGUMENT` (`Function call is missing a thought_signature`), terminating the turn.

---

## 2. Empirical Ground Truth (Live Backends)

Measured against live Google AI Studio (`gemini-4-neon`, >9K-token unique prefix per scenario) and live OpenAI Codex (`gpt-6.2-sol`, >4.2K-token unique prefix per scenario) through an isolated ephemeral-port proxy:

### Google AI Studio (`gemini-4-neon`)

| Scenario | Turn | HTTP | Latency | `prompt` | `cached` | Hit % | Observed Behavior |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| **1a. Baseline Gemini-only** | T1 | 200 | 4117 ms | 9,178 | 0 | 0% | Returned 464 B `thoughtSignature` on `functionCall` |
| | T2 (FC+FR) | 200 | 3104 ms | 9,321 | 0 | 0% | Cache warmed |
| | T3 | 200 | 8697 ms | 9,377 | **7,272** | **77.6%** | Baseline implicit cache hit |
| **1b. Codex → Gemini** *(proactive Codex strip)* | T1 | 200 | 5881 ms | 9,245 | 0 | 0% | 0 wasted 400 RTTs |
| | T2 (FC+FR) | 200 | 2580 ms | 9,355 | 0 | 0% | Turn 0 Codex sig stripped; Gemini T1 sig preserved intact |
| | T3 | 200 | 8942 ms | 9,394 | **7,306** | **77.8%** | Matches baseline cache hit; 0 retries across 3/3 turns |
| **1c. CloudCode/Vertex → Gemini** *(stateless reactive + sentinel, parallel FCs)* | T1 | 200 | 4884 ms | 9,292 | 0 | 0% | `400 INVALID_THOUGHT_SIGNATURE` → retry with literal `"skip_thought_signature_validator"` on 1st parallel FC, 2nd unsigned → accepted |
| | T2 (FC+FR) | 200 | 2701 ms | 9,380 | 0 | 0% | Paid wasted 400 RTT again **and** stripped Gemini's valid T1 sig |
| | T3 | 200 | 4500 ms | 9,400 | **7,331** | **78.0%** | Paid wasted 400 RTT a 3rd time (3/3 turns retried); cache still hit |
| **1d. JSON key-order invariance** | T1 (unsorted) | 200 | 8974 ms | 9,222 | 0 | 0% | Deliberately unsorted keys (`contents → tools → systemInstruction`, `parts → role`) |
| | T2 (`BTreeMap`-sorted) | 200 | 3147 ms | 9,260 | **7,165** | **77.4%** | `serde_json` `BTreeMap` key reordering does **not** break Gemini implicit caching |

### OpenAI Codex (`gpt-6.2-sol`)

| Scenario | Turn | HTTP | Latency | `prompt` | `cached` | Hit % | Observed Behavior |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| **2a. Baseline Codex-only** | T1 → T2 | 200 | 1437 / 1236 ms | 4,299 | **4,224** | **98.3%** | `prompt_cache_key` hit |
| **2b. Gemini → Codex** | T1 → T2 | 200 | 1406 / 1491 ms | 4,355 | **4,224** | **97.0%** | 464 B Gemini `thoughtSignature` + `functionCall` safely ignored |
| **2c. Codex → Gemini → Codex** | T1 → T2 → T3 | 200 | 1388 / 1396 / 1408 ms | 4,351 / 4,370 | **4,224** | **97.1% / 96.7%** | Gemini sig + `"skip_thought_signature_validator"` safely ignored; immediate T2 prefix cache hit |

### Concrete Design Consequences

1. **Sentinel wire contract:** Gemini 4 REST API accepts the **literal** (non-base64) string `"skip_thought_signature_validator"` on the **first** `functionCall`/`function_call` part of a model turn, leaving subsequent parallel `functionCall` parts in that turn unsigned.
2. **No `serde_json/preserve_order` needed:** Gemini implicit caching is JSON key-order invariant (`1d`: 77.4% hit). S4 zero-parse pass-through remains valuable to avoid JSON parse/re-serialize CPU on pure single-provider chats.
3. **Why stateless Tier 2 is insufficient:** On `CloudCode → Gemini` (`1c`), stateless reactive stripping paid a wasted 400 RTT on **3/3 turns** and destroyed AI Studio's own valid T1 signature on T2/T3.
4. **Codex is already compliant:** `CodexProvider` ignores non-Codex `thoughtSignature` values and sustains 97–98% prompt caching across round-trips.

---

## 3. Architectural Comparison

| Dimension | Option A: Stateless 2-Tier | Option B: Global Binary Signature Cache (`ai_studio \| foreign`) | Option C: Persistent Multi-Provider Per-Turn Provenance *(Recommended)* |
| --- | --- | --- | --- |
| **Codex → AI Studio** | 0 wasted RTTs; preserves AI Studio sigs | Same | Same |
| **CloudCode → AI Studio** | Wasted 400 RTT every turn; wipes AI Studio T1+ sigs | 0 RTTs (uncompressed) or 1 RTT (compressed); preserves AI Studio sigs | Same |
| **Unsigned providers (`ollama`, thinking-off Codex → Gemini)** | Reactive 400 every turn | Blind (no signature to hash) | Proactive via `turn_fingerprint` (0 RTTs) |
| **3+ providers (`claude`, `ollama`, Vertex BYOM)** | Hardcoded Codex branches | Binary enum cannot separate domains | Open-ended `(provider, domain_key)`; zero schema migration |
| **Pure Gemini S4 fast path** | Zero-parse pass-through | Global `has_foreign` disables fast path for *all* chats once any chat uses CloudCode | **Per-conversation** fast path: pure AI Studio chats stay zero-parse |
| **Survives proxy / bootstrap restart** | N/A | Only if persisted | Persisted in `usage.db` (`0600` WAL), hydrated fail-open on boot |
| **Mid-chat API-key / `base_url` rotation** | Reactive 400 every turn | Requires 400 demotion | Automatic via `domain_key` mismatch (0 wasted RTTs) |

---

## 4. Trust-Domain Model: `(provider, domain_key)`

Every recorded model turn and reasoning signature is tagged with a `(provider, domain_key)` pair:

| `provider` (`TEXT`) | `domain_key` (`TEXT`, 16 lowercase hex chars or fixed slug) | Derivation |
| --- | --- | --- |
| `"gemini"` | `hex(sha256("gemini\0" \|\| normalized_base_url \|\| "\0" \|\| effective_api_key)[..8])` | Scopes signatures to the exact AI Studio endpoint + key. Never stores raw credentials (S2). |
| `"antigravity"` | `"cloudcode"` | Fixed scope for Built-in CloudCode (`/v1internal:*`). |
| `"openai-codex"` | `"codex"` | Fixed scope for `CodexProvider`. |
| `"claude"` *(future)* | `"claude"` | Fixed scope for future Anthropic adapter (`agyc:claude:v1:`). |
| `"ollama"` *(future)* | `"ollama"` | Fixed scope for unsigned local/OpenAI-compat providers. |
| `"unknown-foreign"` | `"learned-400"` or `"demoted-400"` | Assigned by Tier 2 when an uncached or stale signature triggers `400 INVALID_THOUGHT_SIGNATURE`. |

### Effective Key & Hot-Reload Behavior

In `crates/companion-providers/src/gemini/mod.rs`, `GeminiProvider::resolve_api_key_header` resolves credentials in order: (1) per-request `api_key_override`, (2) `auth/gemini.json` key, (3) `GEMINI_API_KEY` env var (when `env_fallback == true`).

- `ActiveProvider.provider` (`crates/companion-proxy/src/lib.rs`) is typed as `Arc<dyn ProviderAdapter>`, which does not expose `normalized_base_url()` (inherent on `GeminiProvider`). `build_active_provider` therefore caches both `gemini_normalized_base_url: String` and `gemini_domain_key: Option<String>` (derived from `(GeminiProvider::normalized_base_url(), configured_or_env_key)`) on `ActiveProvider`.
- When `HotReloadProvider` (`crates/companion-proxy/src/hot_reload.rs`) detects a change to `config.json` (`providers.gemini.base_url`) or `auth/gemini.json`, `build_active_provider` recomputes both fields.
- If a request supplies a non-placeholder `api_key_override`, `proxy_gemini_handler` computes `target_domain_key` on the fly from `(&active.gemini_normalized_base_url, override_key)`.
- If both `active.gemini_domain_key` and `api_key_override` are `None` (e.g., `ProxyState::with_cloudcode` mock tests or unconfigured key), `target_domain_key` resolves to the fixed sentinel `"unconfigured"` (cannot collide with 16-hex-char SHA-256 digests).
- **No cache invalidation is required on rotation:** previously recorded signatures retain their old `domain_key`, immediately mismatch the new active `domain_key` in Tier 1, and are neutralized with 0 wasted 400 RTTs.

---

## 5. SQLite Persistence Schema & Lifecycle (`usage.db`, v3 → v4)

Current schema in `crates/companion-core/src/usage/mod.rs` and `sqlite.rs`:
- `USAGE_DB_SCHEMA_VERSION = 3` (`PRAGMA user_version = 3`).
- Existing tables: `usage_events`, `ls_sync_watermarks`, `observed_models`.
- Connection pragmas in `SqliteUsageSink::configure_and_migrate`: `journal_mode = WAL`, `synchronous = NORMAL`, `foreign_keys = ON`, `temp_store = MEMORY`, `busy_timeout = 5000 ms` (`SQLITE_BUSY_TIMEOUT_MS`), with `SQLITE_INIT_BUSY_RETRIES = 16`.
- File security: `fs_safe::open_verified_regular_file_0600` + `tighten_sqlite_file_permissions` on `usage.db`, `-wal`, `-shm`, `-journal`.

### Migration (`v3 → v4`)

Bump `USAGE_DB_SCHEMA_VERSION` to `4`, append `(3, MIGRATE_V3_TO_V4_DDL)` to `SCHEMA_MIGRATIONS`, and include the new tables in `SCHEMA_V4_DDL` (executed inside `TransactionBehavior::Immediate`). Store **zero** raw prompts, raw signatures, or secrets—only 16-byte truncated SHA-256 digests and short metadata strings:

```sql
CREATE TABLE IF NOT EXISTS turn_provenance (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id   TEXT,
    provider          TEXT    NOT NULL,
    domain_key        TEXT    NOT NULL,
    model             TEXT    NOT NULL,
    turn_fingerprint  BLOB    CHECK (turn_fingerprint IS NULL OR length(turn_fingerprint) = 16),
    has_function_call INTEGER NOT NULL DEFAULT 0 CHECK (has_function_call IN (0, 1)),
    has_thought_sig   INTEGER NOT NULL DEFAULT 0 CHECK (has_thought_sig IN (0, 1)),
    created_at        INTEGER NOT NULL CHECK (created_at >= 0) -- Unix epoch milliseconds
);

CREATE INDEX IF NOT EXISTS idx_turn_prov_conv
    ON turn_provenance (conversation_id, created_at DESC, id DESC)
    WHERE conversation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_turn_prov_fp
    ON turn_provenance (turn_fingerprint)
    WHERE turn_fingerprint IS NOT NULL;

CREATE TABLE IF NOT EXISTS turn_signature_provenance (
    sig_digest  BLOB    PRIMARY KEY CHECK (length(sig_digest) = 16),
    turn_id     INTEGER REFERENCES turn_provenance(id) ON DELETE SET NULL,
    provider    TEXT    NOT NULL,
    domain_key  TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL CHECK (updated_at >= 0) -- Unix epoch milliseconds
);

CREATE INDEX IF NOT EXISTS idx_turn_sig_turn_id
    ON turn_signature_provenance (turn_id)
    WHERE turn_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_turn_sig_updated
    ON turn_signature_provenance (updated_at DESC);

PRAGMA user_version = 4;
```

**Why `ON DELETE SET NULL` + `idx_turn_sig_turn_id`:** Long-lived conversations can keep an older turn's `thoughtSignature` in `contents[]` even after `turn_provenance` prunes past 10,000 turns. `ON DELETE SET NULL` lets `turn_signature_provenance` maintain its own independent LRU cap (`8,192` entries) without losing active signature digests when old turns age out, and Tier 2 learned/demoted digests insert cleanly with `turn_id = NULL`. Because `PRAGMA foreign_keys = ON`, the partial index `idx_turn_sig_turn_id` prevents `DELETE FROM turn_provenance` from triggering a full table scan on `turn_signature_provenance` for every pruned row.

### Bounded Pruning & Memory/Disk Budgets

Run pruning periodically (e.g., every 256 writes) inside the async writer transaction:

```sql
DELETE FROM turn_provenance
WHERE id NOT IN (
    SELECT id FROM turn_provenance
    ORDER BY created_at DESC, id DESC
    LIMIT 10000
);

DELETE FROM turn_signature_provenance
WHERE sig_digest NOT IN (
    SELECT sig_digest FROM turn_signature_provenance
    ORDER BY updated_at DESC
    LIMIT 8192
);
```

| Resource | Cap | Estimated Footprint |
| --- | --- | --- |
| `turn_provenance` rows | 10,000 | ~700 KiB on disk |
| `turn_signature_provenance` rows | 8,192 | ~350 KiB on disk |
| In-memory `sig_digests` map (`[u8; 16] → TrustDomain`) | 8,192 (LRU) | ~400 KiB RAM |
| In-memory `turn_fingerprints` map (`[u8; 16] → TrustDomain`) | 10,000 (LRU) | ~500 KiB RAM |
| In-memory `conversation_domains` map (`String → DomainSet`) | 2,048 (LRU) | ~200 KiB RAM |
| Total overhead | — | **~1.1 MiB disk / ~1.1 MiB RAM** |

### Startup Hydration & Zero Hot-Path SQLite I/O

- Define a `ProvenanceStore: Send + Sync` trait in `companion-core` (with `NoopProvenanceStore` for hermetic unit tests and an implementation on `SqliteUsageSink`).
- In `crates/companion-cli/src/serve.rs` (only when building `ProxyState` for `bootstrap`/`standalone`—never in `adopt_running` mode): hydrate the in-memory `ProvenanceCache` from `ProvenanceStore::load_recent(...)` inside `spawn_blocking`.
- **Lazy DB creation & fail-open boot:** `SqliteUsageSink::load_recent` must **not** eagerly create `usage.db` when absent—check `fs_safe::inspect_existing_dir(&self.usage_dir)` and `self.validate_sqlite_paths()` first and return empty if missing (matching `normalize_historical_rows` in `sqlite.rs` and `query_usage_summary_at` in `query.rs`). If `usage.db` is locked or fails to hydrate, log `tracing::warn!` and start with an empty in-memory cache so proxy startup is never blocked.
- **Hot path:** All ingress lookups hit the in-memory `RwLock<ProvenanceCache>` (`O(1)`, zero SQLite I/O). Writes update the in-memory cache immediately and enqueue a bounded `tokio::sync::mpsc::channel` (e.g., capacity 1,024; `try_send`, dropping persistence on backpressure rather than blocking responses) drained by a background writer task.

### Downgrade Safety (`v4 → v3`)

Both `SqliteUsageSink::configure_and_migrate` (`sqlite.rs`) and read-only `query_usage_summary_at` (`query.rs`) call `check_schema_version`, which **fails closed** when `user_version > USAGE_DB_SCHEMA_VERSION`. Once a v4 binary migrates `usage.db`, an older v3 binary will refuse to open `usage.db` (`"unsupported usage database schema version 4 (supported: 3)"`).

- **Decision:** Keep provenance in `usage.db` (v4) to reuse `fs_safe` `0600` sidecar hardening, single WAL connection, and existing XDG data path—matching the precedent set by `v1 → v2` (`ls_sync_watermarks`) and `v2 → v3` (`observed_models`).
- **Rollback note:** Downgrading to a pre-v4 binary requires removing or backing up `usage.db` (plus `-wal`/`-shm`), or shipping provenance behind a separate `provenance.db` if zero-friction binary downgrade becomes a hard release requirement before implementation.

---

## 6. Response Tee & `turn_fingerprint` Canonicalization

### What `UsageTeeStream` Actually Sees

In `crates/companion-proxy/src/routes/tee.rs` and `crates/companion-proxy/src/sse.rs`:

- **Gemini & Codex SSE (`:streamGenerateContent?alt=sse`):** `SseUsageTracker` parses each `data: <json>` event (capped at `DEFAULT_MAX_SSE_EVENT_BYTES` = 2 MiB). Because `flush_event()` resets `self.event_discarded = false` after each event, provenance tracking must add a sticky `any_event_discarded: bool` (never reset in `flush_event`) to detect truncated turns. `CodexSseTranslator` converts Codex SSE into standard Gemini SSE before `UsageTeeStream` wraps the stream.
- **Unary JSON (`:generateContent`):** `UsageCollector::UnaryJson` buffers up to `DEFAULT_MAX_JSON_TEE_BYTES` = 8 MiB (single JSON object or JSON array of chunks).
- **CloudCode (`/v1internal:streamGenerateContent` & `/v1internal:generateContent`):** Events wrap the Gemini payload under `{"response": { "candidates": [...] }}` (same unwrapping pattern already used by `GeminiUsageMetadata::extract_from_object`).
- **Finalization gate (`routes/tee.rs`):** `UsageTeeStream::poll_next` currently records metrics only inside `if let Some(usage) = usage`. Provenance recording must run on normal EOF (`!this.finalized && !this.errored`) even when `usage` is `None` (e.g., streams that emit `candidates` without `usageMetadata`).

### CloudCode Compression Reality (S4)

In `crates/companion-proxy/src/cloudcode/client.rs` (`forward_raw`), generation RPCs call `copy_safe_request_headers(inbound_headers, false, strip_user_project)`—`force_identity_encoding` is **`false`**, and `ALLOWED_REQUEST_HEADERS` (`cloudcode/routing.rs`) forwards the client's `Accept-Encoding`. Because `reqwest` has zero compression features (S4), `crates/companion-proxy/src/routes/cloudcode.rs` only tees uncompressed responses:

```rust
let should_tee_response = should_tee_request
    && upstream.status.is_success()
    && upstream.response_is_uncompressed
    && is_uncompressed_content_encoding(&upstream.headers);
```

- **When CloudCode responds uncompressed:** `UsageTeeStream` observes every candidate part, extracts `sig_digest`s and `turn_fingerprint`, and records `("antigravity", "cloudcode")` → **0 wasted 400 RTTs** on switch to AI Studio Gemini.
- **When CloudCode responds compressed (`gzip`/`br`/`deflate`/`zstd`):** `should_tee_response` is `false` and `TrackedStream` forwards raw compressed bytes without decompressing (preserving S4). We must **not** strip `Accept-Encoding` on CloudCode generation RPCs or enable `reqwest` decompression.
  - `cloudcode_or_not_found_handler` still has `conversation_id` from the request body and records `conversation_domains[conv_id].insert(("antigravity", "cloudcode"))` on every `should_tee_request`—ensuring the conversation exits the pure-Gemini S4 fast path.
  - On the first AI Studio turn after a compressed CloudCode turn, Tier 2 catches the `400 INVALID_THOUGHT_SIGNATURE` **once**, records the unknown `sig_digest`(s) as `("unknown-foreign", "learned-400")`, and retries with the sentinel. Every subsequent turn (T2, T3, …) then hits **Tier 1 proactively with 0 wasted 400 RTTs** and preserves AI Studio's own signatures.

### `turn_fingerprint` Canonicalization Algorithm

`turn_fingerprint` exists to identify **unsigned** `functionCall` turns (e.g., future `ollama` or thinking-off `openai-codex`) where no `thoughtSignature` is present. Outbound responses stream `text` deltas across multiple SSE events, while inbound `contents[]` echoes the merged turn—potentially with reordered JSON keys in `functionCall.args`, normalized numbers (`1.0` vs `1`), or added/stripped `functionCall.id`.

Both the outbound response accumulator (in `SseUsageTracker` / `UnaryJson` finish) and the inbound `contents[i]` (`role == "model"`) inspector MUST run the exact same pure function `compute_turn_fingerprint(parts) -> Option<[u8; 16]>`:

1. **Filter parts:** Ignore any part with `"thought": true`. Ignore `thoughtSignature`, `thought_signature`, and `functionCall.id`.
2. **Collect `functionCall` / `function_call` items in order:**
   - Extract `name: &str` and `args: &Value` (defaulting missing/null `args` to `{}`).
   - Serialize `args` via `canonical_json(args)`:
     - Objects sorted lexicographically by key (`serde_json::Map` uses `BTreeMap` by default).
     - Numbers: if `f64` has `fract() == 0.0` and fits in `i64`, emit as integer (`1.0` → `1`); otherwise standard JSON float representation.
     - Compact encoding (no insignificant whitespace).
3. **Collect non-thought text:** Concatenate all non-`thought` `"text"` string values in part order (streaming deltas concatenate directly into the same buffer), trim leading/trailing ASCII whitespace, and truncate to at most 256 bytes on a valid UTF-8 char boundary.
4. **Empty / overflow guard:** If `function_calls.is_empty() && text_prefix.is_empty()`, OR if sticky `any_event_discarded` is `true` (an SSE event exceeded `DEFAULT_MAX_SSE_EVENT_BYTES`), OR if unary exceeded `DEFAULT_MAX_JSON_TEE_BYTES`, return `None` (`turn_fingerprint = NULL`).
5. **Hash:** Compute SHA-256 over:
   ```text
   "agyc-turn-fp-v1\0"
   || u32_be(function_calls.len())
   || for (name, canonical_args) in function_calls:
        u32_be(name.len()) || name.as_bytes()
        || u32_be(canonical_args.len()) || canonical_args.as_bytes()
   || "\0"
   || text_prefix.as_bytes()
   ```
   Truncate to the first **16 bytes** (`[u8; 16]`).

**Fallback when a turn is modified or compacted:**
- Signed turns match by `sig_digest` first; text/arg edits do not affect `sig_digest`.
- If an unsigned `functionCall` turn misses `turn_fingerprint` (client mutated args, compacted history, or oversized SSE chunk): Attempt 1 hits AI Studio; if AI Studio returns `400 INVALID_ARGUMENT` matching missing `thought_signature`, Tier 2 injects `"skip_thought_signature_validator"` on the first unsigned `functionCall` of any unsigned model turn and retries once.

---

## 7. Ingress Decision Tree & Multi-Provider Contract

```mermaid
flowchart TD
    Req["Inbound /v1beta/models/{gemini-model} Request<br/>(body, conversation_id, target_domain_key)"] --> Scan{"Contains thoughtSignature<br/>or functionCall bytes?"}
    Scan -->|"No"| Fast["S4 Fast Path<br/>Forward untouched Bytes (0 JSON parse)"]
    Scan -->|"Yes"| Pure{"conv_id known pure<br/>('gemini', target_domain_key)<br/>AND no foreign envelope marker?"}
    Pure -->|"Yes"| Fast
    Pure -->|"No"| T1["Tier 1: Proactive Normalizer<br/>Parse JSON once; inspect role=='model' turns"]
    T1 --> Mut{"Any mutation?"}
    Mut -->|"No"| Fast
    Mut -->|"Yes"| Fwd1["Forward normalized Bytes"]
    Fast --> Resp1{"HTTP 400 matching<br/>INVALID or missing<br/>thought_signature?"}
    Fwd1 --> Resp1
    Resp1 -->|"No"| Tee["Stream via UsageTeeStream<br/>Record (conv_id, 'gemini', target_domain_key,<br/>turn_fingerprint, sig_digests[])"]
    Resp1 -->|"Yes"| T2["Tier 2: Self-Healing Fallback (max 1 retry)<br/>Strip non-native / demoted sigs;<br/>prune empty parts & turns;<br/>inject sentinel on 1st FC per foreign/unsigned turn;<br/>persist learned/demoted sig_digests"]
    T2 --> Fwd2["Forward healed Bytes once"]
    Fwd2 --> Tee
```

### Tier 1 Proactive Normalization Rules (Gemini Target)

1. **Fast-path pre-checks (byte scans before JSON parse):**
   - `body_contains_thought_signature(&body)` (`b"thoughtSignature"` or `b"thought_signature"`).
   - `body_contains_function_call(&body)` (`b"functionCall"` or `b"function_call"`).
   - `body_contains_foreign_envelope_marker(&body)` (scans for `b"agyc:codex:v1:"`, base64 prefix `b"YWd5Yzpjb2RleDp2MT"`, `b"agyc:claude:v1:"`, etc.).
2. **No-op guard:** Track `mutated: bool`. If Tier 1 makes zero edits, return `None` and forward the original untouched `Bytes` (preserving S4).
3. **Per-signature classification** (for each `part` in `contents[i].parts` where `role == "model"`):
   - `"skip_thought_signature_validator"` → **keep** (already valid sentinel).
   - `is_codex_thought_signature(sig)` (exported from `companion-providers/src/codex/translate.rs`, O(1) check decoding at most the first 20 base64 bytes for `CODEX_THOUGHT_SIGNATURE_PREFIX` plus raw prefix check) or future `is_claude_thought_signature(sig)` → **foreign**.
   - `sig_digest = sha256(sig.as_bytes())[..16]` lookup in `ProvenanceCache`:
     - Matches `("gemini", target_domain_key)` → **native** (keep untouched).
     - Matches any other `(provider, domain_key)` → **foreign**.
     - Cache miss (unknown) → **leave untouched in Tier 1** (avoids destroying valid native signatures from pre-upgrade chats; Tier 2 catches and caches it if it is actually foreign).
4. **Sanitizing foreign parts & turns:**
   - On a **non-FC** part with a foreign signature: remove both `thoughtSignature` and `thought_signature`; if `is_empty_or_thought_only_part(part)` is true, drop the part.
   - On a **`functionCall`/`function_call`** part with a foreign signature: remove both signature keys and mark the turn as `needs_fc_sentinel = true`.
   - On an **unsigned** model turn with ≥ 1 `functionCall`/`function_call` and zero native signatures: if `compute_turn_fingerprint(parts)` matches a non-target `(provider, domain_key)` in `ProvenanceCache`, set `needs_fc_sentinel = true`.
   - When `needs_fc_sentinel` is true and the turn has no native signature on its first `functionCall`/`function_call`:
     - Set `"skip_thought_signature_validator"` on the **first** `functionCall`/`function_call` part only, preserving the turn/request's key casing (`thought_signature` if snake_case was observed, otherwise `thoughtSignature`) and removing any duplicate alternate-case key.
     - Leave all subsequent parallel `functionCall` parts in that turn unsigned.
   - **Empty turn pruning:** If dropping thought-only carrier parts leaves a `contents[i]` with `parts: []`, remove that `contents[i]` entry so Gemini does not reject an empty `Content` turn.

### Tier 2 Self-Healing Fallback Rules (Gemini Target, Max 1 Retry)

Triggered only when `is_gemini && upstream.status == 400 && (has_thought_sig || has_function_call)` (widening the current `&& has_thought_sig` gate in `routes/gemini.rs` so unsigned `functionCall` turns enter Tier 2) and `sniff_error_prefix` (64 KiB) matches:
- `is_invalid_thought_signature_error(&sniffed)` (`INVALID_THOUGHT_SIGNATURE`, `Corrupted thought signature`, or `thoughtSignature`/`thought_signature` + `TYPE_BYTES` / `Base64 decoding failed`), **OR**
- `is_missing_thought_signature_error(&sniffed)` (`thoughtSignature`/`thought_signature` + `missing`).

Actions:
1. For every signature in `contents[]` not confirmed as `("gemini", target_domain_key)`:
   - Record `sig_digest` as `("unknown-foreign", "learned-400")` in `ProvenanceCache` (and async DB queue).
   - If `conversation_id` is `Some(id)`, mark `id` as mixed-domain in `conversation_domains`.
   - Strip the signature (applying carrier-part and empty-turn pruning).
2. **Stale-native demotion:** If Attempt 1 failed with `INVALID_THOUGHT_SIGNATURE` and *every* signature in `contents[]` was tagged `("gemini", target_domain_key)` (e.g., server-side key rotation under the same API key string), demote those `sig_digest`s to `("unknown-foreign", "demoted-400")` and strip them.
3. For every `role == "model"` turn with ≥ 1 `functionCall`/`function_call` and no remaining native signature on its first `functionCall`, inject `"skip_thought_signature_validator"` on the first `functionCall` (matching casing, leaving parallel calls unsigned).
4. Retry `target_provider.forward_gemini` **once**. If retry fails at transport level, replay the original buffered 400 stream via `replay_buffered_stream`. Log only `(model, reason, status)` (S2—never log raw signatures or bodies).

### Uniform Multi-Provider Ingress Contract

Every provider adapter enforces one symmetric rule: *replay artifacts matching its own `(provider, domain_key)`; neutralize foreign artifacts; synthesize target-required shims for foreign turns.*

| Target Provider | Own Turns / Signatures | Foreign Signed Turns | Foreign Unsigned `functionCall` Turns |
| --- | --- | --- | --- |
| **Gemini (AI Studio)** | Keep `thoughtSignature` untouched | Tier 1/2 strip + carrier/turn prune + `"skip_thought_signature_validator"` on 1st FC | `turn_fingerprint` → proactive sentinel (Tier 2 fallback on miss) |
| **OpenAI Codex** | Replay `agyc:codex:v1:` as `reasoning.encrypted_content` | Ignore foreign signatures (`gemini`, `antigravity`, `claude`, sentinel) | Translate `functionCall` normally |
| **Claude *(future)*** | Replay `agyc:claude:v1:` as Anthropic `thinking` + `signature` | Ignore foreign signatures; preserve text and `tool_use` | Translate `tool_use` normally |
| **Ollama *(future)*** | None | Strip all `thoughtSignature`s; record `provider='ollama', has_thought_sig=0` | Translate tool calls normally |

---

## 8. Failure Modes, Edge Cases & Rollback

| Failure Mode / Edge Case | Behavior |
| --- | --- |
| **Missing `conversation_id`** (`extract_conversation_id` returns `None`) | Per-conversation fast path is skipped when `thoughtSignature`/`functionCall` is present; Tier 1 still resolves signatures via `sig_digest` and unsigned FCs via `turn_fingerprint` (both global content-addressed maps). |
| **`usage.db` locked, read-only, or corrupt** | Startup hydration logs `tracing::warn!` and starts with an empty in-memory cache; async writer drops failed flushes with `tracing::warn!`. Proxy traffic and Tier 1/2 continue functioning in-memory for the life of the process. |
| **History compaction / edit-retry branching** | `contents[]` indices shift, so provenance is never index-addressed. Surviving signed turns still match via `sig_digest`; surviving unsigned FC turns match via `turn_fingerprint`; rewritten summary turns have no foreign signature and pass cleanly. |
| **Mid-chat API key or `base_url` rotation** | `HotReloadProvider` rebuilds `ActiveProvider` with a new `gemini_domain_key`. Old AI Studio signatures immediately mismatch and are neutralized in Tier 1 (0 wasted 400 RTTs). |
| **Proxy / bootstrap daemon restart** | `serve.rs` hydrates recent `turn_provenance` and `turn_signature_provenance` from `usage.db` into `ProvenanceCache` before serving. Conversations resume with full provenance and 0 wasted 400 RTTs. |
| **Compressed CloudCode response** | `UsageTeeStream` skips compressed body (S4). Request path still marks `conversation_id` as mixed-domain. First switch to AI Studio pays 1 Tier 2 RTT, learns the `sig_digest`s as `learned-400`, and subsequent turns pay 0 RTTs. |
| **Multi-instance concurrent writers** | SQLite WAL + `busy_timeout = 5000 ms` + `INSERT OR REPLACE` / `ON CONFLICT DO UPDATE` on `sig_digest` prevents lock errors; each process keeps its own in-memory cache and heals via Tier 2 if a sibling process wrote a turn. |
| **Rollback / binary downgrade** | Feature is strictly additive in `companion-proxy`. Reverting proxy code restores current behavior immediately. For downgrading to a pre-v4 binary after `usage.db` reaches `user_version = 4`, remove/backup `usage.db` (see §5 Downgrade Safety). |

---

## 9. Phased Implementation & Single-Owner Test Matrix

Aligned with [`docs/design/testing-strategy.md`](testing-strategy.md) (Single-Owner layer rules, hermetic isolation, zero hardcoded test counts):

| Phase | Crate / Files | Deliverable | Authoritative Owning Test Layer |
| --- | --- | --- | --- |
| **1. Persistence** | `companion-core`: `usage/{mod.rs,sqlite.rs}` | `USAGE_DB_SCHEMA_VERSION = 4`, `MIGRATE_V3_TO_V4_DDL`, `ProvenanceStore` trait + `NoopProvenanceStore`, `SqliteUsageSink` hydration/write/prune methods, `0600` sidecar preservation | **Layer 2 (`cargo test -p companion-core --lib`):** v3→v4 migration, bounded pruning, `ON DELETE SET NULL` retention, fail-closed `version > 4` check, round-trip hydration across reopen, symlink/FIFO rejection |
| **2. Codex Detector** | `companion-providers`: `codex/translate.rs`, `lib.rs` | Export O(1) `is_codex_thought_signature(&str) -> bool` (handles both base64-wrapped and legacy raw `agyc:codex:v1:`, bounded by `MAX_CODEX_REASONING_SIGNATURE_BYTES`) | **Layer 2 (`cargo test -p companion-providers --lib`):** table-driven positive/negative matrix (valid base64, URL-safe/no-pad, legacy raw, Gemini opaque sig, sentinel, oversized/malformed) |
| **3. Provenance & Normalization** | `companion-proxy`: new `provenance.rs`, `routes/{thought_sig.rs,gemini.rs,cloudcode.rs,tee.rs}`, `sse.rs`, `lib.rs` | `ProvenanceCache`, `compute_turn_fingerprint`, read-only response tee extraction (Gemini/Codex/uncompressed CloudCode), per-conversation S4 fast path, Tier 1 proactive normalizer, Tier 2 self-healing + stale-native demotion, `ActiveProvider.gemini_domain_key` | **Layer 2 (`cargo test -p companion-proxy --lib`):** pure-Gemini S4 byte-for-byte fast path (0 parse), Codex→Gemini (0 RTTs, preserves Gemini T1 sig), CloudCode→Gemini uncompressed (0 RTTs) & compressed (1 RTT then 0 RTTs), parallel FCs (sentinel on 1st only, camelCase/snake_case), empty carrier & empty turn pruning, unsigned FC via `turn_fingerprint` + Tier 2 fallback on miss, API-key rotation, stale-native demotion |
| **4. CLI Wiring** | `companion-cli`: `serve.rs` | Wire `Arc<SqliteUsageSink>` as `ProvenanceStore` into `ProxyStateOptions` (fail-open hydration on startup; skipped in `adopt_running`) | **Layer 2 (`cargo test -p companion-cli`):** restart persistence test proving provenance survives proxy restart via temp XDG `usage.db` |
| **5. End-to-End Canary** | `e2e/` + manual live smoke | 1 lean opaque-box E2E canary covering cross-provider switch + restart persistence against mock upstreams; optional live smoke against real AI Studio + Codex | **Layer 4 (`e2e/run_e2e.py`):** 1 multi-process binary canary (no internal unit duplication) |
