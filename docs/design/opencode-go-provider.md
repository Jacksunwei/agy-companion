---
status: canonical
last_verified: 2026-12-15
---

# OpenCode Go Provider Design

> **Status:** Canonical (`v0.4.x`)
> **Scope:** `OpenCodeGoProvider` for the [OpenCode Go](https://opencode.ai/docs/go/) subscription:
> - `auth/opencode-go.json` API-key storage;
> - a live model catalog from the public `GET /v1/models`, with a built-in fallback;
> - chat-completions models through `ChatCompletionAdapter<OpenCodeGoDialect>`, Responses-only models through `ResponsesAdapter<OpenCodeGoResponsesDialect>`, and Anthropic Messages models through `AnthropicMessagesAdapter<OpenCodeGoMessagesDialect>`;
> - schema-guided repair of stringified tool-call arguments;
> - picker effort variants;
> - a disjoint `M800..=M899` picker slot band;
> - the Settings card with `GET /v1/usage` limit tiles.
>
> **Non-Goals:**
> - models served only through native Gemini (`generate-content` / `interactions`);
> - `decision` and embedding models.

---

## 1. Configuration & Credentials

| Item | Location | Contract |
| --- | --- | --- |
| API key | `auth/opencode-go.json` (`0600`, sibling of `config.json`) | `{ "schema_version": 1, "api_key": "…" }`. Same Bearer-key parse/validate rules as `auth/ollama.json` (shared helpers in `companion-core/src/auth`). `Debug` is redacted via `SecretString`. |
| Settings | `config.json` → `providers.opencode_go` | `base_url` (default `https://opencode.ai/inference/go`, validated by `validate_upstream_url`), `timeout_secs`, `enabled_models` (bare upstream IDs; default `kimi-k3.1-pro`, `deepseek-v4.1-flash`). |
| Hot reload | `HotReloadProvider` | The key is re-read per request (stamp-cached, read off the async runtime). Only `base_url` / `timeout_secs` changes rebuild the client. |

**Upstream endpoints**, all under `base_url`:

| Endpoint | Purpose | Auth |
| --- | --- | --- |
| `POST /openai/v1/chat/completions` | Inference for chat-completions models | Bearer key |
| `POST /openai/v1/responses` | Inference for Responses-only models (e.g. Muse Spark, Grok, GPT Luna, SubQ Savant) | Bearer key |
| `POST /anthropic/v1/messages` | Inference for Messages-only models (e.g. `claude-haiku-5-5`, Qwen4/Qwen3.8, `minimax-m3`) | `x-api-key` + `anthropic-version: 2023-06-01` |
| `GET /v1/usage` | 5-hour / weekly / monthly usage windows | Bearer key |
| `GET /v1/models` | Public model catalog | **No key sent** |

Every chat-completions and Responses request carries the Bearer key; every Messages request instead carries the same stored key as a sensitive `x-api-key` header plus `anthropic-version: 2023-06-01`. All inference requests also carry:
- `x-opencode-session`: the Antigravity conversation ID when it is header-safe, otherwise a random `agyc-<uuid>`;
- an `agy-companion/<version>` `User-Agent`.

The inbound Gemini key (`api_key_override`) is never forwarded.

## 2. Model Identifiers

| Layer | Form | Example |
| --- | --- | --- |
| `config.json` / upstream / `usage.db` | Bare ID `[a-z0-9][a-z0-9._-]*`, ≤ 96 chars, no `..` | `deepseek-v4.1-flash` |
| Canonical wire routing (`/v1beta/models/…`) & `modelUrl` | `ocgo--<escaped>[~e<effort>]` (`gemini-api://ocgo--<escaped>[~e<effort>]`) | `ocgo--deepseek-v4.1-flash~emax` |
| Picker entry (`groupedModels` / `models`) | `companion/ocgo-<id>[-<effort>]` (keys & `M800..=M899` slots unchanged); `modelUrl: gemini-api://ocgo--<escaped>[~e<effort>]` | `companion/ocgo-deepseek-v4.1-flash-max` |
| Legacy inbound / `GET /v1beta/models` | `ocgo-<id>[-<effort>]` (accepted indefinitely via `parse_legacy_slug()`; kept on `GET /v1beta/models` for compatibility) | `ocgo-deepseek-v4.1-flash` |
| Display | `<name> (OpenCode Go)` | `DeepSeek V4.1 Flash (OpenCode Go)` |

`routes/gemini.rs` parses inbound slugs once via `parse_routing_slug()` and dispatches `ProviderId::OpenCodeGo` via exhaustive `match` (handling both canonical `ocgo--<escaped>[~e<effort>]` slugs and legacy `ocgo-<id>[-<effort>]` fallback via `parse_legacy_slug()`). `OpenCodeGoDialect`, `OpenCodeGoResponsesDialect`, and `OpenCodeGoMessagesDialect` all decode `(upstream_model, Option<RoutingEffort>)` via `parse_routing_slug()`, while `UsageTeeStream`, `ProxyStats`, and `ls_collector` record bare `upstream_model` with `provider = "opencode-go"` (and read-side `usage.db` queries normalize historical `ocgo-*` rows transparently without migration). OpenCode Go's rolling `deepseek-v4.1-flash` already matches the repo-wide canonical `"deepseek-v4.1-flash"` `config.json` / picker ID shared with Ollama Cloud and OpenRouter (see [`.agents/rules/product-ux.md`](../../.agents/rules/product-ux.md) and [`openrouter-provider.md`](openrouter-provider.md)), while Companion UI renders clean suffix-free `"DeepSeek V4.1 Flash"` across Monitor, Usage, and Settings.

## 3. Model Catalog

`OpenCodeGoCatalog` (`companion-core/src/opencode_go/`) is the single source of truth for:
- which models exist;
- which endpoint each model uses;
- effort levels, limits and display names.

Lookups go through the process-wide catalog in effect:
- the **built-in list** (`CURATED_OPENCODE_GO_MODELS`) until a live catalog is installed;
- after that, the **live catalog**.

**Live catalog parsing** (`OpenCodeGoCatalog::from_models_json`):

| Upstream field | Rule |
| --- | --- |
| `type` | Only `chat` (embeddings and `decision` models are skipped). |
| `status` | `deprecated` / `retired` / `disabled` are skipped. |
| `api` | One of `chat-completions`, `responses`, or `messages` is required; when `recommended_api` names a branch that exists as an object it wins, otherwise the fallback order is `ChatCompletions → Responses → Messages`. No branch → the entry is skipped. Dual-API `minimax-m4` (`recommended_api: "chat-completions"`) therefore stays on Chat Completions. The selected branch is stored as `OpenCodeGoApi::{ChatCompletions, Responses, Messages}` on `OpenCodeGoModelInfo::api` (replacing the former `responses_api: bool`). |
| `api.chat-completions.compatibility.reasoning_field` | Mapped to `OpenCodeGoReasoningField`: `"reasoning_content"` → `ReasoningContent` (reasoning is streamed in, and echoed back on, `reasoning_content`), `"reasoning_details"` → `ReasoningDetails`; anything else or absent → `None`. For Responses and Messages API models the field is always forced to `None`. |
| `api.<active>.capabilities.*` | **Per-field fallback:** every capability field below is read as `active_api.pointer(ptr).or_else(|| entry.pointer(ptr))`, so a partial `active_api.capabilities` object never shadows root-level fields. |
| `api.<active>.capabilities.tools.choice` | Read strictly from the active branch (`responses`, `chat-completions`, or `messages`) into `tool_choices: Option<Vec<&'static str>>` against the known vocabulary `["auto", "none", "required", "tool"]`: absent or non-array → `None` (pass-through); explicit `[]` → `Some([])`; non-empty arrays are filtered and de-duplicated (order preserved), yielding `Some(deduped)` when at least one known token matches and `None` (fail-open pass-through) when none match. This read is intentionally branch-scoped (dual-no-leak): it is taken only from the active API branch, so dual-API models never leak tool choices across branches. |
| `capabilities.reasoning.supported` | Parsed into `reasoning_supported: bool`, which drives `thinking` / `supportsThinking` / `supportsThoughtCirculation` across `companion-ui`, `companion-providers`, and `companion-proxy`. Invariants: `reasoning_supported == false` forces `efforts` empty; non-empty `efforts` or a non-`None` `reasoning_field` forces `reasoning_supported == true`. |
| `capabilities.reasoning` | `effort` values are interned into `none / minimal / low / medium / high / xhigh / max`; unknown values are dropped. `default` (type `effort`) becomes the preferred picker default. |
| `capabilities.reasoning.toggle` / `budget` | `reasoning_toggle: bool` (default `false`); `reasoning_budget_supported: bool` (`/capabilities/reasoning/budget` is an object, default `false`); `reasoning_budget_max: Option<u64>` (`/capabilities/reasoning/budget/max` > 0, clamped `<= 131,072`, default `None`). Drive the Messages `ThinkingIntent` matrix (§5). |
| `capabilities.temperature` / `top_p` / `top_k` | `supports_temperature` / `supports_top_p` / `supports_top_k: bool` (each default `true`); suppress the corresponding sampling parameter on the Messages path when unsupported (and whenever thinking is active). |
| `capabilities.cache.explicit` / `cost.text.input.cache.write` | `supports_explicit_cache: bool` (`/capabilities/cache/explicit` is an object, a non-empty array, or `true`, **or** `/cost/text/input/cache/write` is a non-negative number or object — not `null`; default `false`) gates `cache_control` breakpoints (§4). `cache_write_per_m: Option<f64>` is a non-negative finite price read from `/cost/text/input/cache/write` or `/cost/text/input/cache/write/5m` (default `None`) and feeds Monitor/Usage cache-write pricing. |
| `limit` | `context` is clamped to ≤ 8 Mi tokens; `output` to ≤ 131,072. Missing values fall back to 200,000 / 32,768. |
| `modalities.input` | Any `image/*` entry means images are supported; an `application/pdf` entry sets `supports_pdf: bool` (default `false`), which admits PDF `document` blocks on the Messages path and the picker's `supportsPdf` flag. |
| `name` | Used only when it is ≤ 80 printable-ASCII characters (no control, bidi or zero-width characters). Built-in labels win for known IDs; otherwise the ID is title-cased. |

**Curated Messages models** (seed catalog, §3 `seed.rs`; all `max_output_tokens` clamped `<= 131,072` so seed and live never diverge): `claude-haiku-5-5` (Anthropic, `efforts [low, medium, high, xhigh, max]`, no temperature/top_p/top_k sampling, PDF, explicit cache, `tool_choices [auto, none, required, tool]`), `qwen4-max` (`efforts [low, high, xhigh]`, budget `131,072` after clamping, explicit cache, `tool_choices [auto, none, tool]`), `qwen3.8-max` (`efforts [low, medium, xhigh]`, budget, explicit cache), `qwen3.8-flash` (`efforts [low, medium, xhigh]`, budget-supported without a max, explicit cache), `qwen3.7-plus` (`efforts []`, budget capped by its `65,536` output limit, explicit cache), and `minimax-m3` (MiniMax, toggle-only thinking, no `top_k`, no explicit cache, `tool_choices [auto]`). Popularity ordering places `claude-haiku-5-5` and `qwen4-max` in the top group and the remaining four in the mid group.

**Publisher mapping** (`publisher_from_canonical_id`): canonical prefixes map to display publishers; `"zhipuai"` → `Some("Z.ai")`, `"alibaba"` → `Some("Alibaba")` (also seeded explicitly for all four Qwen models so the label never flickers on catalog refresh).

**Refresh** (`OpenCodeGoProvider::refresh_catalog_if_stale`):
- It is enabled only in the long-running proxy (`serve`) and the Sidecar UI process. Tests and one-shot commands keep the built-in list.
- **Bootstrap:** the first call for a `base_url` fetches inline, once. If that fetch fails, the built-in list is installed, so the proxy never routes by another host's catalog.
- **Background:** after that, a catalog older than 6 h (or 5 min after a failed fetch) is refreshed by a spawned task. The current catalog keeps serving in the meantime.
- At most one fetch runs at a time. The `in_flight` flag is cleared on drop.
- The decision logic is the pure function `catalog_refresh_decision`.
- Fetch limits: 10 s timeout, 4 MiB body cap, no redirects.
- When a live catalog is installed, enabled models it no longer lists are left out of the picker (`opencode_go_model_available`).

## 4. Request & Response Translation

Three paths, chosen per model by the catalog's `api` (`OpenCodeGoApi`):

```
chat-completions models:
  ForwardRequest → ChatCompletionAdapter<OpenCodeGoDialect> → POST /openai/v1/chat/completions
                 → ChatCompletionSseTranslator → Gemini SSE

Responses-only models:
  ForwardRequest → ResponsesAdapter<OpenCodeGoResponsesDialect> → POST /openai/v1/responses
                 → ResponsesSseTranslator / translate_responses_unary_json → Gemini SSE / JSON

Messages-only models:
  ForwardRequest → AnthropicMessagesAdapter<OpenCodeGoMessagesDialect> → POST /anthropic/v1/messages
                 → AnthropicSseTranslator / translate_messages_unary_response → Gemini SSE / JSON
                 → ForwardResponse.extra_usage (cache_write_tokens sideband) → UsageTeeStream → usage.db
```

- **Chat-completions** (`dialect.rs`): the shared `ChatCompletionAdapter` (see [`openrouter-provider.md`](openrouter-provider.md)) handles translation, streaming, termination, and limits. `OpenCodeGoDialect` adds only what differs through default-off dialect hooks (`resolve_model`, `bearer_token`, `request_headers` for `x-opencode-session`, `customize_request_from_gemini` for `reasoning_effort` and `tool_choice` capability clamping, `reasoning_text_echo_field` for `reasoning_content`, `thought_signature_prefix` / `supports_reasoning_details_roundtrip` for the `reasoning_details` round-trip, `sanitize_error_json`, and `completions_path = "/openai/v1/chat/completions"`).
- **Responses** (`dialect.rs`): `OpenCodeGoResponsesDialect` plugs into the shared `ResponsesAdapter` (`crates/companion-providers/src/responses/`) with `responses_path = "/openai/v1/responses"`, `SystemPromptMode::TopLevelInstructions`, `store: false`, `send_sampling_params = true`, `request_headers` (`x-opencode-session`), `customize_request_from_gemini` (per-model clamped `reasoning.effort` and `tool_choice` capability clamping), and `sanitize_error_json`. `ResponsesSseTranslator` handles both `response.reasoning_summary_text.delta` and `response.reasoning_text.delta`.
- **Messages** (`dialect.rs` + `anthropic_messages/`): `OpenCodeGoMessagesDialect` plugs into the shared, SQLite-free `AnthropicMessagesAdapter` (`crates/companion-providers/src/anthropic_messages/`) with `messages_path = "/anthropic/v1/messages"` (`OPENCODE_GO_MESSAGES_PATH`), `anthropic_version = "2023-06-01"`, `prepare_auth` (sensitive `x-api-key`), `request_headers` (`x-opencode-session`), model-scoped `thought_signature_prefix` (`"agyc:anthropic:v1:<upstream_model>:"`), `strict_thinking_tool_chain: is_claude`, and `sanitize_error_json`. The request pipeline is a deterministic 6-step translation: (1) `system` extraction + role/part handling (`inlineData` allowlisted to images, plus `application/pdf` documents only when `supports_pdf`; `video/*`, `fileData`, and malformed base64 fail closed with `400`), stable-partition of assistant blocks (`thinking`/`redacted_thinking` → `text` → `tool_use`) and `tool_use`↔`tool_result` correlation (orphan results dropped, duplicates de-duplicated, missing results synthesized as error `tool_result`s); (2) the `ThinkingIntent` matrix (§5); (3) object-based `clamp_anthropic_tool_choice` (below); (4) the panic-free `max_tokens`/`budget_tokens` formula (never clamp with `upper < 1024` — drop `thinking` instead); (5) sampling parameters, suppressed entirely while thinking is active; (6) prompt caching, applied strictly after clamping.
- **Prompt caching (`cache_control`):** when `supports_explicit_cache` is set, `{"type": "ephemeral"}` breakpoints are added to the last tool, the serialized `system` text blocks, and the last allowed message block (`text` / `tool_result` / `tool_use` / `image` / `document` — never thinking blocks), for a hard invariant of **≤ 3 breakpoints**.
- **`cache_write_tokens` plumbing:** Anthropic splits input into `input_tokens` + `cache_creation_input_tokens` (cache write) + `cache_read_input_tokens`. The translator records the write count in the `ExtraUsageSlot` sideband (`ForwardResponse.extra_usage`, an `AtomicU64`) **without adding any field to the Gemini `protojson`**; `UsageTeeStream` reads it on stream end (clamped `<= prompt - cached`) into `UsageEvent::with_cache_write_tokens(..)` → the existing `usage_events.cache_write_tokens` column (`usage.db` `v4`, no migration) and `ProxyStats`. `usageMetadata` itself is exact: `promptTokenCount = input + cache_write + cache_read`, `cachedContentTokenCount = cache_read.min(promptTokenCount)`, `thoughtsTokenCount = thinking_tokens.min(output_tokens)`, `candidatesTokenCount = output_tokens.saturating_sub(thoughtsTokenCount)` — Anthropic `output_tokens` already includes thinking tokens, so this subtraction prevents double-counting in every `output + reasoning` consumer.
- **Anthropic `thoughtSignature` round-trip:** thinking blocks are JSON-serialized under the model-scoped `agyc:anthropic:v1:<upstream_model>:` prefix (`scope_anthropic_thought_signature_prefix`), standard-base64 encoded, and drained onto the canonical carrier part before the first visible text, on `tool_use` close, and on `message_stop` (preserving interleaved thinking; on thinking-only turns, `message_stop` flushes the drained signature carrier frame before a compact `usageMetadata` terminal frame so the `2 MiB` SSE line limit never discards usage). Replay decodes under `#[serde(deny_unknown_fields)]` into `AnthropicThinkingBlock::{Thinking, RedactedThinking}` — ignoring unscoped legacy and foreign-model prefixes and applying FNV-1a de-duplication, with no inner signature byte/block micro-caps beyond the proxy's `64 MiB` `MAX_PROXY_BODY_BYTES` inbound limit and SSE/unary transport limits — so a tampered or cross-model signature cannot smuggle fields (such as a forged `cache_control`) or replay across models. Per [`docs/CHARTER.md`](../CHARTER.md) `C1`/`S9`, nothing is retained on disk or past request flight; blocks circulate only through the client's `thoughtSignature`.
- **Tool choice clamping:** when a model's `tool_choices` is `Some(supported)` (unknown models and `None` pass through unchanged), each dialect clamps the outbound `tool_choice` to the model's supported vocabulary (`auto` / `none` / `required` / `tool`, with `tool` equivalent to the Chat Completions function-object form) so unsupported choices fall back to `required`, then `auto`, then omission. The history-aware `"none"` fallback drops both `tools` and `tool_choice` when no tool turns exist in history (Chat Completions: no message with a non-empty `tool_calls` array or `role == "tool"`; Responses: no item with `type == "function_call"` or `"function_call_output"`); when tool turns exist it keeps `tools` and downgrades `tool_choice` to `"auto"` if supported, otherwise omits `tool_choice`. The Responses path additionally never emits an orphan `tool_choice` when `tools` is empty. The Messages path uses its own **object-based** `clamp_anthropic_tool_choice` (`auto → {"type":"auto"}`, `required → {"type":"any"}`, `none → {"type":"none"}`, single allowed tool → `{"type":"tool","name":…}`) with the degradation order `tool → any → auto → omit`, never emitting `tool_choice` with empty `tools`; manual-budget thinking (`{"type":"enabled",…}`) combined with a forced choice (`any`/`tool`) disables thinking (or downgrades the choice), adaptive thinking combined with a forced single-tool choice (`tool`) likewise disables thinking (or downgrades the choice), as does a trailing tool chain whose assistant turn does not start with a thinking block when `strict_thinking_tool_chain` is set (`true` for Claude models; `false` for non-Claude Messages models such as `qwen4-max` and `minimax-m3` that omit `signature`).
- **`reasoning_details` round-trip:** OpenCode Go models whose `reasoning_field` is `ReasoningDetails` (e.g. `iceman-contributor-free`) replay polymorphic `reasoning_details[]` blocks under their own signature namespace, `OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX` (`"agyc:ocgo:v1:"`), isolated from OpenRouter's `"agyc:chat:v1:"` — each dialect ignores the other's signatures. Per [`docs/CHARTER.md`](../CHARTER.md) `C1`/`S9`, the proxy retains nothing on disk or past request flight; opaque reasoning blocks circulate only through the client's `thoughtSignature` (same pattern as OpenRouter/Codex).
- **Tool-call arguments:** open-weight models (e.g. DeepSeek) often send a nested raw-JSON parameter as a JSON *string*. Antigravity's generic MCP tool declares `Arguments` as untyped raw JSON, so the MCP server then rejects the call (`params.arguments expected "record", received string`). `tool_args::ToolSchemas` unwraps such strings back into objects/arrays, guided by the schemas the request declared: only where the schema expects an object or array, or leaves the field untyped (no `enum`/`const`/combinators/`pattern`/`format`). String-typed fields are never touched. Both `ChatCompletionAdapter` and `ResponsesAdapter` apply this to streaming and unary responses; the Messages path applies it too (via `repair_stringified_tool_args`) and additionally reads tool schemas declared under Anthropic's `input_schema` key as well as Gemini's `parameters` / `parametersJsonSchema`.
- **Termination:** a stream is complete only after `[DONE]`, a `finish_reason`, or `response.completed` / `response.incomplete`. An upstream EOF before that becomes an error frame (`stream ended before completion`), never a synthetic `STOP`. This matches the Ollama and Codex adapters. The Messages path completes only on `message_stop`; premature EOF — and any mid-stream SSE `data.type == "error"` event — returns an upstream error immediately so `UsageTeeStream` marks the call errored and records no partial usage.
- **Errors:**
  - upstream errors are mapped strictly by bounded safe `error.code` / `error.type` slugs to Google RPC statuses with zero reflection of free-form `error.message` (`S2` / Charter `C1`);
  - `"error": null` is not an error.
  - Anthropic slugs are sanitized before the generic fallback: `permission_error → 403`, `not_found_error → 404`, `request_too_large → 413`, `rate_limit_error → 429`, `overloaded_error` / `api_error → 503`, plus HTTP `529 → 503`. Mapped `429`/`503` responses forward a validated `Retry-After` as bounded `RetryInfo` exactly like the Responses path.
- **Body limits (shared adapter defaults + OpenCode Go endpoints):**

  | Body | Limit |
  | --- | --- |
  | Error body | 64 KiB |
  | Unary response | 16 MiB |
  | Usage response | 64 KiB |
  | Catalog | 4 MiB |
  | SSE event | 2 MiB |
  | Tool-call arguments | 2 MiB per call / 4 MiB total |
  | Tool calls per response | 128 |

## 5. Reasoning Effort

| Rule | Behaviour |
| --- | --- |
| Picker variants | Only efforts Antigravity can label (`off` mapped from upstream `none`, `low`, `medium`, `high`, `xhigh`, `max`), so `hy4` / `hy4-flash` (`["none", "high"]`) expose `["off", "high"]` (`Off` / `High`). On Anthropic Messages models with `capabilities.reasoning.toggle`, `off` is prepended when efforts are present (e.g. `claude-haiku-5-5`, `qwen4-max`, `qwen3.8-*`) and `["off", "on"]` is exposed when no effort list is advertised (`minimax-m3`, `qwen3.7-plus`). Non-Messages `chat-completions` models never synthesize `off`/`on` from `toggle` without an explicit `none` effort. Shown only when a model offers at least two of them, grouped under one entry with `defaultThinkingSuffix`. |
| Default variant | The upstream `default` (mapping `none` → `off`) when it is a picker effort; otherwise `medium`, then `high`, then `on`, then the first (e.g. `hy4` / `hy4-flash` default to `high` when upstream `default` is absent, while upstream `default: "none"` selects `off`, and `["off", "on"]` toggle models default to `on`). |
| Request mapping | Canonical `~e<effort>` (`RoutingEffort`: `Off` resolves to `none` via `resolve_opencode_go_effort` when supported — e.g. `hy4`, `hy4-flash`, `gpt-6-luna`, `gpt-5.6-luna` — and omits reasoning when unsupported; `On` falls back to `thinkingConfig`; `Minimal..=Max` clamps via `resolve_opencode_go_effort`) or legacy `-<effort>` suffix wins. Otherwise Gemini `thinkingConfig.thinkingLevel` is used (names, or the picker's numeric levels Low 1 / Medium 2 / High 3 / Max 6 / XHigh 7). Otherwise `thinkingBudget` is mapped: `-1` → model default; `0` → off; ≤ 2048 → low; ≤ 8192 → medium; above → high. |
| Clamping | The strongest supported effort not above the request, else the weakest supported one. Off maps only to an explicit `none`. |
| Wire format | `reasoning_effort` for chat-completions; `reasoning: { effort }` for Responses; `thinking` + `output_config: { effort }` (adaptive) or `thinking: { type: "enabled", budget_tokens }` (budget) for Messages (matrix below). |
| Suffix splitting | A catalog ID is never split, even if it ends like an effort. |

**Messages `ThinkingIntent` matrix.** The inbound intent is parsed into a typed enum — `Absent` (no suffix effort, no `thinkingConfig`), `Disabled` (`thinkingLevel` NONE/OFF, or `thinkingBudget == 0` without `includeThoughts`), `Effort(e)` (suffix effort or `thinkingLevel`), `Budget(b)` (`thinkingBudget > 0`), `Dynamic` (`thinkingBudget == -1` or `includeThoughts` without level/budget) — then mapped deterministically by model profile. Effort→budget mapping for budget-oriented models: `Minimal`/`Low → 2,048`, `Medium → 8,192`, `High → 16,384`, `XHigh → 32,768`, `Max → 65,536`.

| Profile (`caps`) | `Disabled` | `Effort(e)` | `Budget(b)` | `Dynamic` | `Absent` |
| --- | --- | --- | --- | --- | --- |
| **Adaptive / effort-only** (`efforts` non-empty, no budget; e.g. `claude-haiku-5-5`) | `thinking: {type:"disabled"}` if toggle (no `output_config`) | `thinking: {type:"adaptive", display?:"summarized"}` + `output_config: {effort}` clamped to a non-`none` effort | Map `b → e`, apply the `Effort(e)` column | `thinking: {type:"adaptive", display?:"summarized"}` (no `output_config`) | Omit `thinking` and `output_config` |
| **Budget-supported** (e.g. `qwen4-max`, `qwen3.8-*`, `qwen3.7-plus`) | `thinking: {type:"disabled"}` if toggle | Map `e` → `b` (clamped to `efforts` when non-empty): `thinking: {type:"enabled", budget_tokens}` | `thinking: {type:"enabled", budget_tokens}` clamped | `thinking: {type:"enabled", budget_tokens: 8192}` clamped | Omit `thinking` |
| **Toggle-only** (`reasoning_supported` + toggle, no efforts/budget; e.g. `minimax-m3`) | `thinking: {type:"disabled"}` | Omit `thinking` (model default) | Omit `thinking` | Omit `thinking` | Omit `thinking` |
| **No reasoning** | Omit | Omit | Omit | Omit | Omit |

`output_config: {"effort": "none"}` and empty `output_config: {}` are never emitted. `display: "summarized"` is sent only when the dialect sets `adaptive_summarized_display` (Claude), without which the upstream returns an empty `thinking` string; `temperature`/`top_p`/`top_k` are suppressed while thinking is active, and `top_p` is never sent together with `temperature` when `mutually_exclusive_temp_and_top_p` is set (Claude).

## 6. Picker Slots

OpenCode Go has its own disjoint band, `MODEL_PLACEHOLDER_M800..=M899` (100 slots), so it never competes with the shared `M334..=M399` budget (Gemini, Codex, Ollama) or OpenRouter's `M700..=M799`. Each effort variant takes one slot.

1. Every variant key gets a stable home slot from an FNV-1a hash, with linear probing inside the band. A model keeps its slot when others are enabled or disabled.
2. Models are admitted in configured order, each **whole or not at all**, so the picker never shows a partial effort menu. A model that does not fit logs `warn` with the model ID and slot counts.

Curated and live models fit within the `M800..=M899` band; admission is whole-model, so a model that does not fit is left out of the picker rather than shown partially.

## 7. Settings Card & CLI

- **Settings card** (`ui/src/opencode_go.ts` with `companion-ui/src/opencode_go.rs`):
  - API key controls: write-only input, **Get API key ↗**, **Test**, **Replace**, **Clear** (with inline `.confirm-row` Cancel/Confirm affordance);
  - model chips from the live catalog plus any enabled IDs the catalog no longer lists (collapsing catalogs with >10 models to the selected + primary subset with an inline **Show all N models** / **Show fewer** toggle, reusing chip `<button>` elements in-place to preserve keyboard focus);
  - **Usage limits** tiles (5-hour, Weekly, Monthly), using the Codex quota widget and its warning/danger thresholds.
- **When the tiles load:** silently, on initial connected load, after **Test** and key saves, and when the Settings tab opens (at most once a minute).
- **Catalog warm-up & reminder (`#254`):** when `POST /_api/save_opencode_go` succeeds on macOS or Linux with `proxy.reachable && launcher_integration.hybrid_active`, `sidecar_ui` triggers a best-effort Language Server `refresh_available_models()` warm-up and sets `ls_catalog_refreshed: true` in the response. The UI forwards this to `CatalogRefreshReminder` (`onCatalogMutated(lsCacheWarmed)`), displaying the Priority 5 **Model list updated** banner (`Reload Antigravity (⌘R)` on macOS / `Ctrl+R` on Linux when LS cache was warmed, or the platform fallback hint otherwise).
- **Saves are atomic:** everything is validated first, then the key is written before `config.json`, and the key is rolled back if the config write fails.
- **CLI:**
  - `doctor` reports OpenCode Go key presence and validity;
  - `models --json` emits canonical `models/ocgo--<escaped>` entries with bare labels (`Antigravity Companion (<upstream_id>)`) when a key is stored.

## 8. Security Invariants

| ID | How OpenCode Go meets it |
| --- | --- |
| S2 | Key only in `auth/opencode-go.json` (`0600`). Never returned by the Sidecar UI (hint only), never logged. Bearer and `x-api-key` `HeaderValue`s are both marked sensitive. |
| S3 | `base_url` must be `https://` (`http://` only for loopback). Every endpoint must share the base's scheme, host and port, with no query or fragment. Redirects disabled. The public catalog fetch sends no key. Messages auth is header-only (`x-api-key` + `anthropic-version`), never a query parameter. |
| S4 | Workspace `reqwest` features unchanged (no transparent decompression). |
| S5 | The card uses safe DOM APIs only; all calls go through the `transport.ts` tool allowlist (`get_opencode_go`, `save_opencode_go`, `test_opencode_go`). |

## 9. Tests

| Layer | Coverage |
| --- | --- |
| `companion-core` | Catalog parsing and bounds, built-in/live lookups, effort resolution and suffix splitting, canonical `ocgo--` slug codec (`models/routing/`), zero-migration `ocgo-` usage normalization, credential parsing. |
| `companion-providers` | Dialect hooks on the shared adapters (thought echo, Gemini-aware customization, canonical `ocgo--` + legacy `ocgo-*` effort decoding, tool-argument repair), Responses translation, Messages translation (request pipeline, `ThinkingIntent` matrix, `clamp_anthropic_tool_choice`, `strict_thinking_tool_chain` gating, prompt caching, `cache_write_tokens` sideband, model-scoped `agyc:anthropic:v1:<upstream_model>:` round-trip, Anthropic error slugs with `529 → 503`), early-EOF errors, `"error": null`, catalog fetch without a key (mock), refresh decisions, effort forwarding, credential caching. |
| `companion-proxy` | `M800..=M899` band isolation, whole-model admission, stable slots, effort-variant grouping, canonical `ocgo--` `modelUrl` emission, bare `upstream_model` usage tee. End-to-end repair of stringified MCP `Arguments` (streaming and unary). Plus `opencode_go_tests.rs`: routing with the stored key, picker gating on the key, hot-reload client reuse. |
| `companion-ui` | Status/save/test round trip without key exposure, atomic save on failure. |
| `ui/tests` | Card flows, quiet usage refresh with throttling, limit tiles. |
