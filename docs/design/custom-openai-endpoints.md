---
status: canonical
last_verified: 2027-01-02
---

# Generic OpenAI-Compatible Custom Endpoints (`custom_endpoints`)

> **Status:** Canonical (Phase 1 — OpenAI Chat Completions `/chat/completions` & `/models`, GitHub #415 / #362)
> **Scope:** Generic OpenAI-compatible custom endpoint engine (`ChatCompletionAdapter` + `ChatCompletionCapabilities`), declarative built-in presets (`BUILTIN_CUSTOM_ENDPOINT_PRESETS`, starting with `deepseek`), secret-isolated `config.json` + `0600` `auth/custom-<endpoint_id>.json` storage, smart base URL normalization, tolerant `/models` discovery with non-blocking manual model fallback, bijective `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` routing slugs, `"custom:<endpoint_id>"` `usage.db` attribution, disjoint `M1200..=M1299` picker slots, Sidecar `/_api/*` handlers, CLI (`models --json`, `doctor`, `agyc`), and modular Aux Panel UI.
> **Explicitly Out of Scope (Phase 2):** Custom Anthropic Messages endpoints (`protocol: "anthropic_messages"`, §8).

---

## 1. Architecture & Two-Layer Design

`agy-companion` avoids per-vendor code forks by separating **generic OpenAI-compatible protocol capabilities** from a **declarative preset registry**:

1. **Engine layer (`ChatCompletionAdapter` + `ChatCompletionCapabilities`):** One shared adapter (`crates/companion-providers/src/chat_completions/`) and one `CustomOpenAiProvider` / `CustomOpenAiDialect` (`crates/companion-providers/src/custom_openai/`) parameterize every behavioral difference—reasoning echo fields, reasoning request format, max-tokens field name, stream usage options, and stringified tool-argument repair—through `ChatCompletionCapabilities`.
2. **Preset layer (`BUILTIN_CUSTOM_ENDPOINT_PRESETS`):** Pure metadata (`CustomEndpointPresetInfo`) registering curated endpoint defaults (base URL, API-key portal URL, and default `ChatCompletionCapabilities`). Adding a new preset requires one static entry rather than a new provider crate or adapter.

```mermaid
flowchart LR
    AGY["Antigravity App / CLI<br/>POST /v1beta/models/custom--&lt;id&gt;--&lt;escaped&gt;[~e&lt;effort&gt;]:streamGenerateContent"] --> Route["companion-proxy/src/routes/gemini.rs<br/>parse_routing_slug() -&gt; ProviderId::CustomOpenAi"]
    Route --> Reg["ActiveProvider::custom_providers[endpoint_id]<br/>(503 disabled / 400 unknown)"]
    Reg --> Adapter["ChatCompletionAdapter&lt;CustomOpenAiDialect&gt;<br/>ChatCompletionCapabilities + 0600 Bearer / Keyless loopback"]
    Adapter --> Up["Upstream Endpoint<br/>{normalized_base_url}/chat/completions"]
    Adapter -.->|"Gemini usageMetadata<br/>(provider = custom:&lt;endpoint_id&gt;)"| Tee["UsageTeeStream -&gt; usage.db (v4)"]
    Cfg["config.json (custom_endpoints[])<br/>+ 0600 auth/custom-<endpoint_id>.json"] --> Hot["HotReloadProvider<br/>live client &amp; key reload"]
    Cfg --> Cat["CloudCode catalog.rs<br/>M1200..=M1299 · &lt;label&gt; (&lt;Provider Name&gt;)"]
```

---

## 2. Charter & Security Invariants

Every layer upholds [`docs/CHARTER.md`](../CHARTER.md) (`C1`–`C5`) and [`AGENTS.md`](../../AGENTS.md) (`S1`–`S9`):

| Rule | Enforcement for Custom Endpoints |
| --- | --- |
| **`C1` / `S9` Zero content retention** | Never store, trace, cache, or log prompts, completions, `reasoning_content`, tool payloads, or raw upstream error bodies containing model output. Discovered `/models` metadata holds only fixed structural fields (`id`, optional `display_name`, `context_window`, `max_output_tokens`, `supports_images`, `effort_levels`, `default_effort`) — never descriptions, prompts, arbitrary JSON blobs, or extra object fields. Non-2xx discovery/test responses sanitize to HTTP status codes and fixed/categorized diagnostics only. |
| **`C2` / `S1` Loopback-only proxy** | Proxy and Sidecar UI bind strictly to `127.0.0.1` / `localhost`. |
| **`C3` / `S2` Secret isolation & redaction** | Optional per-endpoint API keys reside exclusively in `<config_dir>/auth/custom-<endpoint_id>.json` (`0700` `auth/`, `0600` atomic regular file via `fs_safe`), never in `config.json`, `SettingsSnapshot`, logs, or errors. `RedactedCustomEndpointConfig` exposes only `api_key_configured: bool` and `api_key_hint: Option<String>`. UI draft keys are cleared from memory immediately on Save, Cancel, or Remove. |
| **`C4` / `S3` Upstream auth & SSRF bounds** | Send `Authorization: Bearer <key>` header only (omitted on keyless endpoints; never `?key=`). Remote endpoints MUST use `https://`; `http://` is allowed ONLY for literal loopback hosts `127.0.0.1` and `localhost` (`[::1]` rejected per `validate_upstream_url`). Reject userinfo, query strings, fragments, `\`, `..`, non-tuple origins, and HTTP redirects (`Policy::none()`). Loopback clients set `.no_proxy()`. Retry only read-only `GET /models` or test probes on pre-commit connect errors; never retry `POST /chat/completions` mid-stream. |
| **`S4` Zero-compression `reqwest`** | Keep workspace `reqwest` pinned without `gzip`/`brotli`/`deflate`/`zstd`, using `WakeDetector` pool rotation and zero-copy SSE pass-through. |
| **`S5` UI zero-`innerHTML` & CSP** | Safe DOM APIs only (`createElement`, `textContent`, `replaceChildren`); `fetch(` restricted to `ui/src/transport.ts` against `/_api/*`; `ui/dist/index.html < 512,000` B; production TS files `< 1,100` LOC. |
| **`C5` / `S6` / `S7` Fail-closed I/O & bounded HTTP** | Read/write `config.json` and `auth/custom-<endpoint_id>.json` through `fs_safe` (rejecting symlinks, FIFOs, `..`, NUL, and oversized files). Sidecar `/_api/*` requires `X-Sidecar-Token` (`401`), `application/json` (`415`), `64 KiB` body cap, and `#[serde(deny_unknown_fields)]` on write DTOs. |

---

## 3. Capabilities & Built-In Presets (`companion-core`)

### 3.1 `ChatCompletionCapabilities`

`crates/companion-core/src/custom_endpoints/mod.rs` defines the typed, `Copy` capability profile consumed by `ChatCompletionDialect`:

| Field | Type | Default (`Custom`) | Purpose |
| --- | --- | --- | --- |
| `reasoning_text_echo_field` | `Option<CustomReasoningEchoField>` | `None` | When `Some(ReasoningContent)` (`"reasoning_content"`) or `Some(Reasoning)` (`"reasoning"`), echoes non-signature Gemini `thought: true` text back onto outbound assistant messages alongside `tool_calls`. Enum-typed to prevent arbitrary JSON key injection. |
| `reasoning_request_format` | `CustomReasoningRequestFormat` | `OpenAiEffort` | `None`, `OpenAiEffort` (`reasoning_effort`), or `OpenRouterObject` (`reasoning: { effort / max_tokens }`). |
| `max_tokens_field` | `CustomMaxTokensField` | `MaxTokens` | Emits `"max_tokens"` vs `"max_completion_tokens"`. |
| `send_stream_options_include_usage` | `bool` | `true` | Sends `stream_options: { "include_usage": true }` on streaming requests. |
| `repair_stringified_tool_args` | `bool` | `true` | Applies schema-guided `tool_args::ToolSchemas` unwrapping when models stringify nested JSON tool arguments. |

Effective capability resolution follows: explicit `endpoint.capabilities` override → matched preset `default_capabilities` → generic `Custom` defaults.

### 3.2 `BUILTIN_CUSTOM_ENDPOINT_PRESETS` & DeepSeek Reasoner Tool Calls

`BUILTIN_CUSTOM_ENDPOINT_PRESETS` exposes pure static `CustomEndpointPresetInfo` metadata (`id`, `name`, `default_base_url`, `key_portal_url`, `key_portal_display`, `default_capabilities`):

- **`deepseek` (`DeepSeek`):**
  - `default_base_url`: `"https://api.deepseek.com/v1"`
  - `key_portal_url`: `Some("https://platform.deepseek.com/api_keys")`
  - `default_capabilities`:
    - `reasoning_text_echo_field: Some(CustomReasoningEchoField::ReasoningContent)`
    - `reasoning_request_format: CustomReasoningRequestFormat::OpenAiEffort`
    - `max_tokens_field: CustomMaxTokensField::MaxTokens`
    - `send_stream_options_include_usage: true`
    - `repair_stringified_tool_args: true`
  - **Multi-turn tool-call invariant:** DeepSeek Reasoner requires assistant tool-call turns in conversation history to include `reasoning_content` alongside `tool_calls` (while omitting `reasoning_effort` when thinking is disabled). Setting `reasoning_text_echo_field: Some(ReasoningContent)` activates `ChatCompletionAdapter`'s existing assistant thought-echo path (`thought: true` → `reasoning_content`) and `reasoning_content` inbound SSE/unary parsing (`delta.reasoning_content` / `message.reasoning_content` → `{ "text": ..., "thought": true }`). Generic `Custom` defaults `reasoning_text_echo_field` to `None` so strict OpenAI/vLLM gateways never receive unexpected assistant fields unless opted in.

---

## 4. Config, Credentials & Redaction

### 4.1 `custom_endpoints[]` in `config.json`

`ProvidersConfig` adds `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub custom_endpoints: Vec<CustomEndpointConfig>` (and matching `ProvidersConfigPatch::custom_endpoints`), keeping unconfigured `config.json` and `SettingsSnapshot` JSON byte-identical to legacy installs.

| Field / Bound | Contract |
| --- | --- |
| Endpoint count | `0..=16` (`MAX_CUSTOM_ENDPOINTS`) |
| `id` | `1..=32` chars (`[a-z0-9-]`), starts/ends `[a-z0-9]`, unique across `custom_endpoints[]`, **no `"--"`**, `"~"`, `"_"`, `".."`, `/`, `\`, whitespace, or uppercase ASCII (`validate_custom_endpoint_id`). Derived deterministically from `name` via `derive_custom_endpoint_id` (lowercase ASCII slug, punctuation/spaces collapsed to single `-`, trimmed, **no `-2`/`-3` auto-dedup suffix**; names with no ASCII alphanumeric characters are rejected). Guaranteeing zero `"--"` and `"~"` makes `custom--<id>--<escaped>` strictly unambiguous with `split_once("--")`. |
| `name` | Non-empty trimmed display name (`<= 64` chars, no control chars), unique case-insensitively across `custom_endpoints[]`, and cannot match reserved built-in provider names (`AI Studio`, `Codex`, `Ollama`, `Ollama Local`, `OpenRouter`, `OpenCode Go`, checked case-insensitively with collapsed whitespace) so Antigravity Model Picker `(<Name>)` suffixes never collide. When adding a preset endpoint with a blank `name`, UI falls back to `preset.name` before URL `hostname`. **Locked after creation** (Edit mode cannot change `name` or `id`, keeping `auth/custom-<endpoint_id>.json` keys and historical `usage.db` `custom:<id>` rows intact). |
| `base_url` | Validated by `validate_upstream_url` (`https://` remote or `http://` literal `127.0.0.1`/`localhost` only). |
| `enabled` | `bool` (default `true`). Disabled endpoints stay configured and editable but are omitted from the CloudCode picker and return HTTP `503` if addressed directly. |
| `preset` | `Option<String>`. Unknown preset IDs on disk do **not** fail `Config::validate()` (falling back to generic `Custom` defaults for downgrade resilience), while Sidecar write DTOs validate presets strictly against `BUILTIN_CUSTOM_ENDPOINT_PRESETS`. |
| `enabled_models` | Unique list (`<= 128` models); each ID passes `validate_custom_model_id` (printable non-whitespace ASCII `0x21..=0x7E`, no `..`, `\`, `?`, `#`, `%`, `;`, max `128` chars) and fits `MAX_ROUTING_SLUG_LEN` (`256`). |
| `manual_models` | `Vec<CustomManualModelConfig { id, display_name }>` (`<= 128` unique IDs, sanitized `display_name`). |
| `model_metadata` | `BTreeMap<String, CustomModelMetadata>` (optional, omitted when empty) storing discovered `display_name` (verbatim), `context_window`, `max_output_tokens`, `supports_images`, `effort_levels`, and `default_effort`. |
| `session_id_header` | Lowercase ASCII HTTP header name carrying the per-conversation session ID for gateway cache stickiness. Defaults to `"x-session-id"` (omitted when default); `""` disables it explicitly; forbidden security/hop-by-hop headers are rejected. |
| `timeout_secs` | `u64` in `1..=3600` (default `600`). |
| `capabilities` | `Option<ChatCompletionCapabilities>` (optional per-endpoint override). |

### 4.2 Credential Isolation (`0600` `auth/custom-<endpoint_id>.json`)

- Stored at `<config_dir>/auth/custom-<endpoint_id>.json` (`0700` `auth/`, `0600` atomic regular file) with `{ "schema_version": 1, "keys": { "<endpoint_id>": "<secret>" } }`.
- Public domain type `CustomEndpointsCredentials` stores `BTreeMap<String, SecretString>` with redacted `Debug`.
- `AuthStore` adds `load_custom_endpoints_credentials`, `save_custom_endpoints_credentials`, and `clear_custom_endpoints_credentials` (with default trait methods so existing test doubles stay unaffected), plus serialized `set_custom_endpoint_api_key` / `remove_custom_endpoint_api_key` helpers (auto-removing `auth/custom-<endpoint_id>.json` when the map becomes empty).
- **Keyless loopback support:** Endpoints without an entry in `custom-<endpoint_id>.json` (e.g., local vLLM, LM Studio, llama.cpp, LiteLLM) omit the `Authorization` header and use `.no_proxy()` on loopback.
- **Atomic rollback & safe delete ordering:**
  - `save_custom_endpoint` runs under `CompanionUiServer::config_write_lock`, snapshots the prior `Option<SecretString>`, updates `auth/custom-<endpoint_id>.json` first, and writes `config.json`—restoring the exact prior secret state (re-writing prior key or removing if absent) if `config.json` fails.
  - `delete_custom_endpoint` removes the entry from `config.json` first, then removes its key from `auth/custom-<endpoint_id>.json`.
- **Redaction:** `RedactedCustomEndpointConfig` exposes only `api_key_configured: bool` and `api_key_hint: Option<String>` via `Config::redacted_with_all_auth_and_custom(...)`.

---

## 5. Smart Base URL Normalization & `/models` Discovery

### 5.1 `normalize_custom_openai_base_url`

Many OpenAI-compatible gateways serve under non-`/v1` base paths. `crates/companion-providers/src/custom_openai/url.rs` preserves explicit versioned/custom prefixes while normalizing bare origins:

1. Validate scheme/host/origin via `validate_upstream_url`.
2. Trim trailing `/`, strip at most one terminal `/chat/completions` or `/models` suffix (when users paste a full endpoint URL), and re-trim trailing `/`.
3. **Path rule:**
   - Empty path `""` → `/v1`.
   - Non-empty path → **preserve verbatim**.
4. Re-parse `format!("{origin}{base_path}")` and verify post-parse origin/path invariants (`S3`). Append `/chat/completions` for inference and `/models` for discovery.

| User Input | Normalized Base URL | Completions URL |
| --- | --- | --- |
| `https://api.deepseek.com` | `https://api.deepseek.com/v1` | `https://api.deepseek.com/v1/chat/completions` |
| `https://api.deepseek.com/v1/chat/completions` | `https://api.deepseek.com/v1` | `https://api.deepseek.com/v1/chat/completions` |
| `https://ark.cn-beijing.volces.com/api/v3` | `https://ark.cn-beijing.volces.com/api/v3` | `https://ark.cn-beijing.volces.com/api/v3/chat/completions` |
| `https://open.bigmodel.cn/api/paas/v4` | `https://open.bigmodel.cn/api/paas/v4` | `https://open.bigmodel.cn/api/paas/v4/chat/completions` |
| `https://openrouter.ai/api/v1` | `https://openrouter.ai/api/v1` | `https://openrouter.ai/api/v1/chat/completions` |
| `https://generativelanguage.googleapis.com/v1beta/openai` | `https://generativelanguage.googleapis.com/v1beta/openai` | `https://generativelanguage.googleapis.com/v1beta/openai/chat/completions` |
| `http://127.0.0.1:4000` | `http://127.0.0.1:4000/v1` | `http://127.0.0.1:4000/v1/chat/completions` |

### 5.2 `/models` Discovery, Filtering & Manual Fallback

- `GET {normalized_base_url}/models` (`<= 15s` timeout, `<= 2 MiB` bounded body, optional Bearer token, single pre-commit connect retry):
  - **`200 OK`:** Tolerant, declarative parser (`crates/companion-providers/src/custom_openai/discovery_schema.rs`) accepting `{ "data": [...] }`, `{ "models": [...] }`, or top-level `[...]` of objects or strings. Filters obvious non-chat models via case-insensitive ID heuristics (`embedding`/`embed`, `whisper`, `tts`, `dall-e`, `moderation`, `rerank`, `text-similarity`, `babbage-002`, `davinci-002`), validates each ID with `validate_custom_model_id` and slug budget, deduplicates, and caps at `512` results.
  - **`401` / `403`:** Fails with sanitized authentication error (`"Authentication failed (HTTP 401/403) — check API key"`).
  - **`404` / `405` / `501` or unrecognized `200` schema:** Returns `Ok(CustomModelsDiscoveryOutcome { supported: false, models: vec![], message: Some(...), ... })` so UI/users fall back seamlessly to `manual_models` without blocking endpoint creation.
- **Test Connection (`test_custom_endpoint_connection`):** Probes `GET /models`. If `404`/`405`/`501` and a `probe_model` is provided, runs a minimal non-stream `max_tokens: 1` probe; otherwise reports HTTP reachability with `discovery_supported: false` and a non-blocking manual-entry hint.

#### Envelope & Item Parsing Rules

- **Top-level envelope precedence:** `1.` `[...]` (bare JSON array) → `2.` `data: [...]` → `3.` `models: [...]`. A non-array `data` value (e.g., `data: null`) falls through to `models`; a valid empty array (`data: []`) stops and returns an empty catalog (`supported: true`, `models: []`). Any other JSON shape returns `None` (`supported: false`, manual fallback).
- **Item types:** Bare JSON `string` (trimmed model ID only; all metadata defaults to absent) or JSON `object`. Other JSON element types are skipped.
- **Per-candidate validation:** Every field evaluates validity *inside* each candidate slot rather than stopping on mere key presence. `null`, wrong JSON types, `0`/negative/out-of-range numbers, whitespace-only strings, and empty or unparseable arrays all fall through cleanly to the next candidate.

#### Metadata Field Precedence & Edge-Case Semantics

| Field | Precedence (`1st → ... → fallback`) | Value Filter & Normalization | Empty / Unparseable Fallthrough |
| --- | --- | --- | --- |
| `id` | `id` → `name` | Trimmed non-empty string; skip item if missing/empty | First valid non-empty string |
| `display_name` | `display_name` → `displayName` → `name` | First candidate yielding `Some(sanitized)` via `sanitize_model_display_name`, then `.filter(\|n\| n != &clean_id)` | `null`, non-string, or blank string falls through |
| `context_window` | `context_window` → `context_length` → `max_context_length` → `max_model_len` → `limit.context` | `u64` in `1..=100_000_000` | `null`, non-integer, `0`, negative, or out-of-range falls through |
| `max_output_tokens` | `max_output_tokens` → `max_completion_tokens` → `top_provider.max_completion_tokens` → `limit.output` | `u64` in `1..=100_000_000` | `null`, non-integer, `0`, negative, or out-of-range falls through |
| `supports_images` | `input_modalities` → `architecture.input_modalities` → `modalities.input` | Ignore non-strings and whitespace-only strings (`""`, `"  "`). If `>= 1` non-empty trimmed string exists, returns `Some(true)` if any matches `"image"` or `"image/<non-empty>"` case-insensitively (UTF-8 safe prefix check aligned with `crates/companion-core/src/opencode_go/mod.rs:365`, rejecting bare `"image/"`); otherwise `Some(false)` | `[]`, non-array, or array with zero non-empty strings falls through; `>= 1` non-empty string is authoritative (e.g., `["text"]` stops with `Some(false)`); all miss → `None` |
| `effort_levels` | `effort.supported_levels` (`string[]`) → `supported_reasoning_efforts` (`string[]`) → `reasoning_levels` (`string[]`) → `supported_reasoning_levels` (`{ "effort": string }[]` or bare `string[]`, mixed allowed) | Trim + `RoutingEffort::parse_ci` (`off\|on\|minimal\|low\|medium\|high\|xhigh\|max`), deduplicated preserving first-seen order; extra object fields ignored (`C1`/`S9`) | `[]`, non-array, or array with zero valid `RoutingEffort` entries falls through; mixed valid/invalid arrays keep valid entries and stop; all miss → `[]` |
| `default_effort` | `effort.default_level` → `default_reasoning_effort` → `default_reasoning_level` | Trim + `RoutingEffort::parse_ci`; must satisfy `!effort_levels.is_empty() && effort_levels.contains(&d)` | When `effort_levels` is empty, resolves immediately to `None`; otherwise missing, unparseable, or not in resolved `effort_levels` falls through; all miss → `None` |

#### Provider / Gateway Schema Matrix

| Provider / Gateway | Envelope | Context / Max Out | Modalities | Effort / Reasoning |
| --- | --- | --- | --- | --- |
| OpenAI official (`/v1/models`) | `data[]` | Not advertised in standard `/v1/models` (manual/override) | Not advertised | Not advertised |
| OpenRouter | `data[]` | `context_length`, `top_provider.max_completion_tokens` | `architecture.input_modalities` | `supported_reasoning_efforts` (where exposed) |
| models.dev / OpenCode / AI SDK | `models[]` or `data[]` | `limit.context`, `limit.output` | `modalities.input` (`"image"`, `"image/png"`) | `effort.supported_levels`, `effort.default_level` |
| Magpie / Codex-style gateways (#445) | `data[]` | `context_window`, `max_output_tokens` | `modalities.input` | `reasoning_levels` (`string[]`), `supported_reasoning_levels` (`{ "effort": string }[]`), `default_reasoning_effort` / `default_reasoning_level` |
| vLLM / llama.cpp / LM Studio / LiteLLM / DeepSeek | `data[]` (or bare `[]`) | `max_model_len` (vLLM), `max_context_length` (llama.cpp / others), `max_completion_tokens` (LiteLLM) | `input_modalities` (when exposed) | `supported_reasoning_efforts` / `effort.*` (when exposed) |

#### Extensibility Guide (Adding a Schema Dialect or Field Alias)

1. **Register declaratively:** Add one ordered entry to the relevant extractor table in `crates/companion-providers/src/custom_openai/discovery_schema.rs` (avoid ad-hoc nested `.or_else()` chains inside `discovery.rs`).
2. **Choose a precedence slot:** Preserve existing tier ordering so existing gateways never silently change resolution. Append new gateway-specific aliases at the **lowest** priority unless superseding a canonical upstream contract (and document the rationale in this table).
3. **Add owning unit tests:** Cover the new alias in `crates/companion-providers/src/custom_openai/tests.rs` with: (a) a sanitized representative payload, (b) precedence verification against adjacent tiers, (c) empty/null/unparseable fallthrough, (d) mixed valid/invalid arrays (where applicable), and (e) deduplication / case-insensitive matching.
4. **Preserve `C1`/`S9`:** Extract only fixed structural metadata fields listed above. Never retain model descriptions, system prompts, arbitrary extra object fields, raw JSON blobs, or upstream HTTP error bodies.

---

## 6. Routing, Usage Attribution, Picker Slots & Surfaces

### 6.1 Canonical Routing Slug & `usage.db` Attribution

- **`ProviderId::CustomOpenAi`** (`wire_prefix = "custom"`, `db_provider = "custom"`):
  - **`CanonicalModelRef.endpoint_id: Option<String>`** carries the endpoint ID (`CanonicalModelRef::custom(endpoint_id, upstream_model)`).
  - **Wire slug grammar:** `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` (`~` → `~0`, `/` → `~s`, `:` → `~c`; examples: `custom--deepseek--deepseek-reasoner`, `custom--my-vllm--meta-llama~sLlama-3.3-70B~ehigh`).
  - **Bijectivity:** Because `validate_custom_endpoint_id` forbids `--` and `~`, `split_once("--")` cleanly separates `<endpoint_id>` from `<escaped_upstream>[~e<effort>]` even when upstream model IDs contain `--` or `~` (e.g., `custom--gw--my--model--v2`).
- **`usage.db` (`v4`) attribution:**
  - `CanonicalModelRef::db_provider_key()` and `UsageOrigin::CustomOpenAiProxy(Arc<str>)` record **`provider = "custom:<endpoint_id>"`** and clean bare `model = <upstream_model>` in `usage_events` (zero schema migration needed).
  - `canonicalize_usage_model_for_provider`, `query_usage_summary_inner`, `query_by_model`, and `normalize_historical_rows_on_connection` recognize `provider == "custom" || provider.starts_with("custom:")` to unwrap `custom--<id>--<escaped>[~e<effort>]` slugs while keeping raw custom upstream model IDs intact (never rewritten by Antigravity-specific normalization).
  - `TelemetryProvider::CustomOpenAi` aggregates custom traffic under `"custom"` in live `activity` / `stats`.

### 6.2 Disjoint Slot Band (`M1200..=M1299`) & Picker Naming

- **Slots (`crates/companion-proxy/src/cloudcode/slots.rs`):** Reserves **`MODEL_PLACEHOLDER_M1200..=M1299`** (`CUSTOM_OPENAI_ENUM_START = 1200`, `CUSTOM_OPENAI_ENUM_END = 1299`, `100` slots) using deterministic FNV-1a + linear probing keyed on `"custom--<endpoint_id>--<model_id>"`. Existing bands (`M334..=M1199`) remain untouched.
- **CloudCode injection (`catalog.rs`, `icons.rs`):**
  - Emits enabled models under `companion/custom--<endpoint_id>--<escaped_upstream>` with `modelUrl: gemini-api://custom--<endpoint_id>--<escaped_upstream>`, `maxTokens: 128_000`, `maxOutputTokens: 32_768` (plus compaction override), capability-driven thinking flags, and neutral `ModelIconFamily::Custom` fallback for unrecognized vendor prefixes.
  - **Picker vs Companion UI naming:**
    - Antigravity picker `displayName` and `GET /v1beta/models` use **`<label> (<Provider Name>)`** (e.g., `deepseek-reasoner (DeepSeek)` or `DeepSeek R1 (My Gateway)`).
    - Companion UI (`ui/src/pricing.ts`) strips the endpoint ` (<endpointName>)` suffix via `formatModelLabel` and renders clean model names alongside a provider badge resolving `"custom:<endpoint_id>"` to `endpoint.name`.

### 6.3 Sidecar API, CLI & Aux Panel UI

- **Sidecar `/_api/*`:** `save_custom_endpoint`, `delete_custom_endpoint`, `discover_custom_models`, and `test_custom_endpoint` (each protected by `X-Sidecar-Token`, `application/json`, `64 KiB` cap, `#[serde(deny_unknown_fields)]`, `config_write_lock`, and `try_force_refresh_ls_catalog`). `SettingsSnapshot` includes `custom_endpoint_presets`, `providers.custom_endpoints`, and optional `deepseek_balance` (SWR-cached `GET https://<host>/user/balance`, strictly gated to the single promoted official `deepseek.com` / `*.deepseek.com` endpoint when enabled with a stored key; clears immediately on delete, disable, key clear, or host change off `deepseek.com`; force-refreshed on `save_custom_endpoint` / `test_custom_endpoint`).
- **CLI:**
  - `agy-companion models --json` emits `custom--<id>--<escaped>` entries with `<display_name_or_id> (<endpoint.name>)` labels.
  - `agy-companion doctor` validates `auth/custom-<endpoint_id>.json` (`0600`, non-symlink, valid JSON), warns if an enabled remote `https://` endpoint lacks a key while passing keyless loopback endpoints, and counts enabled custom endpoints in `any_provider_configured`.
  - `agy-companion launch` / `agyc` treats enabled custom endpoints as configured providers (suppressing `DAY_ZERO_NO_PROVIDERS_HINT`).
  - `agy-companion uninstall --purge` removes `auth/custom-<endpoint_id>.json` with `auth/`.
- **Aux Panel UI (`ui/src/custom_endpoints*.ts`):** Keeps `ui/src/app.ts` under the `1,100` LOC ceiling while delivering 4 modular states in Settings:
  1. **Add / Edit Endpoint Form:** Quick presets (`Custom`, `DeepSeek`), Display Name with deterministic auto-derived Endpoint ID (read-only routing badge, locked on Edit), Base URL with path-preservation hint, optional/replaceable API key + portal link, `Test Connection`, `Save & Fetch Models`, `Cancel`.
  2. **Configured Endpoint Cards:** Multi-endpoint cards with URL badge, enable switch, model count/status, `Refresh /models`, `Test`, `Edit`, `Remove`, and model checklist.
  3. **Large Catalog Search:** Live `Filter models...` filter preserving hidden selections.
  4. **No-`/models` Manual Fallback:** Non-blocking banner + Manual Model ID & optional Display Name entry + subtle Advanced Capabilities toggle.

---

## 7. Verification Strategy

| Layer | Key Coverage |
| --- | --- |
| `companion-core` | Bijective `custom--<id>--<escaped>[~e<effort>]` round-trips (including `--`, `/`, `:`, `~`, `~e<effort>`), `validate_custom_endpoint_id` rejection, `Config::validate` (remote `http://` rejection, unknown disk preset resilience), `0600` `auth/custom-<endpoint_id>.json`, redaction, `custom:<id>` usage normalization. |
| `companion-providers` | `normalize_custom_openai_base_url` (`/v1`, `/v3`, `/v4`, `/api/v1`, `/v1beta/openai`, loopback `.no_proxy()`), `ChatCompletionCapabilities` wiring, DeepSeek Reasoner multi-turn `reasoning_content` + `tool_calls` round-trip, tolerant `/models` parsing + non-chat filtering + `404`/`405` manual fallback + sanitized non-2xx errors. |
| `companion-proxy` | Disjoint `M1200..=M1299` slot allocation, `<label> (<Provider Name>)` picker metadata, neutral fallback icon, `routes/gemini.rs` dispatch (`503` disabled / `400` unknown), `HotReloadProvider` on `auth/custom-<endpoint_id>.json`, `UsageOrigin::CustomOpenAiProxy` `"custom:<id>"` recording. |
| `companion-ui` & `companion-cli` | Atomic rollback on config failure, config-before-auth delete ordering, `conversation_id` + `ls_catalog_refreshed`, `models --json`, `doctor`, `launch`, `uninstall --purge`. |
| `ui/tests` & `e2e/` | All 4 UI states, C3 draft key clearing, `unwrapRoutingSlug` / `formatModelLabel` / `formatProviderBadge`, `< 512,000` B bundle, and opaque-box `e2e/test_cuj_custom_endpoints.py`. |

---

## 8. Phase 2 (Future Extension — Out of Scope for Phase 1)

Phase 1 implements OpenAI-compatible Chat Completions endpoints (`protocol` implicitly `"openai_chat_completions"`). **Phase 2** will address GitHub #362's *Custom Anthropic Format API* request by adding an explicit protocol selector (`protocol: "openai_chat_completions" | "anthropic_messages"`, defaulting to `"openai_chat_completions"` for full backward compatibility):

- **`anthropic_messages` mode:** Reuses the existing SQLite-free `AnthropicMessagesAdapter` (`crates/companion-providers/src/anthropic_messages/`), authenticating with `x-api-key` + `anthropic-version: 2023-06-01` headers (per `S3`) against `{normalized_base_url}/v1/messages` (preserving custom path prefixes under the same `normalize_custom_openai_base_url` rules).
- **Routing & config continuity:** Continues using `custom_endpoints[]`, `0600` `auth/custom-<endpoint_id>.json`, `"custom:<endpoint_id>"` `usage.db` attribution (including `cache_write_tokens` via `ExtraUsageSlot`), `M1200..=M1299` slots, and `custom--<endpoint_id>--<escaped_upstream>` routing slugs with zero breaking changes to Phase 1 configs.
