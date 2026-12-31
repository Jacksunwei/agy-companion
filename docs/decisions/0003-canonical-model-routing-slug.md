---
status: accepted
last_verified: 2026-12-20
---

# ADR 0003: Unified Canonical Model ID & Bijective Wire Routing Slug

- **Status:** Accepted & Implemented (PRs #304–#307; cleanup & docs sync in PR 5; amends [`docs/design/architecture.md`](../design/architecture.md) & generalizes the `or--` bijective slug from [ADR 0002](0002-chat-completions-adapter-and-openrouter.md))
- **Scope:** Canonical routing types (`ProviderId`, `CanonicalModelRef`, `RoutedModel`) and bijective wire slug codec in `companion-core`, single-point proxy dispatch and AI Studio path rewriting in `companion-proxy`, `companion-providers` boundary cleanup, `ls_collector` and `companion-cli models --json` alignment, zero stored-data migration guarantees (`config.json`, `usage.db`, `openrouter-quota.db`, `MODEL_PLACEHOLDER_M*` slots), and OpenCode Go read-side normalization / UI pricing alignment.

> **Update (2026-12):** `GeminiAdapter<AiStudioDialect>` later replaced AI Studio byte-for-byte pass-through and reactive `routes/thought_sig.rs` `400` retry with proactive canonical normalization and `agyc:aistudio:v1:` thought-signature isolation (while `routes/thought_sig.rs` now sanitizes foreign `agyc:*` signatures on CloudCode generation ingress). Historical context below is preserved verbatim.
>
> **Update (2026-12):** [`ProviderId::CustomOpenAi`](../design/custom-openai-endpoints.md) later extended `CanonicalModelRef` with `endpoint_id: Option<String>` and the bijective `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` wire routing slug (requiring validated `endpoint_id`s without `--` or `~` so `split_once("--")` remains unambiguous and `"custom:<endpoint_id>"` attributes usage cleanly in `usage.db`).

---

## 1. Context

`agy-companion` routes Antigravity's `gemini-api://<slug>` model URLs through `/v1beta/models/<slug>:streamGenerateContent` (and `:generateContent`) across five backends: Google AI Studio (`gemini`), OpenAI Codex (`openai-codex`), Ollama Cloud (`ollama`), OpenRouter (`openrouter`), and OpenCode Go (`opencode-go`). Because providers were added incrementally, routing slugs and dispatch logic are inconsistent:

1. **Disjoint bare-ID heuristics & collision guards:** Google AI Studio (`gemini-4-neon`), OpenAI Codex (`gpt-6.2-sol`), and Ollama (`glm-5.3`, `gemma4:31b`) use bare model IDs and rely on overlapping family heuristics (`is_supported_gemini_model`, `is_codex_model`, `is_ollama_model`) plus cross-provider collision checks in [`crates/companion-core/src/models/mod.rs`](../../crates/companion-core/src/models/mod.rs) and a 5-way precedence ladder in [`crates/companion-proxy/src/routes/gemini.rs`](../../crates/companion-proxy/src/routes/gemini.rs).
2. **Provider-specific prefix workarounds:**
   - **OpenRouter** uses a strictly bijective `or--<escaped>[~e<effort>]` slug (`parse_openrouter_proxy_slug` in [`crates/companion-core/src/models/openrouter.rs`](../../crates/companion-core/src/models/openrouter.rs)) to avoid `/` path splitting and Go `url.Parse` port errors on `:free` tags.
   - **OpenCode Go** uses an ad-hoc `ocgo-<id>` prefix (`OPENCODE_GO_MODEL_PREFIX` in [`crates/companion-core/src/opencode_go/mod.rs`](../../crates/companion-core/src/opencode_go/mod.rs)) solely because its open-weight IDs (`glm-5.3`, `deepseek-v4.1-flash`, `kimi-k3`) collide with Ollama.
3. **Concrete codebase pitfalls discovered during audit:**
   - **`GeminiProvider` forwards `path_and_query` verbatim:** [`crates/companion-providers/src/gemini/mod.rs`](../../crates/companion-providers/src/gemini/mod.rs) sends the inbound `/v1beta/models/<slug>:<action>` path directly to `generativelanguage.googleapis.com`. Once `modelUrl` carries a provider-prefixed routing slug, `routes/gemini.rs` must rewrite the path to `/v1beta/models/<upstream_model>:<action>` before calling Google AI Studio, or upstream will return `404`.
   - **Latent Ollama `:` URL bug:** [`crates/companion-proxy/src/cloudcode/catalog.rs`](../../crates/companion-proxy/src/cloudcode/catalog.rs) currently emits raw `gemini-api://gemma4:31b` and `gemini-api://deepseek-v4.1-flash:1017`. In Go's `url.Parse`, `:` inside the `gemini-api://<host>` authority position is treated as a port delimiter — the exact failure mode that motivated `~c` escaping in [ADR 0002](0002-chat-completions-adapter-and-openrouter.md).
   - **Antigravity `groupedModels` key coupling:** Antigravity's native thinking-effort submenu requires `FetchAvailableModelsResponse.models` map keys to follow `<base_id>-<thinkingSuffix>` (literal `-`), while `modelUrl` (`gemini-api://<slug>`) is independent. Routing-slug effort suffixes (`~e<effort>`) must remain decoupled from `groupedModels` keys.
   - **OpenCode Go prefix leakage into `usage.db` and UI pricing:** All other providers store `(provider, bare_upstream_model)` in `usage_events` and `observed_models`. OpenCode Go is the only provider that persists its routing prefix (`ocgo-deepseek-v4.1-flash`) into `usage_events.model` ([`crates/companion-core/src/models/mod.rs`](../../crates/companion-core/src/models/mod.rs)), and [`ui/src/pricing.ts`](../../ui/src/pricing.ts) relies on `ocgo-` in `getModelListPrice(modelId)` because it does not accept `provider`.

Adding any future provider (e.g., Anthropic, Groq, Fireworks, vLLM, DeepSeek) should not require editing family heuristics or collision guards on existing providers.

---

## 2. Decisions

### 2.1 Internal Canonical Types (`crates/companion-core/src/models/routing/`)

Separate **wire routing slug**, **canonical `(provider, upstream_model)`**, and **thinking/effort suffix** into explicit types in a new `companion-core` module:

- **`ProviderId`**: Exhaustive enum (`Gemini`, `OpenAiCodex`, `Ollama`, `OpenRouter`, `OpenCodeGo`) providing:
  - Stable wire prefix code (`"gemini"`, `"codex"`, `"ollama"`, `"or"`, `"ocgo"`).
  - Canonical `usage.db` / stats provider string (`"gemini"`, `"openai-codex"`, `"ollama"`, `"openrouter"`, `"opencode-go"`).
- **`CanonicalModelRef`**: `{ provider: ProviderId, upstream_model: String }` — the provider-scoped canonical model identity, directly reusable by future cross-provider routing features.
- **`RoutingEffort`**: Unified effort enum (`Off`, `On`, `Minimal`, `Low`, `Medium`, `High`, `XHigh`, `Max`).
- **`RoutedModel`**: `{ target: CanonicalModelRef, effort: Option<RoutingEffort> }` — the decoded wire payload returned by `parse_routing_slug()`.

### 2.2 Wire Slug Format: Generalized Bijective `~`-Escaped Slug (Option A)

We select **Option A (`<provider_code>--<escaped_upstream>[~e<effort>]`)**, generalizing the bijective `or--` grammar already proven in production for OpenRouter.

| Option | Wire Format | Examples | Assessment |
| --- | --- | --- | --- |
| **A. Generalized `~`-Escaped Slug (Selected)** | `<provider_code>--<escaped_upstream>[~e<effort>]` | `gemini--gemini-4-neon`<br>`codex--gpt-6.2-sol`<br>`ollama--gemma4~c31b`<br>`or--anthropic~sclaude-opus-5.5~ehigh`<br>`ocgo--deepseek-v4.1-flash~emax` | **Selected.** OpenRouter (`or--`) is already 100% canonical (zero churn); disjoint from legacy `ocgo-<id>` (`--` vs `-`); human-readable in logs and `models --json`; strictly bijective and RFC 3986 `reg-name` / Go `url.Parse` safe; adding a provider requires zero collision checks. |
| **B. Top-Level `agy--` Namespace** | `agy--<provider_code>--<escaped_upstream>[~e<effort>]` | `agy--gemini--gemini-4-neon`<br>`agy--or--anthropic~sclaude-opus-5.5~ehigh` | **Rejected.** Adds 5 bytes to every slug and turns existing `or--` slugs into legacy syntax instead of unifying on them. |
| **C. Opaque Base64url Slug** | `v1--<provider_code>--<base64url(upstream)>[--<effort>]` | `v1--ollama--Z2VtbWE0OjMxYg` | **Rejected.** Unreadable in logs, `models --json`, and diagnostics; inflates slug length by ~33%; breaks `or--` continuity. |

#### Grammar & Bijectivity Rules

1. **Provider codes:** `gemini`, `codex`, `ollama`, `or`, `ocgo`. Separated from the encoded upstream ID by `--`.
2. **Allowed wire alphabet:** Strictly RFC 3986 `reg-name` / Go `url.Parse` safe `[a-zA-Z0-9._~-]`, case-preserving, single-segment (no `/`, `:`, `?`, `#`, `\`, `%`, `;`, whitespace, or `..`).
3. **Bijective escaping on `<upstream_model>`:**
   - `~` → `~0`
   - `/` → `~s`
   - `:` → `~c`
   - All other allowed characters pass through verbatim.
4. **Optional effort suffix:** `~e<effort>` where `<effort>` ∈ `{off, on, minimal, low, medium, high, xhigh, max}`. Because `~` in the escaped body is followed exclusively by `{0, s, c}` and `e ∉ {0, s, c}`, `~e` can appear at most once and decoding is strictly bijective even if an upstream model ID ends in `-high` or `-max` (e.g., `ocgo--qwen4-max` vs `ocgo--deepseek-v4.1-flash~emax`).
5. **Examples across all 5 providers:**
   - Google AI Studio: `gemini-4-neon` (`high`) → `gemini--gemini-4-neon~ehigh` (or `gemini--gemini-4-neon` without effort)
   - OpenAI Codex: `gpt-6.2-sol` (`xhigh`) → `codex--gpt-6.2-sol~exhigh`
   - Ollama Cloud: `gemma4:31b` (`on`) → `ollama--gemma4~c31b~eon` (fixes raw `:` in URL authority)
   - OpenRouter: `anthropic/claude-opus-5.5` (`high`) → `or--anthropic~sclaude-opus-5.5~ehigh` (unchanged from ADR 0002)
   - OpenCode Go: `deepseek-v4.1-flash` (`max`) → `ocgo--deepseek-v4.1-flash~emax`

### 2.3 Single Parse Boundary & Provider Isolation

Inbound `/v1beta/models/<slug>:<action>` requests are parsed **once** at the proxy boundary (`routes/gemini.rs`) via `parse_routing_slug(&slug)`:

```mermaid
flowchart LR
    In["Inbound /v1beta/models/&lt;slug&gt;:&lt;action&gt;"] --> Split{"Matches '&lt;known_code&gt;--'?"}
    Split -->|"Yes (Canonical)"| Decode["Bijective decode<br/>(ProviderId, upstream_model, Option&lt;RoutingEffort&gt;)"]
    Split -->|"No (Legacy fallback)"| Legacy["parse_legacy_slug():<br/>ocgo-* | bare Gemini | Ollama | Codex"]
    Decode --> Dispatch["Exhaustive match on ProviderId"]
    Legacy --> Dispatch
    Dispatch --> Upstream["Provider receives clean upstream_model + effort<br/>(Gemini rewrites path to /v1beta/models/&lt;upstream&gt;:&lt;action&gt;)"]
    Dispatch --> Usage["UsageTeeStream records (provider, upstream_model)"]
```

- **Exhaustive dispatch:** `routes/gemini.rs` replaces its 5-way `is_openrouter` / `is_gemini` / `is_opencode_go` / `is_ollama` / `is_codex` boolean ladder with an exhaustive `match routed.target.provider`.
- **Gemini AI Studio path rewrite:** When dispatching to `ProviderId::Gemini`, `routes/gemini.rs` rewrites `/v1beta/models/<slug>:<action>` to `/v1beta/models/<upstream_model>:<action>` (preserving query parameters such as `?alt=sse`) before calling `GeminiProvider::forward_gemini`.
- **Catalog & `ls_collector`:** `cloudcode/catalog.rs` emits `modelUrl: "gemini-api://<routing_slug>"` for all 5 providers while keeping `groupedModels` keys and `MODEL_PLACEHOLDER_M*` slot tables unchanged. `ls_collector/catalog.rs` decodes `model_url` via `parse_routing_slug()` first, falling back to legacy heuristics only for pre-upgrade or direct entries.

### 2.4 Zero Stored-Data Migration & Non-Breaking Compatibility

This change is **strictly non-breaking** and performs **zero stored-data migrations**:

| Surface | Stored / In-Flight Format | Behavior After Rollout | Migration Needed? |
| --- | --- | --- | --- |
| **`config.json`** | Per-provider sections storing bare upstream IDs | Unchanged; validated per provider section | **None** |
| **`usage.db` (`v4`) & `openrouter-quota.db`** | `(provider, upstream_model)` (plus historical `ocgo-*` for OpenCode Go) | New OpenCode Go writes record bare `upstream_model` with `provider = "opencode-go"`. Existing DB rows stay untouched on disk; read/query paths normalize `ocgo-` when `provider = 'opencode-go'` so historical and new rows merge seamlessly. | **None** |
| **UI Pricing ([`ui/src/pricing.ts`](../../ui/src/pricing.ts))** | `getModelListPrice(modelId)` | Add optional `provider?: string` (`getModelListPrice(modelId, provider)`) so `provider === "opencode-go"` resolves directly without needing `ocgo-` (while still accepting `ocgo-` for legacy callers). | **None** |
| **Antigravity chat history / slots** | `MODEL_PLACEHOLDER_M334..M399`, `M700..M799`, `M800..M899` | Slot tables in `slots.rs` and `groupedModels` keys remain unchanged; existing conversations never shift models. | **None** |
| **Open Antigravity sessions & `models --json` snippets** | Legacy `gemini-4-neon`, `gpt-6.2-sol`, `gemma4:31b`, `or--...`, `ocgo-...` | Accepted indefinitely via `parse_legacy_slug()`. | **None** |
| **Direct `GOOGLE_GEMINI_BASE_URL` / `agy` CLI callers** | Bare model IDs (`/v1beta/models/gemini-4-neon:streamGenerateContent`) | Accepted indefinitely via `parse_legacy_slug()`. | **None** |
| **Downgrade / rollback** | No on-disk schema or config changes | Downgrading `agy-companion` leaves all stored data intact (open Antigravity sessions only need `⌘Q` reopen to refresh cached `modelUrl`s). | **None** |

### 2.5 Charter & Security Alignment ([`docs/CHARTER.md`](../CHARTER.md) & `S1`–`S9`)

- **`C1` / `S9` (Zero prompt/response retention):** Routing slugs and `CanonicalModelRef` carry only provider/model identifiers and effort enum values — never prompt, completion, or conversation text.
- **`C4` (No unsolicited host-config mutation):** `agy-companion` never edits `~/.gemini/config/config.json` automatically; legacy pasted `models --json` snippets continue routing.
- **`C5` / `S3` / `S7` (Fail-closed path & slug validation):** `parse_routing_slug()` enforces strict printable ASCII (`0x21..=0x7E`), bounded length, no `..`, `/`, `\`, `?`, `#`, `%`, or `;`, and rejects unknown `~` escape sequences or duplicate `~e` suffixes before any upstream URL is constructed.

---

## 3. Incremental Rollout Plan

1. **PR #304 (ADR 0003):** `docs/decisions/0003-canonical-model-routing-slug.md` + `docs/README.md` index entry.
2. **PR #305 (`companion-core` codec):** Add `crates/companion-core/src/models/routing/` (`mod.rs` + sibling `tests.rs`) exporting `ProviderId`, `CanonicalModelRef`, `RoutingEffort`, `RoutedModel`, `RoutingSlugError`, `encode_routing_slug`, `try_encode_routing_slug`, `parse_routing_slug`, and `parse_legacy_slug` with bijectivity, fail-closed validation, and legacy-compat unit tests (delegating `openrouter.rs` slug helpers cleanly).
3. **PR #306 (`companion-proxy` dispatch & `companion-providers` boundary):** Switch `routes/gemini.rs` to `parse_routing_slug()` + exhaustive `match ProviderId`, rewrite `/v1beta/models/<upstream_model>:<action>` for `GeminiProvider` (initial + `thought_sig` retry), and consume decoded `(upstream_model, effort)` across all 5 provider adapters while preserving legacy path compatibility for direct callers/tests.
4. **PR #307 (catalog injection, `ls_collector`, CLI, & OpenCode Go alignment):** Emit canonical `gemini-api://<routing_slug>` URLs in `cloudcode/catalog.rs` (keeping `slots.rs` and `groupedModels` keys untouched), decode `model_url` via `parse_routing_slug()` first in `ls_collector/catalog.rs`, emit canonical routing slugs in `companion-cli/src/models.rs`, record bare `upstream_model` for OpenCode Go in `usage.db` (`v4`) and `ProxyStats` with zero-migration read-side `ocgo-` normalization, and add canonical slug decoding + optional `provider` to `ui/src/pricing.ts`.
5. **PR 5 (cleanup & docs sync):** Scope bare-ID cross-provider heuristics inside `parse_legacy_slug()` / `Config::validate()`, unify `canonicalize_model_id_step` via `parse_routing_slug()`, and align `docs/design/` + `crates/*/README.md` with `CanonicalModelRef`.
