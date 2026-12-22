---
status: accepted
last_verified: 2026-12-20
---

# ADR 0001: Ollama Native Adapter, Cloud-Only v1 Scope & Pinned `M365+` Slots

- **Status:** Accepted (amends [`docs/design/architecture.md`](../design/architecture.md) Milestone 4)
- **Scope:** `OllamaProvider` outbound wire schema, Cloud-only v1 boundary, Antigravity `MODEL_PLACEHOLDER_M*` slot allocation, cross-provider mid-chat switching, and model-ID / attribution safeguards.

> **Update (2026-12):** `GeminiAdapter<AiStudioDialect>` later replaced AI Studio byte-for-byte pass-through and reactive `routes/thought_sig.rs` `400` retry with proactive canonical normalization and `agyc:aistudio:v1:` thought-signature isolation (while `routes/thought_sig.rs` now sanitizes foreign `agyc:*` signatures on CloudCode generation ingress). Historical context below is preserved verbatim.

---

## 1. Context

Antigravity Desktop (`language_server`) and `agy` CLI speak **Gemini API only** on the inbound side (`GOOGLE_GEMINI_BASE_URL` / `gemini-api://`). `companion-proxy` therefore remains strictly Gemini-inbound (`/v1beta/models/{model}:streamGenerateContent?alt=sse` and `:generateContent`) and implements direct 1-hop `Gemini ↔ Provider` adapters (`ProviderAdapter` in `crates/companion-providers`) without a Canonical IR, leaving `GeminiProvider` byte-for-byte pass-through untouched (`S4`).

Ollama Cloud exposes three inference APIs — **Ollama Native** (`/api/chat`), **OpenAI-compatible** (`/v1/chat/completions`, `/v1/responses`), and **Anthropic-compatible** (`/v1/messages`) — alongside subscription quota and usage endpoints (`/api/balance`, `/api/usage`). Milestone 4 originally proposed targeting `/v1/chat/completions` for both Ollama and generic OpenAI-compatible providers.

---

## 2. Decisions

### 2.1 Outbound Schema: Ollama Native (`OllamaProvider`) vs. Future `OpenAiCompatProvider`

We select **Ollama Native** (`/api/chat`, `/api/tags`, `/api/show`, `/api/balance`, `/api/usage`) for `OllamaProvider`, and reserve `/v1/chat/completions` for a separate future `OpenAiCompatProvider` (OpenRouter, vLLM, LM Studio, OpenAI API). **Anthropic-compat (`/v1/messages`) is rejected.**

| Dimension | Ollama Native (`/api/chat`, `/api/tags`, `/api/show`, `/api/balance`, `/api/usage`) — **Selected** | OpenAI-Compat (`/v1/chat/completions`, `/v1/responses`, `/v1/models`) — **Reserved for `OpenAiCompatProvider`** | Anthropic-Compat (`/v1/messages`) — **Rejected** |
| --- | --- | --- | --- |
| **Translation path** | **1-hop** (`Gemini ↔ /api/chat`) | **2-hop** (`Gemini ↔ OpenAI ↔ Ollama` Go translation layer) | **2-hop** (`Gemini ↔ Anthropic ↔ Ollama` Go translation layer) |
| **Thinking control & replay** | Exact `think` matching `/api/show` `thinking.values`; clean `message.thinking` streaming and `messages[].thinking` replay | Lossy `reasoning_effort` (`400` on non-thinking models if effort ≠ `none`); non-standard `delta.reasoning`; `reasoning_tokens` absent / `0` in `/v1/responses` | Drops `budget_tokens`; upstream multi-thinking-block overwrite bug (`#19415`); omits `signature` |
| **Tool calling & schemas** | Parsed JSON `function.arguments` object; `tool_name` + `tool_call_id` | Drops `tool_choice` and `parallel_tool_calls`; stringified arguments | Rejects `x-api-key` alone on Cloud (`401`); drops `tool_choice`; emits `call_*` IDs |
| **Usage & cache telemetry** | Guaranteed on `done: true` (`prompt_eval_count`, `prompt_eval_cached_count`, `eval_count`) | Requires `stream_options.include_usage: true`; omits reasoning token counts | Emits estimated (`len/4`) `input_tokens` on `message_start` |
| **Subscription quota & usage** | **`GET /api/balance` & `GET /api/usage`** share the same `/api/*` client and Bearer auth | Not part of OpenAI schema (still requires calling Ollama Native `/api/balance` and `/api/usage`) | Not part of Anthropic schema (still requires calling `/api/balance` and `/api/usage`) |
| **Streaming framing & errors** | Bounded `application/x-ndjson` reader; mid-stream `{"error": "..."}` surfaces cleanly | SSE; dialect divergence (`"reasoning"` vs `"reasoning_content"`) weakens cross-provider reuse | SSE; mid-stream errors unsupported per upstream docs |
| **Context & capability discovery** | `/api/show` exposes exact `thinking` and `model_info` context lengths; `/api/tags` lists available models | Cloud `/v1/models` returns single-call metadata; local `/v1/models` omits `context_window` and `supported_reasoning_levels` | No `/v1/models` or `/count_tokens`; requires `max_tokens > 0` |

**Translator & protocol invariants required by Ollama Native:**
- **NDJSON framing & error termination:** Use a bounded NDJSON line reader (`2 MiB` max line) and map mid-stream `{"error": "..."}` frames inside HTTP `200` to `Err(...)` so `UsageTeeStream` marks `errored = true` rather than recording truncated turns as complete.
- **Renderer ordering & parallel tools:** Upstream Ollama model renderers (`gemma4`, `qwen35`, `deepseek3`, `glm47`) drop `role: "tool"` messages unless they immediately follow `assistant.tool_calls` and correlate parallel tool responses positionally. The translator must use deterministic `CallIdCorrelator` IDs, emit both `tool_name` and `tool_call_id`, preserve `functionCall → functionResponse` order, and **flush all `role: "tool"` messages before any trailing `role: "user"` text** in the same Gemini turn.
- **Synthetic `responseId` & token accounting:** `/api/chat` emits no `responseId`; `OllamaProvider` must synthesize a `sanitize_response_id`-valid ID on the final response so `UsageTeeStream` and `ls_collector` reconcile via `ON CONFLICT(response_id)`. Note that Ollama folds thinking tokens into `eval_count`, so `thoughtsTokenCount` remains `0` / omitted until upstream separates reasoning token counts.
- **Structured outputs guard:** Ollama Cloud does not support structured output `format` schemas; reject `responseSchema` / `responseMimeType == "application/json"` cleanly (`400`) instead of silently dropping constraints.
- **Per-model thinking source of truth:** `/api/tags` `capabilities[]` can list `"thinking"` on models where `/api/show` reports `thinking: null` (e.g., `mistral-large-4`, `minimax-m3.1-flash`). Treat `/api/show` `thinking` metadata—not `/api/tags` `capabilities[]`—as authoritative for `supportsThinking` and outbound `think` values.

### 2.2 Cloud-Only v1 Scope (`https://ollama.com` + `0600` `auth/ollama.json`)

- **Direct Cloud only in v1:** `OllamaProvider` defaults to `https://ollama.com` (`S3`-enforced `https://` for remote URLs, `Policy::none()` redirects, zero-compression `reqwest` per `S4`; `http://127.0.0.1` / `http://localhost` allowed strictly for hermetic tests).
- **Isolated credential storage (`S2`):** Store `OLLAMA_API_KEY` (`Authorization: Bearer <key>`) in `<config_dir>/auth/ollama.json` (`0600` atomic inside `0700` `auth/` via `AuthStore`), wrapped in `SecretString` / redacted in `RedactedOllamaConfig`, failing closed when unconfigured and keeping `config.json` secret-free.
- **Local Ollama deferred:** Local daemon mode (`http://127.0.0.1:11434`) and keyless `ollama signin` `:cloud` relays are deferred to a future additive PR, keeping v1 free of Cloud/Local UI toggles, `num_ctx` heuristics, and local daemon lifecycle failure modes.
- **Subscription quota polling:** `GET /api/balance` is rate-limited upstream (`10 req/min/user`, `429` with `Retry-After`). Sidecar UI polling must remain non-blocking (stale-while-revalidate background refresh) with a persisted `next_allowed_poll_at_ms` cooldown (`>= 120s` or `Retry-After`) in a dedicated `0600` `ollama-quota.db` beside `usage.db`.

### 2.3 Verified `language_server` Slot Bound & Pinned `M365+` Allocation

Read-only inspection of Antigravity's `language_server` binary verifies:
- The protobuf enum defines contiguous values **`MODEL_PLACEHOLDER_M0..=MODEL_PLACEHOLDER_M1650`**.
- Embedded JSON/config model entries with IDs `>= 334` begin at **`MODEL_PLACEHOLDER_M400`** (highest built-in `M681`).
- Slots **`M334..=M399`** (`66` contiguous slots) have zero built-in Antigravity references, leaving **`M365..=M399` (`35` contiguous slots)** free immediately below `M400`.

Slot allocation rules in `crates/companion-proxy/src/cloudcode/slots.rs`:
1. **Expand range:** Raise `PLACEHOLDER_ENUM_END` from `365` to `399` (`PLACEHOLDER_ENUM_COUNT = 66`), maintaining positive `dynamic_span` headroom.
2. **Preserve existing bindings:** Keep **`M334..=M350`** (Gemini, 17 slots) and **`M351..=M364`** (Codex, 14 slots) permanently unchanged so persisted conversations never shift enum bindings.
3. **Pinned Ollama allocation (`M365..=M395`) & `M396..=M399` dynamic headroom:** Keep **`M365..=M376`** (`offsets 31..=42`) permanently pinned to each curated Ollama model's default variant (`On` for `Bool` models, default effort for `Levels` models, base ID for `None` models), allocate **`M377..=M392`** (`offsets 43..=58`) for non-default effort variants of `Levels`-capable curated Ollama models, and allocate **`M393..=M395`** (`offsets 59..=61`) for `Bool` `Off` variants (`supportsThinking: false`). Populate `groupedModels` with `defaultThinkingSuffix` (`"medium"` when supported, `"high"` otherwise for `Levels`; `"on"` for `Bool`) and `Off`/`On` submenus for `Bool` models, setting `supportsThoughtCirculation: true` on thinking variants and leaving `M396..=M399` (`4` slots) for dynamic uncurated models.

### 2.4 Mid-Chat Switching (`Tier 2` Sentinel) & Model-ID / Attribution Hazards

| Hazard | Impact | Required Mitigation |
| --- | --- | --- |
| **Unsigned Ollama → Gemini 4 mid-chat switch** | Ollama turns carry no `thoughtSignature` (`has_thought_sig = false`). Currently `routes/gemini.rs` only retries `400` when `has_thought_sig` is true, so switching from an Ollama `functionCall` turn to AI Studio Gemini 4 fails with `400`. | Implement **Tier 2 sentinel injection** (`has_thought_sig \|\| has_function_call` in `routes/gemini.rs` + injecting `"skip_thought_signature_validator"` on the first `functionCall` of unsigned model turns in `routes/thought_sig.rs`), and strip foreign `thoughtSignature` fields on ingress to Ollama. |
| **Colon (`:`) tags in Ollama model IDs** | Live Ollama Cloud models use `:` tags (e.g., `gemma4:31b`, `gpt-oss:120b`, `deepseek-v4-pro:0813`, `deepseek-v4.1-flash:1017`). `extract_model_name` (`routes/gemini.rs`) calls `rsplit_once(':')` unconditionally, and `modelUrl: "gemini-api://<id>"` (`catalog.rs`) passes colons into `language_server` / `agy` URL parsing (`:1017` parses as a port). | Validate the trailing `:action` (`streamGenerateContent` \| `generateContent`) in `routes/gemini.rs` before stripping `:action`. Empirically verify `gemini-api://<id>` with colons against `language_server` and `agy` CLI in the proxy integration slice, keeping colon-free proxy slugs (e.g., `ollama-gemma4-31b` → `gemma4:31b`, never `/`) ready as fallback. |
| **`gpt-oss` prefix collision with Codex** | `gpt-oss:120b` / `gpt-oss:20b` start with `gpt-`, matching Codex heuristics in `companion-core::models::is_codex_model`, `usage/sqlite.rs` (`normalize_historical_rows_on_connection` `'gpt-%'` backfill), and `companion-cli::ls_collector` (`is_codex_model_candidate`). | Exclude `gpt-oss` from `is_codex_model` and `sqlite.rs` `'gpt-%'` / `'companion/gpt-%'` backfills, and run `is_ollama_model_candidate` before `is_codex_model_candidate` in `ls_collector.rs`. |

---

## 3. Consequences

- `OllamaProvider` achieves lossless 1-hop `/api/chat` translation, accurate `/api/show`-aligned `thinking` and context windows, and unified `/api/balance` + `/api/usage` telemetry while keeping `OpenAiCompatProvider` cleanly decoupled for generic `/v1/chat/completions` backends.
- Existing Gemini (`M334..=M350`) and Codex (`M351..=M364`) slot bindings remain immutable, and `35` collision-free slots (`M365..=M399`) accommodate curated Ollama models below Antigravity's `M400` built-in floor.
- Cross-provider mid-chat switching (`Ollama → Gemini 4` and `Gemini/Codex → Ollama`), colon-tagged model IDs, and `gpt-oss` attribution are explicitly guarded across core, proxy, CLI, and UI layers.

---

## Addendum (2026-12-04)

- **Per-family `ModelDetails.iconDetails` injection (PR #195, `crates/companion-proxy/src/cloudcode/{catalog,icons}.rs`):** Extended catalog generation to inject self-contained `data:image/svg+xml;utf8,...` `{ uri, darkUri? }` `iconDetails` onto every curated and dynamic `(Ollama)` variant entry in `models["companion/..."]` via `ollama_icon_family` (with `ModelIconFamily::Ollama` llama fallback for unrecognized model slugs), while keeping `groupedModels` free of `iconDetails`.
