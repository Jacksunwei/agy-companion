---
status: accepted
last_verified: 2026-12-20
---

# ADR 0002: Reusable `ChatCompletionAdapter` & OpenRouter Backend Integration

- **Status:** Accepted (amends [`docs/design/architecture.md`](../design/architecture.md) Milestone 4 & complements [ADR 0001](0001-ollama-native-adapter.md))
- **Scope:** Outbound OpenRouter wire schema, composition-based `ChatCompletionAdapter` + `ChatCompletionDialect`, polymorphic `reasoning_details[]` round-tripping via base64 `thoughtSignature`, disjoint `M700..=M799` slot allocation, bijective `or--` proxy slugs, `usage.db` (`v4`) preservation with sibling `openrouter-quota.db`, and dark/dormant backend-first rollout.

> **Update (2026-12):** `GeminiAdapter<AiStudioDialect>` later replaced AI Studio byte-for-byte pass-through and reactive `routes/thought_sig.rs` `400` retry with proactive canonical normalization and `agyc:aistudio:v1:` thought-signature isolation (while `routes/thought_sig.rs` now sanitizes foreign `agyc:*` signatures on CloudCode generation ingress). Historical context below is preserved verbatim.

---

## 1. Context

[ADR 0001](0001-ollama-native-adapter.md) deliberately kept `OllamaProvider` on Ollama's native `/api/chat` wire protocol and reserved `/v1/chat/completions` for a separate OpenAI-compatible adapter serving **OpenRouter** and future OpenAI-compatible providers (DeepSeek, Groq, Together, LiteLLM, vLLM, Fireworks, etc.).

Integrating OpenRouter into `agy-companion` as the 4th provider alongside Google AI Studio, OpenAI Codex, and Ollama Cloud surfaces four architectural decisions and four concrete codebase constraints:

1. **No native Gemini endpoint:** OpenRouter exposes `/api/v1/chat/completions` (GA), `/api/v1/responses` (Beta, stateless), and `/api/v1/messages` (Anthropic skin), but no native Gemini `generateContent` endpoint.
2. **Cross-provider reuse:** Building an OpenRouter-only translator would duplicate SSE framing, tool-call correlation, Gemini JSON Schema normalization, reasoning round-tripping, and sleep/wake connection resilience for every future Chat Completions provider.
3. **Codebase boundaries & invariants:**
   - **Slot budget:** `M334..=M399` has 62/66 slots already pinned (Gemini `M334..=M350`, Codex `M351..=M364`, Ollama `M365..=M395`), leaving only 4 free slots below Antigravity's built-in floor `M400` (highest built-in `M681`, protobuf ceiling `M1650`).
   - **Slash- & colon-bearing model IDs:** OpenRouter IDs look like `anthropic/claude-sonnet-4.6` or `meta-llama/llama-4-maverick:free`. Both `routes/gemini.rs` (rejects `/`) and Go's `url.Parse` on `modelUrl: "gemini-api://<slug>"` (treats `/` as path delimiter and `:` as port delimiter) break on raw OpenRouter IDs.
   - **Usage DB immutability (`v4`):** `usage.db` enforces fail-closed schema rejection when `PRAGMA user_version > 4` (protecting older binaries and preserving `git revert` safety per [`docs/design/usage-accounting.md`](../design/usage-accounting.md)), yet OpenRouter reports exact per-call USD cost (`usage.cost`, BYOK `usage.cost_details.upstream_inference_cost`), live `/api/v1/models` token rates, and `/api/v1/key` spend/limit telemetry.
   - **300+ model catalog UX:** Surfacing 300+ models cleanly inside the narrow single-column Aux Panel `.provider-stack` deserves an explicit UX decision before shipping UI controls.

---

## 2. Decisions

### 2.1 Outbound Wire Schema: `/api/v1/chat/completions` (GA)

We select **OpenRouter `/api/v1/chat/completions` (GA)** over `/api/v1/responses` (Beta) and `/api/v1/messages` (Anthropic skin).

| Dimension | `/api/v1/chat/completions` (GA) — **Selected** | `/api/v1/responses` (Beta) — **Rejected** | `/api/v1/messages` (Anthropic skin) — **Rejected** |
| --- | --- | --- | --- |
| **Stability & coverage** | GA primary endpoint; universal across all 300+ OpenRouter models and future OpenAI-compatible providers. | Beta & stateless; uneven parity across non-OpenAI upstream providers. | Anthropic-shaped translation layer; adds mismatch for non-Claude models and non-Anthropic providers. |
| **Reasoning & round-tripping** | Unified `reasoning: { effort \| max_tokens }` request field + polymorphic `reasoning_details[]` (`reasoning.summary`, `reasoning.text`, `reasoning.encrypted`) across Claude, OpenAI, Gemini, and DeepSeek. | OpenAI-specific encrypted reasoning schema; weaker cross-vendor fidelity behind OpenRouter. | Anthropic `thinking` blocks only; awkward mapping for OpenAI/DeepSeek effort levels. |
| **Exact cost & cache telemetry** | Emits exact `usage.cost`, `usage.cost_details.upstream_inference_cost`, `prompt_tokens_details` (`cached_tokens`, `cache_write_tokens`), and `completion_tokens_details.reasoning_tokens` when `usage: { include: true }` + `stream_options: { include_usage: true }` are sent. | Incomplete parity on OpenRouter-specific cost & cache extensions across providers. | Non-standard billing/cache extensions compared to OpenRouter's primary schema. |
| **Cross-provider reuse** | Directly reusable by DeepSeek, Groq, Together, LiteLLM, vLLM, Fireworks, and LM Studio via `ChatCompletionAdapter`. | Limited mainly to OpenAI Responses-compatible endpoints (already served by `CodexProvider`). | Limited strictly to Anthropic-compatible endpoints. |

---

### 2.2 Composition-Based `ChatCompletionAdapter` + `ChatCompletionDialect` (SQLite-Free)

Rather than writing an OpenRouter-specific translator or introducing a Canonical IR (preserving the 1-hop `Gemini ↔ Provider` invariant in [`docs/design/architecture.md`](../design/architecture.md)), we build a **composition-based adapter** in `crates/companion-providers/src/chat_completions/`:

1. **Shared `translate_common.rs` extraction:** Lift proven pure helpers out of `codex::translate::{request,sse,response}` into `crates/companion-providers/src/translate_common.rs` (re-exported from `codex::translate::*` so `codex` and `ollama` experience zero behavioral change):
   - `CallIdCorrelator` (`register_call`, `resolve_response`), `normalize_gemini_schema`, `extract_developer_instructions`, `extract_tool_config`, `format_gemini_sse_frame`, `fnv1a_64`, `sanitize_upstream_error_slug`, and shared SSE / tool-argument byte limits.
2. **`ChatCompletionAdapter<D: ChatCompletionDialect>`:** Implements `ProviderAdapter` once and owns:
   - Gemini `GenerateContent` ↔ `/v1/chat/completions` request, streaming SSE, and unary response translation.
   - `RotatingHttpClient` wired with the shared `Arc<WakeDetector>` + `send_with_connect_retry` pre-commit retry (matching [`docs/design/sleep-wake-resilience.md`](../design/sleep-wake-resilience.md)).
   - Bounded error-body reading (`<= 64 KiB`) and sanitization accepting both JSON integer and string `error.code` values while stripping raw `error.message` and `error.metadata`.
   - Synthetic `responseId` generation when upstream omits or invalidates `id` so `UsageTeeStream` and cost observers always join on the exact same `response_id`.
   - S2/S3/S4 enforcement (`Authorization: Bearer` header only, ignoring `ForwardRequest::api_key_override`, `Policy::none()` redirects, zero compression).
3. **`ChatCompletionDialect` trait:** Small configuration & hook trait parameterizing real-world divergences across OpenAI-compatible backends without duplicating transport or framing logic:
   - `provider_name`, `provider_display_name`, `completions_path`, `synthetic_response_id_prefix`, `thought_signature_prefix`.
   - `resolve_model`, `bearer_token`, `extra_headers`.
   - `max_tokens_field` (`max_tokens` vs `max_completion_tokens`), `send_stream_options_include_usage`, `reasoning_request_format` (`None` | `OpenAiEffort` | `OpenRouterObject`), `supports_reasoning_details_roundtrip`, `customize_request_body` (used by OpenRouter to inject `"usage": { "include": true }`), and optional `usage_cost_observer`.
4. **SQLite-free `companion-providers` boundary:** `companion-providers` does **not** enable `companion-core/sqlite`. Instead:
   - `ChatCompletionAdapter` accepts an optional pure trait callback `UsageCostObserver` (`on_call_usage(ObservedCallCost)`).
   - `OpenRouterCatalogCache` accepts an optional pure trait callback `OpenRouterCatalogPriceObserver` (`on_catalog_prices(Vec<OpenRouterModelPriceRecord>)`).
   - `companion-cli` (`crates/companion-cli/src/serve/openrouter_quota.rs`, matching `serve/codex_quota.rs`) bridges both observers onto a bounded `mpsc` + `spawn_blocking` `OpenRouterQuotaStore` writer off the inference hot path.

---

### 2.3 Polymorphic `reasoning_details[]` Round-Tripping via Base64 `agyc:chat:v1:` `thoughtSignature`

OpenRouter models (Anthropic extended thinking, OpenAI o-series/GPT reasoning, Gemini thinking, DeepSeek R1) return encrypted or signed reasoning items in `reasoning_details[]` (`reasoning.summary`, `reasoning.text`, `reasoning.encrypted`) that must be echoed verbatim on subsequent assistant turns for multi-turn tool-use accuracy.

- **Encoding:** Serialize merged `reasoning_details[]` as JSON prefixed with `"agyc:chat:v1:"`, then **standard-base64 encode** the entire UTF-8 string into Gemini `part.thoughtSignature`, attached to the model's thought part (or first `functionCall` part if no text/thought part preceded it).
- **Why standard base64 matters:**
  1. Antigravity's Go `protojson` decoder validates Gemini `bytes thought_signature` as strict standard base64; raw JSON would fail deserialization.
  2. If a user switches mid-conversation from OpenRouter to Google AI Studio (Gemini Developer API), Gemini rejects the foreign base64 signature with `400`, which automatically triggers `routes/thought_sig.rs` single-retry healing — identical to `agyc:codex:v1:`.
  3. On outbound replay into `ChatCompletionAdapter`, any `thoughtSignature` whose base64 decode does not begin with `agyc:chat:v1:` (such as native Gemini or `agyc:codex:v1:` signatures) is safely ignored.

---

### 2.4 Resolution of the 4 Codebase Constraints

#### Constraint 1: Disjoint `M700..=M799` Slot Band (Zero Shift to `M334..=M399`)

- **Problem:** `M334..=M399` holds 62 pinned slots (17 Gemini + 14 Codex + 31 Ollama), leaving only 4 free slots below Antigravity's `M400..=M681` built-in range. Expanding downward or shifting existing offsets would corrupt persisted Antigravity conversation model selections.
- **Decision:** Leave `M334..=M399` **completely untouched** and claim a dedicated disjoint 100-slot band **`M700..=M799`** (`OPENROUTER_ENUM_START = 700`, `OPENROUTER_ENUM_END = 799`):
  - Leaves an 18-slot safety buffer (`M682..=M699`) above the highest known Antigravity built-in (`M681`) and stays well below the protobuf `M1650` ceiling.
  - **`M700..=M759` (60 slots):** Curated pinned sub-band (`OPENROUTER_CURATED_SLOT_TABLE`) giving curated OpenRouter models and their effort variants permanent, restart-stable enum bindings.
  - **`M760..=M799` (40 slots):** Deterministic dynamic sub-band (`760 + (fnv1a_64(canonical_slot_key) as u32 % 40)`) with linear probing skipping any enum in `used_enums` (populated from live upstream CloudCode responses first so future Antigravity built-ins can never collide), spilling over into unused `M700..=M759` slots if needed and warning cleanly if all 100 slots are full.

#### Constraint 2: Strictly Bijective, Go-`url.Parse`-Safe `or--` Proxy Slug & `groupedModels` Decoupling

- **Problem:** OpenRouter IDs contain `/` (`anthropic/claude-sonnet-4.6`) and `:` (`meta-llama/llama-4-maverick:free`), and real upstream IDs can legitimately end with `-high` (`openai/o3-mini-high`). Raw `/` is rejected by `routes/gemini.rs` and breaks `gemini-api://<host>`; raw `:` causes Go's `url.Parse` to fail with `invalid port ":free" after host`; generic suffix stripping in `canonicalize_model_id_step` would corrupt `openai/o3-mini-high` into `openai/o3-mini`.
- **Decision:**
  1. **Strictly bijective `or--` encoding** emitting exclusively RFC 3986 `reg-name`-safe characters `[a-zA-Z0-9._~-]`:
     - `~` → `~0`, `/` → `~s`, `:` → `~c`, prefixed with `or--`.
     - Optional effort suffix on `modelUrl` ONLY: `~e<effort>` (`minimal` | `low` | `medium` | `high` | `xhigh`).
     - Because `~` in the base body is followed exclusively by `{0, s, c}` and `e ∉ {0, s, c}`, `~e` can appear at most once and decoding is strictly bijective with zero boundary collisions (e.g. `vendor-/model` → `or--vendor-~smodel` vs `vendor/-model` → `or--vendor~s-model`).
  2. **CloudCode `groupedModels` vs `modelUrl` key decoupling:** Antigravity resolves effort submenus in `groupedModels` by joining `<base_id> + "-" + <thinkingSuffix>` inside `models{}`. Therefore:
     - `groupedModels` key: `companion/<base_slug>` with `thinkingSuffix: "<effort>"`
     - `models{}` key & `agentModelSorts`: `companion/<base_slug>-<effort>`
     - `modelUrl`: `gemini-api://<base_slug>~e<effort>`
  3. **`canonicalize_model_id_step` short-circuit:** Immediately after stripping `gemini-api://`, `companion/`, and `models/`, short-circuit `or--*` proxy slugs (via bijective decode, plus curated `companion/<base_slug>-<effort>` lookup) and already-canonical `<org>/<model>` IDs containing `/` — never falling through to the generic `-low`/`-high`/`-max`/`-tiered` stripper.
  4. **Canonical storage invariant:** `routes/gemini.rs` decodes the `or--` proxy slug back to the native OpenRouter ID (`anthropic/claude-sonnet-4.6`) before writing to `UsageTeeStream`, `usage_events.model`, and `openrouter_call_costs.model`.

#### Constraint 3: Keep `usage.db` at `v4` + Sibling `0600` `openrouter-quota.db`

- **Problem:** `usage.db` fails closed if `PRAGMA user_version > 4` (`USAGE_DB_SCHEMA_VERSION = 4`), so bumping to `v5` would lock existing `v0.2.x` binaries out of the user's log and break clean `git revert`. Additionally, `/api/v1/key` snapshots and `/api/v1/models` live rates do not belong in `usage_events` regardless.
- **Decision:** Keep `usage.db` at **`v4`** (`provider = "openrouter"`, `source = "proxy"`, recording all standard token counts and `response_id`) and store OpenRouter billing & catalog metadata in a sibling `0600` WAL SQLite database **`<usage_dir>/openrouter-quota.db`** (matching `codex-quota.db` and `ollama-quota.db`), containing:
  1. `openrouter_key_status` — `GET /api/v1/key` spend/limit/BYOK snapshot + poll cooldown.
  2. `openrouter_model_prices` — `/api/v1/models` live per-token/request/image rates + capabilities.
  3. `openrouter_call_costs` — exact per-call `cost_usd`, BYOK `upstream_inference_cost_usd`, `is_byok`, and token details keyed by `response_id` (plus timestamp index).
- **3-Tier Cost Resolution Hierarchy (for Monitor & Usage & Costs):**
  1. **Tier 1 (Exact):** `openrouter_call_costs.cost_usd` matched by `response_id` (showing `upstream_inference_cost_usd` distinctly when `is_byok == true`; never double-adding `upstream_inference_cost_usd` when `is_byok == false`).
  2. **Tier 2 (Live-rate estimate fallback):** Multiply `usage_events` tokens by cached `openrouter_model_prices` rates (`prompt`, `completion`, `cache_read`, `cache_write`) if a call lacks `usage.cost`.
  3. **Tier 3 (Unpriced fallback):** Display unpriced (`—`) rather than fabricating a stale static rate.

#### Constraint 4: Backend-First Dark/Dormant Rollout While Settings UI UX Is Decided

- **Problem:** OpenRouter exposes 300+ models plus spend/limit/BYOK billing semantics that differ materially from Google AI Studio's small chip list and Codex/Ollama's rolling subscription windows. Shipping an ad-hoc UI before choosing the right single-column catalog pattern risks violating `.agents/rules/product-ux.md`.
- **Decision:** Land the complete OpenRouter backend **dark/dormant by default** (`ui/` untouched in the initial backend slice, golden `SettingsSnapshot` JSON byte-identical when `auth/openrouter.json` is absent via `skip_serializing_if = "is_default"` / `Option::is_none`, zero CloudCode injection unless authenticated with non-empty `enabled_models`, `openrouter-quota.db` created lazily only when authenticated, `doctor` passing silently when unconfigured), then graduate the selected Settings UI & Policy 3 catalog design into [`docs/design/aux-panel-ui.md`](../design/aux-panel-ui.md) and [`docs/design/openrouter-provider.md`](../design/openrouter-provider.md).

---

## 3. Consequences

- **High reuse:** Future OpenAI-compatible Chat Completions providers (DeepSeek, Groq, Together, LiteLLM, vLLM, Fireworks) plug into `ChatCompletionAdapter` via a compact `ChatCompletionDialect` implementation without re-implementing SSE framing, tool correlation, schema normalization, reasoning round-tripping, or sleep/wake retries.
- **Zero regression for existing users:** `M334..=M399` slot bindings, `usage.db` (`v4`) compatibility, `SettingsSnapshot` golden fixtures, and `ui/dist/index.html` remain 100% untouched until a user configures OpenRouter or the Settings UI PR lands.
- **Full-fidelity OpenRouter billing & model support:** Exact `usage.cost` + BYOK `upstream_inference_cost`, live `/api/v1/models` pricing (treating negative `"-1"` auto-router values as dynamic/`None`), `/api/v1/key` spend/limit tracking, and bijective handling of arbitrary `<org>/<model>[:<tag>]` slugs work end-to-end from day one.
- **Clear separation of concerns:** `companion-providers` and `companion-proxy` remain SQLite-free; [`docs/design/openrouter-provider.md`](../design/openrouter-provider.md) serves as the canonical backend specification, and [`docs/design/aux-panel-ui.md`](../design/aux-panel-ui.md) specifies the graduated Aux Panel Settings UI.
