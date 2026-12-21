---
status: canonical
last_verified: 2026-12-20
---

# OpenRouter Provider & Reusable `ChatCompletionAdapter` Specification

> **Status:** Canonical (`v0.2.x` — see [ADR 0002](../decisions/0002-chat-completions-adapter-and-openrouter.md) and [`aux-panel-ui.md`](aux-panel-ui.md))
> **Scope:** Reusable composition-based `ChatCompletionAdapter` + `ChatCompletionDialect` in `companion-providers`, `OpenRouterProvider` (`auth/openrouter.json`, `/api/v1/chat/completions`, Policy 3 coding-fitness tagging over `/api/v1/models`, parallel best-effort `/api/v1/endpoints/zdr` join, Tier 3 `zdr_only` enforcement, `/api/v1/key` spend/limit polling), `openrouter-quota.db` (`user_version = 1`; `usage.db` stays `v4`), CloudCode `M700..=M799` slot injection, dynamic vision/metadata hydration & `maxOutputTokens` cap, bijective `or--` proxy slugs, Sidecar backend APIs (`POST /_api/get_openrouter_{models,key}`), `ls_collector` precedence, and `doctor` checks.
> **Dark/Dormant Unconfigured Guarantee:** When `auth/openrouter.json` is absent and OpenRouter config is at defaults, OpenRouter remains dormant with zero CloudCode injection and no `openrouter-quota.db` created on disk. Aux Panel Settings UI and Monitor/Usage live pricing integration are specified in [`aux-panel-ui.md`](aux-panel-ui.md).

---

## 1. Architecture & Dark-By-Default Rollout Contract

OpenRouter integrates into `agy-companion`'s direct 1-hop `Gemini ↔ Provider` pipeline by composing a shared, provider-agnostic OpenAI Chat Completions adapter:

```mermaid
flowchart LR
    AGY["Antigravity App / CLI<br/>POST /v1beta/models/or--...:streamGenerateContent?alt=sse"] --> Route["companion-proxy/src/routes/gemini.rs<br/>parse_routing_slug() -> ProviderId::OpenRouter"]
    Route --> Adapter["ChatCompletionAdapter&lt;OpenRouterDialect&gt;<br/>1-hop Gemini &lt;-&gt; /api/v1/chat/completions (+ optional ZDR)"]
    Adapter --> OR["OpenRouter API<br/>https://openrouter.ai/api/v1"]
    Adapter -.->|"Gemini usageMetadata<br/>(provider=openrouter)"| Tee["UsageTeeStream -> usage.db (v4)"]
    Adapter -.->|"ObservedCallCost<br/>(UsageCostObserver)"| QWriter["companion-cli mpsc + spawn_blocking<br/>-> openrouter-quota.db (0600, v1)"]
    ORCat["OpenRouterCatalogCache<br/>/models + parallel /endpoints/zdr + /key"] -.->|"OpenRouterCatalogPriceObserver<br/>(all valid-ID models)"| QWriter
    ORCat -.->|"OpenRouterMetadataCache<br/>(SQLite-free in-memory + mtime loader)"| CC["companion-proxy CloudCode<br/>openrouter_meta.rs hydration"]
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

- **Defaults:** `DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1"`, `DEFAULT_TIMEOUT_SECS = 900`, `MAX_OPENROUTER_ENABLED_MODELS = 64`, `zdr_only = false`.
- **`OpenRouterConfig`** (`crates/companion-core/src/config/mod.rs`, paired with `RawOpenRouterConfig` for non-leaking dual-layer parsing and `OpenRouterConfigPatch` — **no** `deny_unknown_fields` on `config.json` structs to preserve downgrade forward-compatibility):
  - `base_url: String` (validated by `companion_core::validate_upstream_url`: `https://` remotely; `http://` strictly for literal `127.0.0.1` and `localhost` per S3).
  - `enabled_models: Vec<String>` (canonical OpenRouter IDs normalized via `normalize_openrouter_config_model_id`, validated by `validate_openrouter_config_model_id`, deduplicated preserving order, and capped at `64`). `validate_openrouter_model_id` stays strict `<org>/<model>` for upstream `/api/v1/models` parsing, while `validate_openrouter_config_model_id` also admits canonical rolling `"deepseek-v4.1-flash"` (migrating un-modifiered `deepseek/deepseek-v4.1-flash{,-1017,-1214}` snapshots on load while leaving `:tee`/`:free` modifier variants untouched). Defaults to `default_enabled_openrouter_models()` (the 6 default-ON curated models). **Explicit `enabled_models: []` is a non-destructive pause (`0` models injected)** — identical to Gemini, Codex, and Ollama.
  - `timeout_secs: u64` (validated identically to `OllamaConfig`).
  - `zdr_only: bool` (`#[serde(default, skip_serializing_if = "std::ops::Not::not")]`, included in `OpenRouterConfig::is_default()`): Tier 3 request-time Zero Data Retention toggle.
- **`RedactedOpenRouterConfig`** (`crates/companion-core/src/redaction.rs`):
  - Exposes `base_url`, `api_key_configured: bool`, masked `api_key_hint: Option<String>` (e.g. `"sk-o...abcd"` via `mask_secret_hint`, omitted when `None`), `enabled_models`, `timeout_secs`, and `zdr_only: bool` (omitted when `false`, included in `is_default()`). Plaintext keys never enter `RedactedConfig`, `SettingsSnapshot`, logs, or error strings.
  - `Config::redacted_with_all_auth(gemini, codex, ollama, openrouter)` builds the 4-provider redacted view while existing 3-argument `Config::redacted_with_auth` delegates with `None`.
- **`ActiveProvider` hot-reload guard (`crates/companion-proxy/src/lib.rs`):** `ActiveProvider` tracks `openrouter_zdr_only: bool`, and `build_active_provider` includes `prev.openrouter_zdr_only == config.providers.openrouter.zdr_only` in the `openrouter_client` reuse check so toggling `zdr_only` in `config.json` immediately rebuilds `OpenRouterProvider` and never reuses a stale client.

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
| `thought_signature_prefix()` | Base64 `thoughtSignature` namespace prefix | `"agyc:chat:v1:"` (OpenCode Go uses its own `"agyc:ocgo:v1:"`; Anthropic Messages uses model-scoped `"agyc:anthropic:v1:<upstream_model>:"`; each dialect ignores the others' signatures) |
| `resolve_model(url_model)` | Resolves proxy slug to `(upstream_model_id, canonical_model_id, Option<RoutingEffort>)` | Decodes `or--` bijective slug + optional `~e<effort>` via `parse_routing_slug()`, then applies `resolve_openrouter_upstream_model()` so canonical `"deepseek-v4.1-flash"` (and legacy snapshots) sends `"deepseek/deepseek-v4.1-flash-1214"` upstream and to `openrouter-quota.db` |
| `bearer_token()` | Retrieves `SecretString` for `Authorization: Bearer` (fails closed with `NotAuthenticated`) | Loads `auth/openrouter.json` (ignores `ForwardRequest::api_key_override`) |
| `extra_headers()` | Static attribution/routing headers | `HTTP-Referer: https://github.com/Jacksunwei/agy-companion`, `X-Title: Antigravity Companion` |
| `max_tokens_field()` | `MaxTokens` vs `MaxCompletionTokens` | `MaxTokens` |
| `send_stream_options_include_usage()` | Emits `stream_options: { include_usage: true }` on streams | `true` |
| `reasoning_request_format(model)` | `None` \| `OpenAiEffort` \| `OpenRouterObject` | `OpenRouterObject` |
| `supports_reasoning_details_roundtrip(upstream_model)` | Enables polymorphic `reasoning_details[]` replay | `true` (OpenCode Go resolves per-model via its catalog `reasoning_field`) |
| `customize_request_body(&mut body, &resolved)` | Provider-specific JSON body extensions | Injects `"usage": { "include": true }`; when `zdr_only == true`, also injects `"provider": { "zdr": true, "data_collection": "deny" }` (fail-closed HTTP `404` if no eligible ZDR endpoint exists) |
| `not_found_error_hint()` | Optional provider hint appended to sanitized HTTP `404` messages | Returns ZDR guidance when `zdr_only == true` via `sanitize_chat_completion_error_json_with_hint` (`"Zero Data Retention is enabled — this model may have no eligible ZDR endpoint for your account"`) |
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
| `tools[].functionDeclarations` | `tools: [{ "type": "function", "function": { "name", "description", "parameters" } }]` | Uses `normalize_gemini_schema` (lowercases Gemini `STRING`/`OBJECT`, converts `nullable: true`, strips unsupported keywords). Ignores non-function built-in tools gracefully (matching `responses/request.rs`). |
| `toolConfig.functionCallingConfig` | `tool_choice`: `AUTO` → `"auto"`, `NONE` → `"none"`, `ANY` → `"required"` (or explicit single function when `allowedFunctionNames.len() == 1`) | Emitted only when `tools` is non-empty. |
| `generationConfig` sampling & JSON | `temperature`, `top_p`, `max_tokens`/`max_completion_tokens`, `stop`; `responseMimeType: "application/json"` → `response_format: { "type": "json_object" }` or `json_schema` (`strict: false`) | Rejects `NaN`/infinite floats; `strict: false` avoids third-party OpenAI strict-subset rejections across heterogeneous OpenRouter backends. |
| `generationConfig.thinkingConfig` + slug effort | `OpenRouterObject`: `"reasoning": { "effort": "minimal"\|"low"\|"medium"\|"high"\|"xhigh" }` or `{ "max_tokens": N }` (when `thinkingBudget > 0` without effort) or `{ "effort": "none" }` (`RoutingEffort::Off` or `thinkingBudget == 0`). `OpenAiEffort`: `"reasoning_effort"` (`Minimal`/`Low` → `"low"`, `Medium` → `"medium"`, `High`/`XHigh`/`Max` → `"high"`). | `ResolvedChatModel.effort_override` (`Option<RoutingEffort>`) takes precedence over generic defaults (`RoutingEffort::On` defers to `thinkingConfig`; `Max` clamps to `"xhigh"` under `OpenRouterObject`). |
| **`reasoning_details[]` round-trip** | Outbound: base64-decode `thoughtSignature` starting with `agyc:chat:v1:` into `assistant.reasoning_details` (deduplicated). Inbound: merge incremental `reasoning_details[]` polymorphically by `(index, id, type)` (`reasoning.summary` concatenates `summary` & streams as `thought: true`; `reasoning.text` concatenates `text` preserving `signature`/`format`/`id`/`index`; `reasoning.encrypted` preserves `data` & provider fields verbatim) and encode `base64("agyc:chat:v1:" + json)` into `thoughtSignature`. | Passes Go `protojson` `bytes` validation and is stripped proactively by `GeminiAdapter<AiStudioDialect>` on ingress when switching mid-chat to Google AI Studio (and by `routes/thought_sig.rs` on CloudCode generation ingress). Foreign signatures are ignored on outbound replay (including OpenCode Go's `agyc:ocgo:v1:` and Anthropic Messages' `agyc:anthropic:v1:<upstream_model>:` namespaces, and vice versa). |
| **Streaming SSE framing** | • Ignore `:` SSE keep-alive comments (OpenRouter emits `: OPENROUTER PROCESSING` while reasoning models warm up; bounded line-length cap).<br>• Stream `delta.reasoning` / `delta.reasoning_content` / `delta.reasoning_details[].{text,summary}` as `{ "thought": true, "text": "..." }`, and `delta.content` as `{ "text": "..." }`.<br>• Buffer `delta.tool_calls[]` per `index` (bounded `128` calls / `2 MiB` each / `4 MiB` total); emit `functionCall` at `finish_reason: "tool_calls"` or turn end (`""` → `{}` for 0-arg tools; invalid/non-object JSON fails closed with `ProviderError::Upstream`).<br>• **Post-`finish_reason` usage chunk:** OpenRouter sends `finish_reason` on the penultimate chunk and `choices: []` + `usage` (`cost`, `cost_details`) on a trailing chunk before `data: [DONE]`. Emit `usageMetadata` cleanly on that trailing chunk without duplicating `finishReason`, and invoke `UsageCostObserver` once. | **Mid-stream EOF abort (Layer 1 sleep/wake):** Require a terminal `finish_reason` (`stop` \| `tool_calls` \| `function_call` \| `length` \| `content_filter`); premature TCP EOF, bare `[DONE]` without `finish_reason`, `finish_reason: "error"`, or mid-stream HTTP 200 `data: {"error": ...}` frames return `Err(ProviderError::Upstream(...))` so `UsageTeeStream` records `errored = true`. |
| `finish_reason` | `"stop"` / `"tool_calls"` / `"function_call"` → `"STOP"`, `"length"` → `"MAX_TOKENS"`, `"content_filter"` → `"SAFETY"`, `"error"` → stream abort / `503` | Matches `codex` and `ollama` Gemini semantics. |
| `responseId` | `sanitize_response_id(&id)` or once-per-request `<prefix><uuid_v4>` (`agyc-or-<uuid>`) | Emitted on every SSE frame and unary response so `UsageTeeStream` and `openrouter_call_costs` join deterministically on `response_id`. |
| `usage` token mapping | `prompt_tokens` → `promptTokenCount`, `completion_tokens` → `candidatesTokenCount`, `total_tokens` → `totalTokenCount`, `prompt_tokens_details.cached_tokens` → `cachedContentTokenCount`, `completion_tokens_details.reasoning_tokens` → `thoughtsTokenCount` | Uses `saturating_sub` if `prompt_tokens < cached_tokens`; `prompt_tokens_details.cache_write_tokens` flows into `ObservedCallCost` without mutating Gemini wire fields. |
| Upstream HTTP errors (`4xx`/`5xx`) | Bounded body read (`<= 64 KiB`); parse `error.code` accepting **both JSON integers** (e.g. `402`) **and strings** (`sanitize_upstream_error_slug`); strip `error.message` and `error.metadata` completely; propagate validated `Retry-After` via `attach_retry_info`. | Maps `402` → `402 RESOURCE_EXHAUSTED` (`"OpenRouter account has insufficient credits"`), `401` → `UNAUTHENTICATED`, `404` / `model_not_found` → `NOT_FOUND` (appending `dialect.not_found_error_hint()` via `sanitize_chat_completion_error_json_with_hint` when `zdr_only == true`), `429` → `RESOURCE_EXHAUSTED`, `408`/`504` → `DEADLINE_EXCEEDED`, `502`/`503` → `UNAVAILABLE`. |

### 3.4 Transport & Sleep/Wake Resilience

- Injects the shared `Arc<WakeDetector>` into `RotatingHttpClient::new(wake_detector, ...)` (`10s` connect timeout, `30s` idle pool timeout, `15s` TCP keepalive, `Policy::none()`, zero compression per S4) so macOS/Linux wake events rotate OpenRouter's connection pool automatically.
- `POST /chat/completions` uses `send_with_connect_retry` (retries **once** after `750ms` strictly on pre-commit connect errors).
- Read-only metadata RPCs (`GET /api/v1/models`, `GET /api/v1/endpoints/zdr`, `GET /api/v1/key`) use `15s` bounded timeouts and retry once on transient connect errors only (S3).

---

## 4. `OpenRouterProvider` Catalog, Policy 3 Tagging, ZDR Discovery & Key Polling

Module layout: `crates/companion-providers/src/openrouter/{mod,provider,catalog,classify,key_info,tests}.rs`.

### 4.1 Live `/api/v1/models` Cache, Policy 3 Coding-Fitness Tagging & Parallel `/endpoints/zdr` (`catalog.rs`, `classify.rs`)

- **Parallel Fetch:** `OpenRouterCatalogCache::fetch_and_store` executes `GET <base_url>/models` (with `Authorization: Bearer <key>` when available, `MAX_OPENROUTER_MODELS_BODY_BYTES = 16 MiB`) and public `GET <base_url>/endpoints/zdr` (no `Authorization` header, `MAX_OPENROUTER_ZDR_BODY_BYTES = 16 MiB`, S3-validated URL) concurrently via `tokio::join!` with a `15`-minute TTL (`DEFAULT_OPENROUTER_CATALOG_TTL`) and stale-while-error fallback.
- **Defensive parsing:** Skips individual malformed `data[]` items rather than failing the whole catalog. Parses `id` (validated via `validate_openrouter_model_id`), sanitized `name`, `context_length`, `top_provider.max_completion_tokens`, `pricing.{prompt,completion,input_cache_read,input_cache_write,request,image}`, `supported_parameters` (`supports_reasoning`, `supports_tools`, `supports_structured_outputs`), and `architecture.{input_modalities,output_modalities}` (`supports_vision`).
- **Negative / dynamic pricing guard:** `parse_non_negative_usd_rate` accepts JSON string (`"0.000003"`) or numeric values and maps `< 0.0`, `NaN`, or infinite values to `None` (dynamic/unpriced — OpenRouter uses `"-1"` on `openrouter/auto`, which must **never** be treated as `$0.00` free).
- **Unconditional price observer:** `OpenRouterCatalogPriceObserver::on_catalog_prices` ALWAYS receives **all** valid-ID models parsed from `/models` (never pre-filtered by `coding_ready` or `zdr_supported`) so `openrouter_model_prices` and the in-memory proxy metadata cache stay complete even for manually pinned models.
- **Policy 3 non-destructive coding-fitness tagging (`classify_coding_fitness` in `classify.rs`):** Every valid-ID `OpenRouterModelInfo` is tagged with `coding_ready: bool` (`coding_filter_reasons.is_empty()`) and `coding_filter_reasons: Vec<CodingFilterReason>` without dropping models from the cache:

| Gate | Input Signal | Rule for `coding_ready == true` | `CodingFilterReason` |
| :---: | --- | --- | --- |
| **G1** | `architecture.input_modalities` | If present and non-empty, contains `"text"` (case-insensitive); fail-open when absent/empty | `non_text_input` |
| **G2** | `architecture.output_modalities` | If present and non-empty, contains `"text"` and excludes `"image"`, `"audio"`, `"video"`; fail-open when absent/empty | `non_text_output` |
| **G3** | `supports_tools` | `"tools"` present in `supported_parameters` | `no_tools` |
| **G4** | `context_length` | `>= 64_000` (fail-closed if `None`) | `low_context` |
| **G5** | `max_output_tokens` | `None` or `>= 8_192` | `low_max_output` |
| **G6** | Meta-routers & dynamic pricing | `!id.starts_with("openrouter/")` (case-insensitive) and both `pricing.prompt` and `pricing.completion` are `Some` | `dynamic_router` |
| **G7** | `:batch` modifier | `!has_colon_modifier(id, "batch")` (colon-token check after first `:`) | `batch_only` |
| **`:online`** | `:online` modifier | `!has_colon_modifier(id, "online")` (avoids default web-search surcharge) | `web_search_surcharge` |
| **G8** | Token-bounded slug denylist | Case-insensitive delimiter-bounded (`/`, `-`, `_`, `:`, `.`) match against safety/roleplay/utility tokens (`llama-guard`, `gpt-oss-safeguard`, `safeguard`, `moderation`, `shieldgemma`, `mythomax`, `euryale`, `rocinante`, `lumimaid`, `unslopnemo`, `hy-mt2`, `schematron`, `deep-research`, `sonar`), left-bounded prefixes (`unslop*`, `hy-mt*`), and `scaledown/{summarize,extract,toolcall}` (verified zero false positives on `anthropic/claude-mythos-5*`) | `non_coding_specialty` |

- Modifiers `:free`, `:tee`, `:exacto`, `:nitro`, `:floor`, `:extended`, and `:thinking` remain allowed when `G1–G8` pass; rolling `~<org>/*-latest` aliases continue to be rejected at ID validation.
- **Best-effort active `/endpoints/zdr` join (`parse_openrouter_zdr_endpoints_response`):**
  - Joins only active endpoints (`status == 0`) by exact `model_id`: `zdr_supported = true` if at least one active endpoint exists; `zdr_strict = true` if at least one active endpoint has `safety_retention == Some(false)` (missing/null `safety_retention` treated fail-safely as non-strict `ZDR*`).
  - **Non-fatal failure semantics (`OpenRouterCatalogSnapshot`):** If `/endpoints/zdr` fails while `/models` succeeds, a warm cache re-joins fresh models against the preserved prior `zdr_map` (`zdr_fetched = true`, `zdr_error = Some(...)`), while a cold start leaves `zdr_supported = false, zdr_strict = false`, sets `zdr_fetched = false`, and records `zdr_error = Some(...)`. Outbound request enforcement (`zdr_only`) is unaffected by discovery outages.
  - ZDR status is volatile routing metadata held strictly in memory — never persisted to `openrouter-quota.db` (which stays at `PRAGMA user_version = 1`).

### 4.2 Curated Starter Catalog (`companion-core/src/models/openrouter.rs`)

Capability-ordered frontier coding models (`6` default-ON + `2` optional, all vision- and reasoning-capable) following [`.agents/rules/product-ux.md`](../../.agents/rules/product-ux.md) with `(OpenRouter)` suffix and per-family icon hints (any valid `/api/v1/models` ID is also supported dynamically):

| Canonical OpenRouter ID | Display Name | Family Icon Hint | Context / Max Out | Effort Variants | Default ON |
| --- | --- | --- | --- | --- | :---: |
| `anthropic/claude-opus-5.5` | `Claude Opus 5.5 (OpenRouter)` | `claude` | `1M` / `128k` | `low`, `medium`, `high`, `xhigh` | Yes |
| `anthropic/claude-sonnet-5.5` | `Claude Sonnet 5.5 (OpenRouter)` | `claude` | `1M` / `128k` | `low`, `medium`, `high` | Yes |
| `openai/gpt-6.3-astra` | `GPT-6.3 Astra (OpenRouter)` | `openai` | `1.05M` / `128k` | `low`, `medium`, `high`, `xhigh` | Yes |
| `google/gemini-4-neon` | `Gemini 4 Neon (OpenRouter)` | `gemini` | `1.05M` / `65k` | `low`, `medium`, `high` | Yes |
| `moonshotai/kimi-k3.1-pro` | `Kimi K3.1 Pro (OpenRouter)` | `kimi` | `1.05M` / `65k` | `medium`, `high` | Yes |
| `deepseek-v4.1-flash` *(resolves to `deepseek/deepseek-v4.1-flash-1214`)* | `DeepSeek V4.1 Flash (OpenRouter)` | `deepseek` | `1.05M` / `65k` | `medium`, `high` | Yes |
| `z-ai/glm-5.4` | `GLM-5.4 (OpenRouter)` | `zai` | `1.05M` / `65k` | `medium`, `high` | No |
| `qwen/qwen4-max` | `Qwen4 Max (OpenRouter)` | `qwen` | `1M` / `128k` | `medium`, `high` | No |

`default_enabled_openrouter_models()` returns the 6 default-ON IDs. DeepSeek V4.1 Flash follows the repo's **latest-only rolling-alias convention** (see [`.agents/rules/product-ux.md`](../../.agents/rules/product-ux.md)): `config.json` and picker slugs store `"deepseek-v4.1-flash"` while `resolve_openrouter_upstream_model()` maps it (and retired snapshots) at request time to OpenRouter's latest concrete checkpoint (`deepseek/deepseek-v4.1-flash-1214`); future checkpoint bumps update only the concrete upstream constant, migration list, and UI fallback pricing/display tables while keeping `"deepseek-v4.1-flash"` untouched. `openrouter_family_hint` maps vendor prefixes `anthropic`, `openai`, `google` (`gemma` for `google/gemma*`, else `gemini`), `deepseek` (plus `"deepseek-v4.1-flash"`), `qwen`, `meta-llama`/`meta`, `mistralai`, `nvidia`, `z-ai`, `minimax`, `moonshotai` (`kimi`), `tencent` (`hunyuan`), `xiaomi`, `x-ai` (`xai`), `stepfun`, `reflection`, and `meituan` (`longcat`), falling back to `openrouter`.

### 4.3 `GET /api/v1/key` Spend & Limit Polling (`key_info.rs`)

- **Request:** `GET <base_url>/key` with `Authorization: Bearer <api_key>`, bounded body read `<= 128 KiB`. Note: works with standard inference API keys (unlike `/api/v1/credits`, which requires a separate Management Key).
- **Fields (`OpenRouterKeyInfo`):** `label`, `limit` (`None` = unlimited), `limit_remaining`, `limit_reset` (`"daily" | "weekly" | "monthly" | null`), `include_byok_in_limit`, `usage`, `usage_daily`, `usage_weekly`, `usage_monthly`, `byok_usage`, `byok_usage_daily`, `byok_usage_weekly`, `byok_usage_monthly`, `is_free_tier`, `is_provisioning_key`, optional `rate_limit.{requests,interval}`, `free_model_daily_requests`, and `fetched_at_ms`.
- **Float sanitization & cooldown:** Non-finite or negative numbers sanitize to `0.0` / `None`. Polling enforces a `60s` minimum interval with exponential backoff on `429`/`5xx`, persisted via `next_allowed_poll_at_ms` in `openrouter-quota.db`.

---

## 5. Proxy Slug Encoding, CloudCode `M700..=M799` Slots & Icons

### 5.1 Strictly Bijective `or--` Proxy Slug (`companion-core/src/models/{routing,openrouter}.rs`)

- **Canonical validation (`validate_openrouter_model_id` vs `validate_openrouter_config_model_id`):** `validate_openrouter_model_id` enforces case-preserving ASCII, length `3..=160` (`MAX_OPENROUTER_MODEL_LEN = 160`), `[a-zA-Z0-9._:/-]`, no `..` or whitespace, and **exactly one** `/` separating `<provider>/<model>` with non-empty segments and no trailing `:` (used by upstream `/api/v1/models` parsing). `validate_openrouter_config_model_id` additionally admits canonical `"deepseek-v4.1-flash"` for `config.json`, `GET /v1beta/models`, and `parse_routing_slug()` while rejecting all other bare strings.
- **Unified codec delegation:** `openrouter_to_proxy_slug(id, effort)` and `parse_openrouter_proxy_slug(slug)` in `companion-core/src/models/openrouter.rs` preserve their public signatures while delegating to the unified `companion-core/src/models/routing/` codec (`ProviderId::OpenRouter`, `CanonicalModelRef`, `RoutingEffort`, `MAX_ROUTING_SLUG_LEN = 256`, `MAX_OPENROUTER_SLUG_LEN = 256`), outputting `[a-zA-Z0-9._~-]` (100% RFC 3986 `reg-name` & Go `url.Parse` safe):
  1. `~` → `~0`, `/` → `~s`, `:` → `~c`
  2. Prepend `"or--"`
  3. Append optional `~e<effort>` (`minimal` | `low` | `medium` | `high` | `xhigh`; `routing` also accepts `off` | `on` | `max`) for `modelUrl` only.
- **Examples:**
  - `anthropic/claude-sonnet-5.5` → `or--anthropic~sclaude-sonnet-5.5` (with `high`: `or--anthropic~sclaude-sonnet-5.5~ehigh`)
  - `deepseek-v4.1-flash` → `or--deepseek-v4.1-flash` (with `high`: `or--deepseek-v4.1-flash~ehigh`)
  - `meta-llama/llama-4-maverick:free` → `or--meta-llama~sllama-4-maverick~cfree`
  - `openai/o3-mini-high` → `or--openai~so3-mini-high`
- **Canonicalization short-circuit (`canonicalize_model_id_step`):** Short-circuits `<provider_code>--*` / `or--*` routing slugs (bijective decode via `parse_routing_slug()` + curated `companion/<base_slug>-<effort>` lookup) and canonical `<org>/<model>` IDs containing `/` right after prefix stripping so real model names like `openai/o3-mini-high` are never truncated by generic `-high`/`-low`/`-max` stripping.

### 5.2 Disjoint `M700..=M799` Slots, Dynamic Metadata Hydration & Icons (`companion-proxy`)

- **`slots.rs`:** Leaves `M334..=M399` completely untouched (zero shift to Gemini `M334..=M350`, Codex `M351..=M364`, Ollama `M365..=M395`). Allocates **`M700..=M799`** (100 contiguous slots above Antigravity's `M681` built-in ceiling with an 18-slot buffer):
  - `M700..=M759` (60 slots): pinned curated OpenRouter models & effort variants (`OPENROUTER_CURATED_SLOT_TABLE`). Legacy offsets `0..=46` (`M700..=M746`, including retired DeepSeek V4.1 Flash snapshots) remain reserved untouched so historical slot bindings never collide; canonical `deepseek-v4.1-flash-{medium,high}` occupy `M747..=M748` (offsets `47..=48`).
  - `M760..=M799` (40 slots): deterministic `760 + (fnv1a_64(key) as u32 % 40)` linear-probing dynamic slots skipping any live upstream `used_enums`, spilling into unused `M700..=M759` slots before warning cleanly if saturated.
- **`catalog.rs` & `openrouter_meta.rs` (`groupedModels`, hydration & output cap):**
  - `groupedModels` key: `companion/<base_slug>` with `thinkingSuffix: "<effort>"`; `models{}` key & `agentModelSorts`: `companion/<base_slug>-<effort>`; `modelUrl`: `gemini-api://<base_slug>~e<effort>`.
  - **SQLite-free in-memory metadata hydration:** `companion-proxy` stays SQLite-free via `OpenRouterMetadataCache` (`Arc<RwLock<HashMap<String, OpenRouterModelPriceRecord>>>`) and an optional mtime-gated `OpenRouterMetadataLoader` injected via `ProxyStateOptions`. At proxy startup (`companion-cli/src/serve.rs`), `metadata_cache` seeds read-only only when `openrouter-quota.db` already exists (S6 dormant — never creates the DB) and updates in-memory on every `on_catalog_prices` call. When `sidecar_ui` runs in a separate `--adopt-running` process, `routes/cloudcode.rs` invokes the mtime-gated loader via `spawn_blocking` (throttled and checking `openrouter-quota.db` / `-wal` `FileStamp`) whenever an enabled non-curated model is absent from `metadata_cache`.
  - **Precedence & unconditional `maxOutputTokens` cap:** `merge_available_models_with_openrouter_and_metadata` (with `merge_available_models_with_openrouter` kept as a backward-compatible wrapper) checks `find_curated_openrouter_model(canonical_id)` first, then `openrouter_metadata` keyed by `resolve_openrouter_upstream_model(canonical_id)` (`context_length`, `max_output_tokens`, `supports_vision` → `supportsImages` + `image/{png,jpeg,webp,gif}` MIME types, `supports_reasoning` → `supportsThinking`), then fallback defaults (`128_000` / `16_384`, `supportsImages: false`). Every path unconditionally clamps `maxOutputTokens` via `raw.min(MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS).min((max_tokens / 2).max(1))` (`MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS = 128_000`) so huge advertised output caps cannot collapse Antigravity's compaction window. `supportsVideo` and `supportsPdf` remain `false`.
- **`icons.rs`:** Maps OpenRouter family hints (`claude`, `openai`, `gemini`, `gemma`, `deepseek`, `qwen`, `meta`, `mistral`, `nvidia`, `zai`, `minimax`, `kimi`, `hunyuan`, `xiaomi`, `xai`, `stepfun`, `reflection`, `longcat`, with unknown hints falling back to `ModelIconFamily::OpenRouter`) to bundled SVG `data:image/svg+xml` icons.
- **`routes/gemini.rs` & `routes/internal.rs`:** `routes/gemini.rs` parses inbound slugs once via `parse_routing_slug()` and resolves `resolve_upstream_model(ProviderId::OpenRouter, &routed.target.upstream_model)`, dispatching to `active.openrouter_provider` under `UsageOrigin::OpenRouterProxy` (`provider = "openrouter"`, `source = "proxy"`) and recording the concrete upstream model (`deepseek/deepseek-v4.1-flash-1214` for `or--deepseek-v4.1-flash`) in `UsageTeeStream`. `routes/internal.rs` leaves `/health` unchanged and appends enabled OpenRouter proxy slugs (normalized via `normalize_openrouter_config_model_id` and validated via `validate_openrouter_config_model_id`) to `GET /v1beta/models` only when authenticated & non-empty.

---

## 6. Sibling `openrouter-quota.db`, Sidecar APIs & CLI Diagnostics

### 6.1 `openrouter-quota.db` Schema (`companion-core/src/openrouter_quota/`)

Pure record DTOs compile unconditionally (keeping `companion-providers` and `companion-proxy` SQLite-free); `#[cfg(feature = "sqlite")] OpenRouterQuotaStore` persists `<usage_dir>/openrouter-quota.db` (`0600`, WAL, `busy_timeout = 5000`, `PRAGMA user_version = 1`, `fs_safe` guards) while leaving `usage.db` at `PRAGMA user_version = 4`. Volatile ZDR endpoint availability is intentionally never persisted in SQLite so `openrouter-quota.db` remains at `user_version = 1`.

| Table | Primary Key | Stored Data |
| --- | --- | --- |
| `openrouter_key_status` | `id INTEGER PRIMARY KEY CHECK (id = 1)` | Latest `GET /api/v1/key` spend/limit/BYOK/free-tier snapshot, `fetched_at_ms`, `next_allowed_poll_at_ms`, `last_error`. |
| `openrouter_model_prices` | `model_id TEXT PRIMARY KEY` | Latest `/api/v1/models` `display_name`, `context_length`, `max_output_tokens`, per-token/request/image USD rates, capability flags (`supports_reasoning`, `supports_vision`, `supports_tools`), `updated_at_ms`. |
| `openrouter_call_costs` | `response_id TEXT PRIMARY KEY` | Per-call `timestamp_utc`, canonical `model`, token breakdown (incl. `cache_write_tokens`), exact `cost_usd`, `upstream_inference_cost_usd`, `is_byok` (indexed by `timestamp_utc`). |

See [`usage-accounting.md`](usage-accounting.md) for the 3-tier cost resolution hierarchy (exact `openrouter_call_costs` → live `openrouter_model_prices` estimate → unpriced `—`).

### 6.2 Sidecar Backend APIs, `ls_collector` & `doctor`

- **`companion-ui` (`types.rs`, `openrouter.rs`, `tools.rs`, `server.rs`):**
  - `SaveSettingsArgs` accepts `providers.openrouter: Option<OpenRouterSettingsPatch>` (`#[serde(default, deny_unknown_fields)]`: write-only `api_key: Option<ApiKeyPatch>`, `base_url`, `enabled_models`, `zdr_only`).
  - `TestConnectionProvider::OpenRouter` validates credentials via `GET /api/v1/key`.
  - `SettingsSnapshot` exposes `#[serde(default, skip_serializing_if = "Option::is_none")] pub openrouter_key_status: Option<OpenRouterKeyStatusSnapshot>`.
  - `POST /_api/get_openrouter_models` accepts `GetOpenRouterModelsArgs { query?, scope?: "all" (default) | "coding", free_only?, force_refresh? }` (`deny_unknown_fields`) and returns `GetOpenRouterModelsResult { models, total_count, coding_ready_count, zdr_fetched, zdr_error?, cached, fetched_at_ms?, curated_models }`. Refreshes update the in-memory `openrouter_metadata_cache` unconditionally while preserving the S6 dormant-DB guard before writing `openrouter_model_prices` to SQLite.
  - `POST /_api/get_openrouter_key` returns cached or refreshed `OpenRouterKeyStatusSnapshot`.
- **`companion-cli/src/sidecar_ui/mod.rs`:** Mounts `POST /_api/get_openrouter_models` and `POST /_api/get_openrouter_key` on the Sidecar Axum router, both guarded by `reject_invalid_api_request` (`X-Sidecar-Token` `401` + `Content-Type: application/json` `415`, S2).
- **`companion-cli/src/ls_collector/catalog.rs`:** Decodes canonical `gemini-api://<routing_slug>` `model_url` values first via `parse_routing_slug()` (`ProviderId::OpenRouter` → `"openrouter"` + `resolve_upstream_model()` so `"deepseek-v4.1-flash"` reconciles to `"deepseek/deepseek-v4.1-flash-1214"`), and in legacy/fallback attribution (even when `modelUrl` is absent) checks `is_openrouter_identifier` **FIRST** (before OpenCode Go, Ollama, Codex, and Gemini) matching `or--` slugs whose payload passes `validate_openrouter_config_model_id` (e.g., `companion/or--deepseek-v4.1-flash-high`), canonical `<org>/<model>` containing `/`, or `"(OpenRouter)"` display names so OpenRouter turns for `openai/*`, `google/*`, or `deepseek*` models are never misattributed to Codex, Gemini, or Ollama.
- **`companion-cli/src/doctor/mod.rs`:** Adds `auth_openrouter` (passing silently when absent, reporting redacted status & adding `"OpenRouter"` to active providers when present).

---

## 7. S1–S8 Security & Invariant Matrix

| Invariant | Enforcement for `ChatCompletionAdapter` & OpenRouter |
| --- | --- |
| **S1 (Loopback only)** | No new listener; reuses `127.0.0.1` proxy & Sidecar Web UI binds. |
| **S2 (Secret redaction & `0600`)** | `0700` `auth/` + `0600` atomic `auth/openrouter.json`; `SecretString` in memory; write-only `ApiKeyPatch`; `PROXY_PLACEHOLDER_API_KEY` quarantined; `ForwardRequest::api_key_override` ignored; `#[serde(deny_unknown_fields)]` on `/_api/*` patches; `POST /_api/get_openrouter_{models,key}` gated by `X-Sidecar-Token` (`401`) + `application/json` (`415`); `0600` `openrouter-quota.db`; `hyper`/`reqwest` capped at `INFO`; sanitized upstream errors strip raw `message`/`metadata`. |
| **S3 (SSRF & upstream auth)** | `Authorization: Bearer` header only (never `?key=`); `validate_upstream_url` enforces `https://` remotely (`http://` strictly for `127.0.0.1`/`localhost`); `Policy::none()` redirects; read-only retries on `/models`, `/endpoints/zdr` & `/key`, single pre-commit connect retry on `/chat/completions`. |
| **S4 (Canonical Gemini dialect & zero compression)** | Shared zero-compression `reqwest` client; `GeminiAdapter<AiStudioDialect>` uses deterministic canonical normalization and a zero-copy non-signature SSE fast-path; `ChatCompletionAdapter` translates SSE token-by-token without full-response buffering. |
| **S5 (Pure DOM & strict CSP)** | OpenRouter Settings UI (`ui/src/openrouter_{limits,settings}.ts`) uses pure DOM APIs (`createElement`, `textContent`, `replaceChildren`), same-origin `/_api/get_openrouter_{models,key}` allowlisted only in `ui/src/transport.ts`, and keeps `ui/dist/index.html` under the single-file budget. |
| **S6 (XDG + Windows & fail-closed I/O)** | `auth/openrouter.json` derives from resolved `config.json` parent; `openrouter-quota.db` lives under resolved `usage_dir` and stays dormant when unconfigured (`open_ro_if_exists()`); `fs_safe` rejects symlinks, FIFOs, `..`, NUL, and oversized files. |
| **S7 (Minimal HTTP & body limits)** | Reuses `GET`/`POST` routes, `64 MiB` inbound cap, `nosniff`, `no-store`; outbound metadata & error bodies use strict streaming byte caps (`16 MiB` `/models` and `/endpoints/zdr`, `128 KiB` `/key`, `64 KiB` errors). |
| **S8 (Packaging & zero-prereq)** | Pure Rust (`#![forbid(unsafe_code)]`) with zero new runtime dependencies; `companion-providers` and `companion-proxy` stay SQLite-free. |
