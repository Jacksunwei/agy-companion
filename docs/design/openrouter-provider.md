---
status: canonical
last_verified: 2026-12-08
---

# OpenRouter Provider & Reusable `ChatCompletionAdapter` Specification

> **Status:** Canonical (`v0.2.x` backend specification — see [ADR 0002](../decisions/0002-chat-completions-adapter-and-openrouter.md))
> **Scope:** Reusable composition-based `ChatCompletionAdapter` + `ChatCompletionDialect` in `companion-providers`, `OpenRouterProvider` (`auth/openrouter.json`, `/api/v1/chat/completions`, `/api/v1/models` pricing cache, `/api/v1/key` spend/limit polling), `openrouter-quota.db` exact cost & rate storage (`usage.db` stays at `v4`), CloudCode `M700..=M799` slot injection & bijective `or--` proxy slugs, Sidecar backend APIs (`POST /_api/get_openrouter_{models,key}`), `ls_collector` precedence, and `doctor` checks.
> **Deferred / Out of Scope for Backend Rollout:** Aux Panel Settings UI controls (`ui/` remains untouched pending human decision on [`docs/proposals/openrouter-settings-ui.md`](../proposals/openrouter-settings-ui.md)). When `auth/openrouter.json` is absent, OpenRouter remains completely dark/dormant with zero user-visible impact.

---

## 1. Architecture & Dark-By-Default Rollout Contract

OpenRouter integrates into `agy-companion`'s direct 1-hop `Gemini ↔ Provider` pipeline by composing a shared, provider-agnostic OpenAI Chat Completions adapter:

```mermaid
flowchart LR
    AGY["Antigravity App / CLI<br/>POST /v1beta/models/or--...:streamGenerateContent?alt=sse"] --> Route["companion-proxy/src/routes/gemini.rs<br/>Decode or-- slug -> canonical OpenRouter ID"]
    Route --> Adapter["ChatCompletionAdapter&lt;OpenRouterDialect&gt;<br/>1-hop Gemini &lt;-&gt; /api/v1/chat/completions"]
    Adapter --> OR["OpenRouter API<br/>https://openrouter.ai/api/v1"]
    Adapter -.->|"Gemini usageMetadata<br/>(provider=openrouter)"| Tee["UsageTeeStream -> usage.db (v4)"]
    Adapter -.->|"ObservedCallCost<br/>(UsageCostObserver)"| QWriter["companion-cli mpsc + spawn_blocking<br/>-> openrouter-quota.db (0600)"]
    ORCat["OpenRouterCatalogCache<br/>GET /api/v1/models + /api/v1/key"] -.->|"OpenRouterCatalogPriceObserver"| QWriter
```

### Dark/Dormant Unconfigured Guarantees

When `auth/openrouter.json` is absent (default for all existing users):
- `ProvidersConfig::openrouter` and `RedactedProvidersConfig::openrouter` omit themselves from JSON via `#[serde(default, skip_serializing_if = "is_default")]`, keeping unconfigured `config.json` and `SettingsSnapshot` golden fixtures byte-for-byte identical.
- `SettingsSnapshot::openrouter_key_status` uses `#[serde(default, skip_serializing_if = "Option::is_none")]` and is `None`.
- CloudCode `fetchAvailableModels` injects **zero** OpenRouter models unless `openrouter_authenticated == true && !openrouter_enabled_models.is_empty()`.
- `openrouter-quota.db` is created lazily only when OpenRouter is authenticated.
- `agy-companion doctor` emits `auth_openrouter` as `Pass` (`"OpenRouter credentials file not present"`), matching `auth_ollama`.

---

## 2. Credentials, Configuration & Hot-Reload (`companion-core` + `companion-proxy`)

### 2.1 Credential Storage (`auth/openrouter.json`)

Managed via `AuthStore` (`crates/companion-core/src/auth/mod.rs`) alongside `gemini.json`, `codex.json`, and `ollama.json`:

- **Path:** `<config_dir>/auth/openrouter.json` (`0600` atomic write inside `0700` `auth/` via `fs_safe::write_atomic_with_options(..., AUTH_WRITE_OPTIONS)`; fail-closed `fs_safe::read_regular_file_utf8_bounded` rejecting symlinks, FIFOs, and oversized files per S2/S6).
- **Schema:** `OpenRouterCredentials { schema_version: u32, api_key: SecretString }` (`OPENROUTER_CREDENTIALS_SCHEMA_VERSION = 1`).
- **Validation (`validate_openrouter_api_key`):** Trims whitespace; rejects empty strings, `> 512` bytes, non-printable ASCII / control chars / internal whitespace, and `PROXY_PLACEHOLDER_API_KEY` (S2 quarantine). Accepts `sk-or-v1-...` and other header-safe printable ASCII keys (e.g., org-provisioned keys).
- **`AuthStore` methods:** `load_openrouter`, `save_openrouter`, and `clear_openrouter` on both `FileAuthStore` and `MemoryAuthStore`.
- **Hot-reload:** `HotReloadProvider` (`crates/companion-proxy/src/hot_reload.rs`) tracks `auth/openrouter.json` via `WatchedFileState`, `inspect_auth_file_stamp`, and `read_verified_auth_bytes_for_stamp` so creating, updating, or clearing credentials updates `ActiveProvider::openrouter_provider` immediately on the next request with zero proxy restart.

### 2.2 Config & Redacted Snapshot (`config.json` `schema_version = 1`)

- **Defaults:** `DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1"`, `DEFAULT_TIMEOUT_SECS = 900`, `MAX_OPENROUTER_ENABLED_MODELS = 64`.
- **`OpenRouterConfig`** (`crates/companion-core/src/config/mod.rs`, paired with `RawOpenRouterConfig` for non-leaking dual-layer parsing and `OpenRouterConfigPatch` — **no** `deny_unknown_fields` on `config.json` structs to preserve downgrade forward-compatibility):
  - `base_url: String` (validated by `companion_core::validate_upstream_url`: `https://` remotely; `http://` strictly for literal `127.0.0.1` and `localhost` per S3).
  - `enabled_models: Vec<String>` (canonical OpenRouter IDs validated by `validate_openrouter_model_id`, deduplicated, capped at `64`). Defaults to `default_enabled_openrouter_models()` (the curated starter set). **Explicit `enabled_models: []` is a non-destructive pause (`0` models injected)** — identical to Gemini, Codex, and Ollama.
  - `timeout_secs: u64` (validated identically to `OllamaConfig`).
- **`RedactedOpenRouterConfig`** (`crates/companion-core/src/redaction.rs`):
  - Exposes `base_url`, `api_key_configured: bool`, masked `api_key_hint: Option<String>` (e.g. `"sk-o...abcd"` via `mask_secret_hint`), `enabled_models`, and `timeout_secs`. Plaintext keys never enter `RedactedConfig`, `SettingsSnapshot`, logs, or error strings.
  - `Config::redacted_with_all_auth(gemini, codex, ollama, openrouter)` builds the 4-provider redacted view while existing 3-argument `Config::redacted_with_auth` delegates with `None`.

---

## 3. Shared `ChatCompletionAdapter` & `ChatCompletionDialect` (`companion-providers`)

### 3.1 Lifted Helpers & Module Layout

Shared pure helpers are lifted from `codex::translate::{request,sse,response}` into `crates/companion-providers/src/translate_common.rs` (re-exported by `codex::translate::*` with zero behavioral change to `codex` or `ollama`):
- `CallIdCorrelator` (`register_call`, `resolve_response`), `normalize_gemini_schema`, `extract_developer_instructions`, `extract_tool_config`, `format_gemini_sse_frame`, `fnv1a_64`, `sanitize_upstream_error_slug`, and bounded SSE / tool-argument memory constants (`2 MiB` SSE event, `2 MiB` per tool call, `4 MiB` total tool args, `MAX_CONCURRENT_TOOL_CALLS = 128`).

`crates/companion-providers/src/chat_completions/` stays modular (`mod.rs`, `dialect.rs`, `request.rs`, `reasoning.rs`, `sse.rs`, `response.rs`, `adapter.rs`, sibling `tests.rs`) and **SQLite-free**.

### 3.2 `ChatCompletionDialect` & `UsageCostObserver` Seam

`ChatCompletionAdapter<D: ChatCompletionDialect>` implements `ProviderAdapter` by delegating provider-specific policy to `D`:

| Dialect Method / Hook | Purpose | OpenRouter Configuration |
| --- | --- | --- |
| `provider_name()` / `provider_display_name()` | Logs & sanitized Gemini errors | `"openrouter"` / `"OpenRouter"` |
| `completions_path()` | Relative path appended to `base_url` | `"/chat/completions"` |
| `synthetic_response_id_prefix()` | Fallback `responseId` prefix when upstream omits/invalidates `id` | `"agyc-or-"` |
| `thought_signature_prefix()` | Base64 `thoughtSignature` namespace prefix | `"agyc:chat:v1:"` |
| `resolve_model(url_model)` | Resolves proxy slug to `(upstream_model_id, canonical_model_id, effort_override)` | Decodes `or--` bijective slug + optional `~e<effort>` |
| `bearer_token()` | Retrieves `SecretString` for `Authorization: Bearer` (fails closed with `NotAuthenticated`) | Loads `auth/openrouter.json` (ignores `ForwardRequest::api_key_override`) |
| `extra_headers()` | Static attribution/routing headers | `HTTP-Referer: https://github.com/Jacksunwei/agy-companion`, `X-Title: Antigravity Companion` |
| `max_tokens_field()` | `MaxTokens` vs `MaxCompletionTokens` | `MaxTokens` |
| `send_stream_options_include_usage()` | Emits `stream_options: { include_usage: true }` on streams | `true` |
| `reasoning_request_format(model)` | `None` \| `OpenAiEffort` \| `OpenRouterObject` | `OpenRouterObject` |
| `supports_reasoning_details_roundtrip()` | Enables polymorphic `reasoning_details[]` replay | `true` |
| `customize_request_body(&mut body, &resolved)` | Provider-specific JSON body extensions | Injects `"usage": { "include": true }` so OpenRouter returns exact `usage.cost` & `cost_details` |
| `usage_cost_observer()` | Optional `Arc<dyn UsageCostObserver>` callback | Bridges `ObservedCallCost` to `companion-cli`'s bounded `mpsc` `OpenRouterQuotaStore` writer |

`ObservedCallCost` captures `response_id`, `upstream_model`, `canonical_model`, `prompt_tokens`, `completion_tokens`, `cached_tokens`, `cache_write_tokens`, `reasoning_tokens`, `cost_usd: Option<f64>`, `upstream_inference_cost_usd: Option<f64>`, and `is_byok: bool`.

> **BYOK vs. direct billing semantics:** When `is_byok == false`, `usage.cost` is the **total billed USD** (never add `upstream_inference_cost` on top). When `is_byok == true`, `usage.cost` is OpenRouter's platform fee and `usage.cost_details.upstream_inference_cost` is the separate upstream provider inference charge.

### 3.3 Gemini ↔ `/v1/chat/completions` Translation Contract

| Gemini Field / Direction | `/v1/chat/completions` Mapping | Key Invariants & Edge Cases |
| --- | --- | --- |
| `systemInstruction` / `system_instruction` | Leading `{ "role": "system", "content": "<joined>" }` | Uses `extract_developer_instructions`; omitted when blank. |
| `contents[]` (`role: "user"`) | String `content` or multipart `text` + `image_url` (`data:<mime>;base64,...`) | Allows `image/png`, `image/jpeg`, `image/webp`, `image/gif`; fails closed (`InvalidRequest`) on `fileData`/`file_data` or unsupported binary MIME types. |
| `contents[]` (`role: "model"`) | `{ "role": "assistant", "content": <text or null>, "tool_calls": [...], "reasoning_details": [...] }` | Visible `text` (`thought != true`) joins into `content`; `functionCall` parts register deterministic IDs via `CallIdCorrelator` with compact JSON `arguments` (`"{}"` when omitted). Plain `thought: true` text without `thoughtSignature` is never echoed as visible assistant content. |
| `contents[]` (`functionResponse`) | One `{ "role": "tool", "tool_call_id": "<correlated>", "content": "<json>" }` per response | **Ordering invariant:** Accept results in both `user` and `model` turns. A result in a `model` turn ends the current assistant message; results in a `user` turn precede trailing text/image content. |
| `tools[].functionDeclarations` | `tools: [{ "type": "function", "function": { "name", "description", "parameters" } }]` | Uses `normalize_gemini_schema` (lowercases Gemini `STRING`/`OBJECT`, converts `nullable: true`, strips unsupported keywords). Ignores non-function built-in tools gracefully (matching `codex/translate/request.rs`). |
| `toolConfig.functionCallingConfig` | `tool_choice`: `AUTO` → `"auto"`, `NONE` → `"none"`, `ANY` → `"required"` (or explicit single function when `allowedFunctionNames.len() == 1`) | Emitted only when `tools` is non-empty. |
| `generationConfig` sampling & JSON | `temperature`, `top_p`, `max_tokens`/`max_completion_tokens`, `stop`; `responseMimeType: "application/json"` → `response_format: { "type": "json_object" }` or `json_schema` (`strict: false`) | Rejects `NaN`/infinite floats; `strict: false` avoids third-party OpenAI strict-subset rejections across heterogeneous OpenRouter backends. |
| `generationConfig.thinkingConfig` + slug effort | `OpenRouterObject`: `"reasoning": { "effort": "minimal"\|"low"\|"medium"\|"high"\|"xhigh" }` or `{ "max_tokens": N }` (when `thinkingBudget > 0` without effort) or `{ "effort": "none" }` (when `thinkingBudget == 0`). `OpenAiEffort`: `"reasoning_effort"`. | Slug effort override (`~e<effort>`) takes precedence over generic defaults. |
| **`reasoning_details[]` round-trip** | Outbound: base64-decode `thoughtSignature` starting with `agyc:chat:v1:` into `assistant.reasoning_details` (deduplicated, `<= 512 KiB`). Inbound: merge incremental `reasoning_details[]` polymorphically by `(index, id, type)` (`reasoning.summary` concatenates `summary` & streams as `thought: true`; `reasoning.text` concatenates `text` preserving `signature`/`format`/`id`/`index`; `reasoning.encrypted` preserves `data` & provider fields verbatim) and encode `base64("agyc:chat:v1:" + json)` into `thoughtSignature`. | Passes Go `protojson` `bytes` validation and triggers `routes/thought_sig.rs` single-retry healing if switching mid-chat to Gemini Developer API. Foreign signatures are ignored on outbound replay. |
| **Streaming SSE framing** | • Ignore `:` SSE keep-alive comments (OpenRouter emits `: OPENROUTER PROCESSING` while reasoning models warm up; bounded line-length cap).<br>• Stream `delta.reasoning` / `delta.reasoning_content` / `delta.reasoning_details[].{text,summary}` as `{ "thought": true, "text": "..." }`, and `delta.content` as `{ "text": "..." }`.<br>• Buffer `delta.tool_calls[]` per `index` (bounded `128` calls / `2 MiB` each / `4 MiB` total); emit `functionCall` at `finish_reason: "tool_calls"` or turn end (`""` → `{}` for 0-arg tools; invalid/non-object JSON fails closed with `ProviderError::Upstream`).<br>• **Post-`finish_reason` usage chunk:** OpenRouter sends `finish_reason` on the penultimate chunk and `choices: []` + `usage` (`cost`, `cost_details`) on a trailing chunk before `data: [DONE]`. Emit `usageMetadata` cleanly on that trailing chunk without duplicating `finishReason`, and invoke `UsageCostObserver` once. | **Mid-stream EOF abort (Layer 1 sleep/wake):** Require a terminal `finish_reason` (`stop` \| `tool_calls` \| `function_call` \| `length` \| `content_filter`); premature TCP EOF, bare `[DONE]` without `finish_reason`, `finish_reason: "error"`, or mid-stream HTTP 200 `data: {"error": ...}` frames return `Err(ProviderError::Upstream(...))` so `UsageTeeStream` records `errored = true`. |
| `finish_reason` | `"stop"` / `"tool_calls"` / `"function_call"` → `"STOP"`, `"length"` → `"MAX_TOKENS"`, `"content_filter"` → `"SAFETY"`, `"error"` → stream abort / `503` | Matches `codex` and `ollama` Gemini semantics. |
| `responseId` | `sanitize_response_id(&id)` or once-per-request `<prefix><uuid_v4>` (`agyc-or-<uuid>`) | Emitted on every SSE frame and unary response so `UsageTeeStream` and `openrouter_call_costs` join deterministically on `response_id`. |
| `usage` token mapping | `prompt_tokens` → `promptTokenCount`, `completion_tokens` → `candidatesTokenCount`, `total_tokens` → `totalTokenCount`, `prompt_tokens_details.cached_tokens` → `cachedContentTokenCount`, `completion_tokens_details.reasoning_tokens` → `thoughtsTokenCount` | Uses `saturating_sub` if `prompt_tokens < cached_tokens`; `prompt_tokens_details.cache_write_tokens` flows into `ObservedCallCost` without mutating Gemini wire fields. |
| Upstream HTTP errors (`4xx`/`5xx`) | Bounded body read (`<= 64 KiB`); parse `error.code` accepting **both JSON integers** (e.g. `402`) **and strings** (`sanitize_upstream_error_slug`); strip `error.message` and `error.metadata` completely; propagate validated `Retry-After` via `attach_retry_info`. | Maps `402` → `402 RESOURCE_EXHAUSTED` (`"OpenRouter account has insufficient credits"`), `401` → `UNAUTHENTICATED`, `429` → `RESOURCE_EXHAUSTED`, `408`/`504` → `DEADLINE_EXCEEDED`, `502`/`503` → `UNAVAILABLE`. |

### 3.4 Transport & Sleep/Wake Resilience

- Injects the shared `Arc<WakeDetector>` into `RotatingHttpClient::new(wake_detector, ...)` (`10s` connect timeout, `30s` idle pool timeout, `15s` TCP keepalive, `Policy::none()`, zero compression per S4) so macOS/Linux wake events rotate OpenRouter's connection pool automatically.
- `POST /chat/completions` uses `send_with_connect_retry` (retries **once** after `750ms` strictly on pre-commit connect errors).
- Read-only metadata RPCs (`GET /api/v1/models`, `GET /api/v1/key`) use `15s` bounded timeouts and retry once on transient connect errors only (S3).

---

## 4. `OpenRouterProvider` Catalog, Pricing & Key Spend Polling

Module layout: `crates/companion-providers/src/openrouter/{mod,provider,catalog,key_info,tests}.rs`.

### 4.1 Live `/api/v1/models` Cache & Defensive Pricing (`catalog.rs`)

- **Request:** `GET <base_url>/models` (with `Authorization: Bearer <key>` when available so account-scoped routing is reflected), bounded streaming body cap `MAX_OPENROUTER_MODELS_BODY_BYTES = 16 MiB`.
- **Defensive parsing:** Skips individual malformed `data[]` items rather than failing the whole catalog. Parses `id` (validated via `validate_openrouter_model_id`), sanitized `name`, `context_length`, `top_provider.max_completion_tokens`, `pricing.{prompt,completion,input_cache_read,input_cache_write,request,image}`, `supported_parameters` (`supports_reasoning`, `supports_tools`, `supports_structured_outputs`), and `architecture.input_modalities` (`supports_vision`).
- **Negative / dynamic pricing guard:** `parse_non_negative_usd_rate` accepts JSON string (`"0.000003"`) or numeric values and maps `< 0.0`, `NaN`, or infinite values to `None` (dynamic/unpriced — OpenRouter uses `"-1"` on `openrouter/auto`, which must **never** be treated as `$0.00` free).
- **Caching:** In-memory `RwLock<Option<CachedCatalog>>` with `15`-minute TTL and stale-while-error fallback. Successful refreshes invoke `OpenRouterCatalogPriceObserver::on_catalog_prices` to sync live rates into `openrouter-quota.db`.

### 4.2 Curated Starter Catalog (`companion-core/src/models/openrouter.rs`)

Capability-ordered frontier models following [`.agents/rules/product-ux.md`](../../.agents/rules/product-ux.md) with `(OpenRouter)` suffix and per-family icon hints (any valid user-configured `/api/v1/models` ID is also supported dynamically):

| Canonical OpenRouter ID | Display Name | Family Icon Hint | Effort Variants | Default Reasoning |
| --- | --- | --- | --- | --- |
| `anthropic/claude-opus-4.6` | `Claude Opus 4.6 (OpenRouter)` | `claude` | `low`, `medium`, `high`, `xhigh` | Yes |
| `anthropic/claude-sonnet-4.6` | `Claude Sonnet 4.6 (OpenRouter)` | `claude` | `low`, `medium`, `high` | Yes |
| `openai/gpt-5.4` | `GPT-5.4 (OpenRouter)` | `openai` | `low`, `medium`, `high`, `xhigh` | Yes |
| `google/gemini-3.1-pro-preview` | `Gemini 3.1 Pro (OpenRouter)` | `gemini` | `low`, `medium`, `high` | Yes |
| `deepseek/deepseek-r1` | `DeepSeek R1 (OpenRouter)` | `deepseek` | `medium`, `high` | Yes |
| `deepseek/deepseek-v3.2` | `DeepSeek V3.2 (OpenRouter)` | `deepseek` | — | Optional |
| `qwen/qwen3-coder` | `Qwen3 Coder (OpenRouter)` | `qwen` | — | Optional |
| `meta-llama/llama-4-maverick` | `Llama 4 Maverick (OpenRouter)` | `meta` | — | No |

### 4.3 `GET /api/v1/key` Spend & Limit Polling (`key_info.rs`)

- **Request:** `GET <base_url>/key` with `Authorization: Bearer <api_key>`, bounded body read `<= 128 KiB`. Note: works with standard inference API keys (unlike `/api/v1/credits`, which requires a separate Management Key).
- **Fields (`OpenRouterKeyInfo`):** `label`, `limit` (`None` = unlimited), `limit_remaining`, `limit_reset` (`"daily" | "weekly" | "monthly" | null`), `include_byok_in_limit`, `usage`, `usage_daily`, `usage_weekly`, `usage_monthly`, `byok_usage`, `byok_usage_daily`, `byok_usage_weekly`, `byok_usage_monthly`, `is_free_tier`, `is_provisioning_key`, optional `rate_limit.{requests,interval}`, `free_model_daily_requests`, and `fetched_at_ms`.
- **Float sanitization & cooldown:** Non-finite or negative numbers sanitize to `0.0` / `None`. Polling enforces a `60s` minimum interval with exponential backoff on `429`/`5xx`, persisted via `next_allowed_poll_at_ms` in `openrouter-quota.db`.

---

## 5. Proxy Slug Encoding, CloudCode `M700..=M799` Slots & Icons

### 5.1 Strictly Bijective `or--` Proxy Slug (`companion-core/src/models/openrouter.rs`)

- **Canonical validation (`validate_openrouter_model_id`):** Case-preserving ASCII, length `3..=160` (`MAX_OPENROUTER_MODEL_LEN = 160`), `[a-zA-Z0-9._:/-]`, no `..` or whitespace, **exactly one** `/` separating `<provider>/<model>` with non-empty segments and no trailing `:`.
- **Encoding (`openrouter_to_proxy_slug(id, effort)`):** Outputs `[a-zA-Z0-9._~-]` (100% RFC 3986 `reg-name` & Go `url.Parse` safe, capped at `MAX_OPENROUTER_SLUG_LEN = 220`):
  1. `~` → `~0`, `/` → `~s`, `:` → `~c`
  2. Prepend `"or--"`
  3. Append optional `~e<effort>` (`minimal` | `low` | `medium` | `high` | `xhigh`) for `modelUrl` only.
- **Examples:**
  - `anthropic/claude-sonnet-4.6` → `or--anthropic~sclaude-sonnet-4.6` (with `high`: `or--anthropic~sclaude-sonnet-4.6~ehigh`)
  - `meta-llama/llama-4-maverick:free` → `or--meta-llama~sllama-4-maverick~cfree`
  - `openai/o3-mini-high` → `or--openai~so3-mini-high`
- **Canonicalization short-circuit (`canonicalize_model_id_step`):** Short-circuits `or--*` proxy slugs (bijective decode + curated `companion/<base_slug>-<effort>` lookup) and canonical `<org>/<model>` IDs containing `/` right after prefix stripping so real model names like `openai/o3-mini-high` are never truncated by generic `-high`/`-low`/`-max` stripping.

### 5.2 Disjoint `M700..=M799` Slots & CloudCode Injection (`companion-proxy`)

- **`slots.rs`:** Leaves `M334..=M399` completely untouched (zero shift to Gemini `M334..=M350`, Codex `M351..=M364`, Ollama `M365..=M395`). Allocates **`M700..=M799`** (100 contiguous slots above Antigravity's `M681` built-in ceiling with an 18-slot buffer):
  - `M700..=M759` (60 slots): pinned curated OpenRouter models & effort variants (`OPENROUTER_CURATED_SLOT_TABLE`).
  - `M760..=M799` (40 slots): deterministic `760 + (fnv1a_64(key) as u32 % 40)` linear-probing dynamic slots skipping any live upstream `used_enums`, spilling into unused `M700..=M759` slots before warning cleanly if saturated.
- **`catalog.rs` `groupedModels` decoupling:**
  - `groupedModels` key: `companion/<base_slug>` with `thinkingSuffix: "<effort>"`
  - `models{}` key & `agentModelSorts`: `companion/<base_slug>-<effort>`
  - `modelUrl`: `gemini-api://<base_slug>~e<effort>`
- **`icons.rs`:** Adds `ModelIconFamily::Claude` and `ModelIconFamily::OpenRouter` fallback SVGs (each `<= 4_096 B` data URI, bumping `ALL` and `ICON_CACHE` to 16 entries) and maps OpenRouter vendor prefixes (`anthropic/*`, `openai/*`, `google/*`, `deepseek/*`, `qwen/*`, `meta-llama/*`, `mistralai/*`, `nvidia/*`, `z-ai/*`, `minimax/*`, fallback `OpenRouter`).
- **`routes/gemini.rs` & `routes/internal.rs`:** Routes `is_openrouter_proxy_slug(&model)` to `active.openrouter_provider` under `UsageOrigin::OpenRouterProxy` (`provider = "openrouter"`, `source = "proxy"`), decodes the slug back to canonical OpenRouter ID for `UsageTeeStream`, leaves `/health` unchanged, and appends enabled OpenRouter proxy slugs to `GET /v1beta/models` only when authenticated & non-empty.

---

## 6. Sibling `openrouter-quota.db`, Sidecar APIs & CLI Diagnostics

### 6.1 `openrouter-quota.db` Schema (`companion-core/src/openrouter_quota/`)

Pure record DTOs compile unconditionally (keeping `companion-providers` SQLite-free); `#[cfg(feature = "sqlite")] OpenRouterQuotaStore` persists `<usage_dir>/openrouter-quota.db` (`0600`, WAL, `busy_timeout = 5000`, `PRAGMA user_version = 1`, `fs_safe` guards) while leaving `usage.db` at `PRAGMA user_version = 4`:

| Table | Primary Key | Stored Data |
| --- | --- | --- |
| `openrouter_key_status` | `id INTEGER PRIMARY KEY CHECK (id = 1)` | Latest `GET /api/v1/key` spend/limit/BYOK/free-tier snapshot, `fetched_at_ms`, `next_allowed_poll_at_ms`, `last_error`. |
| `openrouter_model_prices` | `model_id TEXT PRIMARY KEY` | Latest `/api/v1/models` `display_name`, `context_length`, `max_output_tokens`, per-token/request/image USD rates, capability flags (`supports_reasoning`, `supports_vision`, `supports_tools`), `updated_at_ms`. |
| `openrouter_call_costs` | `response_id TEXT PRIMARY KEY` | Per-call `timestamp_utc`, canonical `model`, token breakdown (incl. `cache_write_tokens`), exact `cost_usd`, `upstream_inference_cost_usd`, `is_byok` (indexed by `timestamp_utc`). |

See [`usage-accounting.md`](usage-accounting.md) for the 3-tier cost resolution hierarchy (exact `openrouter_call_costs` → live `openrouter_model_prices` estimate → unpriced `—`).

### 6.2 Sidecar Backend APIs, `ls_collector` & `doctor`

- **`companion-ui` (`types.rs`, `tools.rs`, `server.rs`):**
  - `SaveSettingsArgs` gains `providers.openrouter: Option<OpenRouterSettingsPatch>` (`#[serde(default, deny_unknown_fields)]`: write-only `api_key: Option<ApiKeyPatch>`, `base_url`, `enabled_models`).
  - `TestConnectionProvider::OpenRouter` validates credentials via `GET /api/v1/key`.
  - `SettingsSnapshot` gains `#[serde(default, skip_serializing_if = "Option::is_none")] pub openrouter_key_status: Option<OpenRouterKeyStatusSnapshot>`.
  - `CompanionUiServer` exposes `get_openrouter_models` and `get_openrouter_key`.
- **`companion-cli/src/sidecar_ui/mod.rs`:** Mounts `POST /_api/get_openrouter_models` and `POST /_api/get_openrouter_key` on the Sidecar Axum router, both guarded by `reject_invalid_api_request` (`X-Sidecar-Token` `401` + `Content-Type: application/json` `415`, S2).
- **`companion-cli/src/ls_collector/catalog.rs`:** Checks `is_openrouter_model_candidate` **FIRST** (before Ollama, Codex, and Gemini) matching `or--` slugs, canonical `<org>/<model>` containing `/`, or `"(OpenRouter)"` display names so OpenRouter turns for `openai/*`, `google/*`, or `deepseek/*` models are never misattributed to Codex, Gemini, or Ollama.
- **`companion-cli/src/doctor/mod.rs`:** Adds `auth_openrouter` (passing silently when absent, reporting redacted status & adding `"OpenRouter"` to active providers when present).

---

## 7. S1–S8 Security & Invariant Matrix

| Invariant | Enforcement for `ChatCompletionAdapter` & OpenRouter |
| --- | --- |
| **S1 (Loopback only)** | No new listener; reuses `127.0.0.1` proxy & Sidecar Web UI binds. |
| **S2 (Secret redaction & `0600`)** | `0700` `auth/` + `0600` atomic `auth/openrouter.json`; `SecretString` in memory; write-only `ApiKeyPatch`; `PROXY_PLACEHOLDER_API_KEY` quarantined; `ForwardRequest::api_key_override` ignored; `#[serde(deny_unknown_fields)]` on `/_api/*` patches; `POST /_api/get_openrouter_{models,key}` gated by `X-Sidecar-Token` (`401`) + `application/json` (`415`); `0600` `openrouter-quota.db`; `hyper`/`reqwest` capped at `INFO`; sanitized upstream errors strip raw `message`/`metadata`. |
| **S3 (SSRF & upstream auth)** | `Authorization: Bearer` header only (never `?key=`); `validate_upstream_url` enforces `https://` remotely (`http://` strictly for `127.0.0.1`/`localhost`); `Policy::none()` redirects; read-only retries on `/models` & `/key`, single pre-commit connect retry on `/chat/completions`. |
| **S4 (Zero compression & streaming)** | Shared zero-compression `reqwest` client; Gemini pass-through bytes untouched; token-by-token SSE translation without full-response buffering. |
| **S5 (Pure DOM & strict CSP)** | `ui/` is completely untouched in the backend rollout; future UI PR must satisfy zero `innerHTML`, same-origin `/_api/*` only in `ui/src/transport.ts`, and `< 512 KiB` single-file bundle. |
| **S6 (XDG + Windows & fail-closed I/O)** | `auth/openrouter.json` derives from resolved `config.json` parent; `openrouter-quota.db` lives under resolved `usage_dir`; `fs_safe` rejects symlinks, FIFOs, `..`, NUL, and oversized files. |
| **S7 (Minimal HTTP & body limits)** | Reuses `GET`/`POST` routes, `64 MiB` inbound cap, `nosniff`, `no-store`; outbound metadata & error bodies use strict streaming byte caps (`16 MiB` `/models`, `128 KiB` `/key`, `64 KiB` errors). |
| **S8 (Packaging & zero-prereq)** | Pure Rust (`#![forbid(unsafe_code)]`) with zero new runtime dependencies; `companion-providers` stays SQLite-free. |
