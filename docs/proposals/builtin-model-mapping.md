---
status: proposed
last_verified: 2026-12-04
---

# Antigravity Built-in Model Mapping

> **Status:** Proposed (Design Proposal — Ready for Implementation)  
> **Scope:** Proxy-side mapping rules from Antigravity built-in base models (including `/teamwork` sub-agents and internal background calls) to configured providers (`antigravity`, `gemini`, `openai-codex`, `ollama`) with optional per-rule target thinking level / reasoning effort overrides (`target_thinking_level`), CloudCode envelope & thinking translation with S3 credential isolation, `HotReloadProvider` zero-restart updates, `usage.db` target attribution with `response_id` reconciliation, cross-process built-in model discovery (`SettingsSnapshot`), and Aux Panel `Settings` tab UX (`docs/proposals/builtin-model-mapping-mock.html`).  
> **Non-Goals:** Per-caller/skill rule scoping (CloudCode payloads do not reliably carry agent-skill identity); per-source-thinking-level mapping rules (source matching is strictly by canonical base built-in model ID); dynamically rewriting `fetchAvailableModels` capability flags per mapping rule (deferred—requires Antigravity catalog refresh/reopen); automatic silent failover to built-in Antigravity on upstream `429`/`5xx` errors; introducing new providers. *(Note: `USAGE_DB_SCHEMA_VERSION` stays `4` unless the optional `mapped_from_model` column is persisted in `usage_events`, in which case it either bumps cleanly to `5` or guards read-only `SELECT`s via `PRAGMA table_info(usage_events)` — see §5.1.)*

---

## 1. Problem Statement

Multi-agent skills such as `/teamwork` and Antigravity's internal workflows hardcode built-in Antigravity model IDs (for example `gemini-4-hydrogen` / `Gemini 4 Hydrogen`, `gemini-4-neon` / `Gemini 4 Neon`, and `gemini-3.5-flash-lite`) rather than selecting user-added `companion/*` (`gemini-api://`) models from the picker.

Today in `agy-companion`:

1. **Two disjoint routing paths exist:**
   - User-selected companion models (`companion/<id>`, slots `MODEL_PLACEHOLDER_M334..=M399`) carry `modelUrl: "gemini-api://<raw_id>"` (`crates/companion-proxy/src/cloudcode/catalog.rs`), causing Antigravity to send Gemini-format requests to `GOOGLE_GEMINI_BASE_URL` (`/v1beta/models/<id>:streamGenerateContent?alt=sse`, handled by `routes/gemini.rs`).
   - Built-in Antigravity models lack `gemini-api://` and route to `CLOUD_CODE_URL` (`/v1internal:streamGenerateContent` or `/v1internal:generateContent`, handled by `routes/cloudcode.rs`) wrapped in CloudCode envelopes:
     - Request: `{"model": "<id>", "request": {"sessionId": "...", "contents": [...], ...}}`
     - Response (SSE & unary): `{"response": {"candidates": [...], "usageMetadata": {...}, "responseId": "..."}}`
2. **Hardcoded sub-agent calls bypass configured providers:** Even when a user has configured **Google AI Studio**, signed in to **OpenAI Codex**, or added an **Ollama** key, a `/teamwork` run still dispatches hundreds of sub-agent calls to Antigravity built-in models (`Gemini 4 Hydrogen`, `Gemini 4 Neon`, `gemini-3.5-flash-lite`)—consuming Antigravity quota and preventing users from steering sub-agent traffic to their preferred provider or lower-cost model.
3. **Uncatalogued built-in IDs:** Internal/background models such as `gemini-3.5-flash-lite` never appear in `fetchAvailableModels` or `lookup_static_placeholder` (`crates/companion-core/src/models/mod.rs`), so they can only be discovered from live `usage.db` telemetry (`observed_models` / `usage_events`) or entered as custom IDs.
4. **Heterogeneous thinking / reasoning capabilities across target models:** Built-in requests arrive with CloudCode `generationConfig.thinkingConfig` (`thinkingLevel` string/numeric enum, `thinkingBudget`, `includeThoughts`) and/or variant suffixes (`gemini-4-hydrogen-xhigh`, `gemini-3.5-flash-lite` `minimal` / `budget: 0`), while target models vary widely (`low..xhigh` vs `low..high` on Gemini; `off..xhigh` vs `off..high` on Codex; `None` / `Bool` / 3–4 discrete `Levels` with `allow_disable: true|false` on Ollama). Forwarding un-clamped incoming thinking settings causes upstream `400` rejections (e.g., `XHIGH` on `gemini-4-carbon` or `gpt-6.1-terra`, `MINIMAL` on Gemini 4), and users also need an optional way to override thinking effort per rule (e.g., pinning a fast sub-agent route to `low`, `high`, or `off`) without having to create separate mapping rules for every source thinking level.

**Goal:** Let users define explicit, hot-reloaded mapping rules (`source_model -> (target_provider, target_model, target_thinking_level?)`) in the Aux Panel **Settings** tab—matching **strictly by canonical base built-in model ID** (`try_canonicalize_model_id`) so one rule handles all incoming thinking levels/budgets/suffixes—so built-in CloudCode generation requests are transparently redirected in `companion-proxy` with capability-safe thinking translation or override, billed/attributed accurately in **Monitor** and **Usage & Costs**, and take effect immediately on the next request without restarting Antigravity.

---

## 2. Design Options & Trade-offs

| Decision | Options Considered | Trade-offs | Recommendation |
| --- | --- | --- | --- |
| **1. Where to rewrite built-in calls** | **A. Proxy-side `/v1internal:*` interception (`routes/cloudcode.rs`)**<br>B. Rewriting `fetchAvailableModels` `modelUrl`s in `cloudcode/catalog.rs` | **Option A:** Works for *all* built-in calls including hidden/internal sub-agent IDs (`gemini-3.5-flash-lite`) absent from `fetchAvailableModels`; hot-reloads in 1 request via `HotReloadProvider` (`0` Antigravity restarts); keeps Antigravity's native picker clean.<br>**Option B:** Cannot touch models omitted from `fetchAvailableModels`; requires catalog refresh or `⌘Q` reopen on every edit; breaks picker capability assumptions if `modelUrl` mutates mid-session. | **Option A** — intercept in `routes/cloudcode.rs` before `forward_raw`. |
| **2. Unconfigured target provider** | **A. Fail closed (`401` JSON error)**<br>B. Silent fallback to built-in Antigravity | **Option A:** Honors explicit user routing intent (never silently burns Antigravity quota or sends prompts to an unintended backend if Codex OAuth expires or Ollama/Gemini key is cleared); pairs with an amber warning badge in Settings and instant `ui-switch` pause.<br>**Option B:** Keeps sub-agents running, but silently violates routing expectations and hides broken credentials. | **Option A (Fail closed)** for enabled rules, with 1-click pause `ui-switch` + prominent Settings warning when target auth is missing. |
| **3. Route scope (`/v1internal:*` vs `/v1beta/models/*`)** | **A. `/v1internal:*GenerateContent` only**<br>B. Also apply mappings on `/v1beta/models/*` | **Option A:** Cleanly separates built-in CloudCode traffic from explicit `companion/*` / `gemini-api://` selections and avoids recursive mapping loops (e.g., mapping `gemini-4-hydrogen -> gemini:gemini-4-carbon` while still letting users explicitly pick `Gemini 4 Hydrogen (AI Studio)` in Antigravity).<br>**Option B:** Allows mapping `agy` CLI `modelProvider: "gemini"` built-in calls, but risks shadowing `Gemini 4 Hydrogen (AI Studio)` unless restricted to unsupported built-in IDs. | **Option A (`/v1internal:*` only)** for v1; keep `/v1beta/models/*` strictly non-mapped so explicit `(AI Studio)` selections stay deterministic and loop-free. |
| **4. Source matching granularity & effort suffix handling** | **A. Base-model-only `source_model` matching (`try_canonicalize_model_id`)**<br>B. Separate rules per `(source_model, source_thinking_level)` | **Option A:** Canonicalizing `gemini-4-hydrogen-high` / `gemini-4-hydrogen-tiered-xhigh` / `MODEL_PLACEHOLDER_M530` yields one canonical base `gemini-4-hydrogen`, so a single rule covers *all* incoming thinking levels, budgets, and suffixes without rule explosion. Cross-provider URLs stay at base `rule.target_model` (never appending `-high`/`-on`, which break `GeminiProvider`, `CodexProvider`, and `OllamaProvider`'s `find_curated_ollama_model`), while same-provider `antigravity -> antigravity` updates/preserves effort suffixes only on variant-capable targets.<br>**Option B:** Forces users to create 3–4 duplicate rules for `low`/`medium`/`high`/`xhigh` per built-in model and still fails when callers send `thinkingConfig` on an unsuffixed base ID. | **Option A** — match strictly by canonical base `source_model`; keep cross-provider target URLs free of effort suffixes; translate/clamp or override thinking via Step A/B (§3.2). |
| **5. Target thinking level configuration** | **A. `Option<TargetThinkingLevel>` (`None` = Match incoming with safe clamping; `Some(level)` = capability-validated explicit override)**<br>B. Pass-through only (no per-rule control)<br>C. Required explicit thinking level per rule | **Option A:** Zero-config default (`None` = `"Match incoming (auto)"`) preserves caller intent while safely clamping unsupported levels (e.g., `XHIGH -> HIGH` on `gemini-4-carbon` / `gpt-6.1-terra`, `MINIMAL/OFF -> LOW` on AI Studio Gemini 4) to prevent `400` errors, while `Some(level)` lets users pin exact effort (`Off`, `On`, `Low`, `Medium`, `High`, `Xhigh`, `Max`) constrained strictly to `(target_provider, target_model)` capabilities.<br>**Option B:** Leaves users unable to dial down expensive `XHigh` sub-agents or disable thinking on `Bool`/`Codex` targets.<br>**Option C:** Forces extra configuration and breaks caller-chosen low/high differentiation when unnecessary. | **Option A** — `target_thinking_level: Option<TargetThinkingLevel>` (`None` by default, clamped to target capabilities; explicit overrides validated per `(provider, model)`). |

---

## 3. Architecture & Request Data Flow

### 3.1 High-Level Routing Flow

```mermaid
flowchart TD
    Req["POST /v1internal:streamGenerateContent or :generateContent<br/>(routes/cloudcode.rs)"] --> Probe["Extract model from path/body<br/>+ resolve MODEL_PLACEHOLDER_M*<br/>+ canonicalize base ID & effort suffix"]
    Probe --> Lookup{"Enabled rule in<br/>active.model_mappings?"}

    Lookup -->|"No (unmapped)"| Pass["S4 Byte-for-Byte Pass-Through<br/>active.cloudcode.forward_raw"]
    Pass --> TeeBuiltIn["UsageTeeStream<br/>provider='antigravity', source='builtin'"]

    Lookup -->|"Yes: target = antigravity"| SameProv["Rewrite JSON body['model'] (+ /models/&lt;m&gt;: path)<br/>Apply target thinking policy (Gemini-shaped only);<br/>active.cloudcode.forward_raw"]
    SameProv --> TeeTargetBuiltIn["UsageTeeStream<br/>provider='antigravity', source='builtin'<br/>model=target_model + target display_name"]

    Lookup -->|"Yes: target = gemini | openai-codex | ollama"| Guard{"Has body['request']['contents']<br/>array (Gemini shape)?"}
    Guard -->|"No (e.g. Vertex Claude/OpenAI)"| ErrShape["400 Bad Request<br/>Cannot map non-Gemini CloudCode payload"]
    Guard -->|"Yes"| Unwrap["Extract session_ctx from original body;<br/>Unwrap body['request'] (allowlist GenerateContentRequest keys);<br/>Step A/B Thinking Policy: clamp Match incoming or apply target_thinking_level;<br/>Keep URL at rule.target_model; api_key_override = None (S3)"]

    Unwrap --> TargetExec{"Target Provider<br/>Dispatch"}
    TargetExec -->|"gemini"| Gem["GeminiProvider::forward_gemini<br/>(+ Tier 2 thoughtSignature healing)"]
    TargetExec -->|"openai-codex"| Codex["CodexProvider::forward_gemini<br/>(Gemini ↔ Codex Responses)"]
    TargetExec -->|"ollama"| Ollama["OllamaProvider::forward_gemini<br/>(Gemini ↔ Ollama /api/chat)"]

    Gem --> Rewrap["Re-wrap 2xx uncompressed response (S4)<br/>Event-buffered SSE: wrap non-error data JSON as {&quot;response&quot;: ...}<br/>Unary: {&quot;response&quot;: ...}"]
    Codex --> Rewrap
    Ollama --> Rewrap

    Rewrap --> TeeProxy["UsageTeeStream<br/>provider=target, source='proxy',<br/>model=target_model + target display_name"]
```

### 3.2 Step-by-Step Execution in `crates/companion-proxy/src/routes/cloudcode.rs`

#### Step 1: Source Model Extraction, Placeholder Resolution & Canonicalization (Base-Model-Only Matching)
1. On `POST` matching `is_builtin_generation_path(path_only)` (`/v1internal:streamGenerateContent`, `/v1internal:generateContent`, or `/v1internal/*:{streamGenerateContent|generateContent}`):
   - Extract the raw model token from `/models/<candidate>:` in `path_only` if present, otherwise from `BuiltinModelProbe.model` in the JSON body.
   - If the token is a placeholder enum (`MODEL_PLACEHOLDER_M*` or bare integer), normalize it via `normalize_placeholder_enum_key` and resolve it via `state.upstream_catalog()` first, then `companion_core::lookup_static_placeholder(&raw)`.
   - Extract any trailing thinking/effort suffix (`-low`, `-medium`, `-high`, `-xhigh`, `-max`, `-on`, `-off`) before calling `companion_core::try_canonicalize_model_id(&raw)` (stripping prefixes such as `models/`, `-tiered`, date stamps), and ASCII-lowercase non-placeholder IDs (`normalize_source_model_key`) to obtain the canonical base ID `source_canonical`.
2. **Strict base-model matching:** Look up `source_canonical` in `active.model_mappings` (matching only rules where `rule.enabled == true`). Because rules are keyed strictly by canonical base built-in model ID, **one rule matches all incoming thinking levels, budgets, and variant suffixes** (`gemini-4-hydrogen`, `gemini-4-hydrogen-low`, `gemini-4-hydrogen-xhigh`, `MODEL_PLACEHOLDER_M530`, etc.) without creating per-level rules. If no match is found and the inbound token was a `MODEL_PLACEHOLDER_M*` / numeric enum resolved dynamically via `upstream_catalog()` (absent from `lookup_static_placeholder`), also check `active.model_mappings` against the normalized `MODEL_PLACEHOLDER_M*` key so dynamic placeholders saved prior to catalog sync still match deterministically.
3. **Zero-regression S4 fast path (unmapped):** If no enabled rule matches (or `active.model_mappings` is empty), skip any JSON mutation and forward the exact original `body_bytes` through `active.cloudcode.forward_raw` identically to today.

#### Step 2: Same-Provider Rewrite (`target_provider == Antigravity`)
When a built-in model maps to another built-in model (e.g., `gemini-4-hydrogen -> antigravity:gemini-4-neon`):
1. Parse `body_bytes` as `serde_json::Value`.
2. Determine if the payload is **Gemini-shaped** (`obj.get("request").and_then(|r| r.get("contents")).is_some_and(Value::is_array)`).
   - **Non-Gemini payload guard (`claude-opus-5-5`, `claude-sonnet-5-5`, Vertex OpenAI):** Never inject or mutate `generationConfig.thinkingConfig` on non-Gemini payloads—that would corrupt Anthropic (`thinking: { type, budget_tokens }` / `output_config`) or OpenAI-shaped CloudCode JSON. If `rule.target_thinking_level` is `Some(_)` and the payload is non-Gemini, leave the payload body untouched (skipping `thinkingConfig` injection) and rewrite only `obj["model"]` (plus path `/models/<m>:` if present).
   - **Gemini-shaped payloads:** Promote/merge any `request.generation_config` (including `thinking_config` → `thinkingConfig`) into `request.generationConfig` and remove `generation_config`, then apply Step A / Step B thinking policy (§3.3) to `obj["request"]["generationConfig"]["thinkingConfig"]` (respecting the target Antigravity model's supported Gemini levels, e.g. clamping `Off`/`Minimal` → `"LOW"` on Gemini 4 / 3.8 targets and `XHIGH` → `"HIGH"` on `gemini-4-carbon`/`argon`/`3.8-flash`).
3. Compute `effective_target_model`:
   - If `rule.target_thinking_level` is `Some(level)` (and target supports CloudCode effort variants, e.g. Gemini 4+ family or `upstream_catalog()` variants), apply the corresponding `-<level>` suffix (`-low`/`-medium`/`-high`/`-xhigh`) when `rule.target_model` has no explicit effort suffix.
   - If `rule.target_thinking_level` is `None` (`Match incoming`), preserve the extracted source effort suffix (clamped if needed, e.g. `-xhigh` → `-high` on `gemini-4-carbon`) **only** when `rule.target_model` has no explicit effort suffix **and** the target supports CloudCode effort variants (**never** append effort suffixes to non-variant targets like `claude-*` or `gemini-3.5-flash-lite`, which would 404 upstream).
4. Set top-level `obj["model"] = Value::String(effective_target_model.clone())`, rewrite `/models/<old>:` in `path_and_query` if present, forward via `active.cloudcode.forward_raw`, and attach `UsageTeeStream` with `UsageOrigin::AntigravityBuiltin` and `model = companion_core::canonicalize_model_id(&effective_target_model)`.

#### Step 3: Cross-Provider Translation (`target_provider` in `{Gemini, OpenaiCodex, Ollama}`)
1. **Non-Gemini Payload Guard:**
   - Antigravity's built-in picker includes non-Gemini models (`claude-opus-5-5`, `claude-sonnet-5-5`, Vertex OpenAI). Before cross-provider unwrapping, parse `body_bytes` and verify:
     - Top-level value is a JSON object containing `"request"` as a JSON object;
     - `body["request"]` contains `"contents"` as a JSON array (`is_array()`).
   - If `"contents"` is missing or not an array (for instance an Anthropic `messages` or OpenAI `input` payload), **fail closed with `400 Bad Request`** (`"cannot map non-Gemini CloudCode payload for '<source>' to '<provider>'"`) rather than forwarding malformed JSON upstream.
2. **Session Context Extraction Before Unwrap:**
   - Run `crate::session::extract_request_session_context(&body_bytes)` on the original CloudCode body first so `request.sessionId` / `request.session_id` / `conversation_id` / `project` are captured for `usage.db` attribution and Codex `prompt_cache_key`.
3. **CloudCode Envelope Unwrapping & Allowlist Field Filtering:**
   - Extract `inner_req = body["request"]` into a mutable JSON object.
   - For AI Studio (`target_provider == Gemini`), Google's strict proto3 JSON decoder at `generativelanguage.googleapis.com` rejects *any* unknown CloudCode-internal field inside `request` (not just `sessionId`/`session_id`, e.g. `labels`, `traceConfig`, Vertex-specific metadata) with `400 INVALID_ARGUMENT`. Filter `inner_req` using an **explicit allowlist** of standard `GenerateContentRequest` keys:
     - `contents`, `systemInstruction` / `system_instruction`, `tools`, `toolConfig` / `tool_config`, `generationConfig` / `generation_config`, `safetySettings` / `safety_settings`, `cachedContent` / `cached_content`.
   - Applying this same allowlist uniformly across all cross-provider unwraps (`Gemini`, `OpenaiCodex`, `Ollama`) after Step 3.2 `extract_request_session_context` is safe because `CodexProvider` and `OllamaProvider` consume strictly those `GenerateContentRequest` fields.
4. **Target Path & Thinking Level Translation (No Suffixes in Cross-Provider URLs):**
   - Determine action (`streamGenerateContent` vs `generateContent`) and query (`?alt=sse` for streaming) from `path_and_query`.
   - **Always keep the target path at `/v1beta/models/{rule.target_model}:{action}{query}`** (never append `-low`/`-medium`/`-high`/`-xhigh`/`-on`/`-off` to `rule.target_model`).
     - `GeminiProvider` forwards `req.path_and_query` verbatim (`generativelanguage.googleapis.com` 404s on `-high` slugs).
     - `CodexProvider::forward_gemini` forwards `{model}` verbatim into OpenAI Responses `"model"` and reads thinking effort solely from `generationConfig.thinkingConfig` (`codex/translate.rs:915-955`).
     - `OllamaProvider::forward_gemini` calls `find_curated_ollama_model(model)` inside `extract_ollama_think_value` (`ollama/translate.rs:799-805`) and forwards `{model}` verbatim to `/api/chat`; appending `-high` or `-on` causes `find_curated_ollama_model` to return `None` (silently disabling thinking) and sends an invalid tag upstream.
   - Promote/merge any top-level snake-case `generation_config` (including nested `thinking_config` → `thinkingConfig`, preserving existing camelCase `generationConfig` keys when both exist) into `generationConfig` and remove `generation_config` (plus any `thinking_config` alias inside `generationConfig`) **before** applying **Step A / Step B Thinking Level Policy** (§3.3 below) to `inner_req["generationConfig"]["thinkingConfig"]`, avoiding silent parameter drops (e.g., `temperature`) on Codex/Ollama and duplicate-key `400` rejections on AI Studio.
5. **S3 Credential Isolation & Provider Dispatch (`routes/gemini.rs` parity):**
   - Resolve the target `Arc<dyn ProviderAdapter>` and `UsageOrigin` identically to `routes/gemini.rs:86-104, 120-160`:
     - `Gemini`: delegate directly to `Arc::clone(&active.provider).forward_gemini(forward_req)` with **`api_key_override: None`** (do **not** pre-reject on `!active.has_configured_api_key`, because `GeminiProvider` resolves `GEMINI_API_KEY` env-var fallback internally). Map `ProviderError::MissingApiKey` → `401 Unauthorized` (`"missing Gemini API key: configure it in Antigravity Companion settings (auth/gemini.json) or set GEMINI_API_KEY"`).
     - `OpenaiCodex`: require `active.codex_provider.as_ref()` (return `401 Unauthorized` if `None`, then delegate with `api_key_override: None`).
     - `Ollama`: require `active.ollama_provider.as_ref()` (return `401 Unauthorized` if `None`, then delegate with `api_key_override: None`).
   - Map `ProviderError::NotAuthenticated` / `AuthExpired` → `401 Unauthorized`, `ProviderError::InvalidRequest` / `InvalidPath` → `400 Bad Request`, etc., matching `routes/gemini.rs`.
   - Inbound CloudCode `Authorization: Bearer` tokens, `x-goog-user-project`, and `cookie` headers are **never** forwarded to `GeminiProvider`, `CodexProvider`, or `OllamaProvider` (S3).
6. **Tier 2 `thoughtSignature` Healing for Google AI Studio (`target_provider == Gemini`):**
   - Built-in CloudCode transcripts carry Vertex/CloudCode `thoughtSignature` bytes that AI Studio rejects with `400 INVALID_THOUGHT_SIGNATURE`.
   - Reuse the exact Tier 2 self-healing helper (`routes/thought_sig.rs`: `body_contains_thought_signature`, `body_contains_function_call`, `sniff_error_prefix`, `is_invalid_thought_signature_error || is_missing_thought_signature_error`, `heal_thought_signatures_for_retry`) on the unwrapped `inner_req` bytes (retry once with `api_key_override: None`).
   - *(Note: When [Cross-Provider Per-Turn Provenance (#201)](https://github.com/Jacksunwei/agy-companion/issues/201) lands, mapped CloudCode → AI Studio calls will share its Tier 1 `ProvenanceCache` automatically, eliminating the first-turn `400` RTT.)*
7. **CloudCode Response Re-Wrapping (`{"response": ...}`, Uncompressed S4):**
   - Because `GeminiProvider`, `CodexProvider`, and `OllamaProvider` use zero-compression `reqwest` (`S4`), upstream responses arrive uncompressed.
   - **Gate wrapping strictly on `upstream.status.is_success()`:** Non-2xx upstream HTTP responses (`4xx`/`5xx`) pass status and body through **unwrapped** with `UsageTeeStream` error-safe handling (never wrapping error bodies as `{"response": ...}`).
   - On `2xx` responses, wrap the upstream stream with a lightweight CloudCode envelope adapter before `UsageTeeStream` (or pass unwrapped bytes into `UsageCollector` and wrap outbound bytes):
     - **SSE (`text/event-stream`):** Buffer **event-by-event** up to the blank-line SSE boundary (`\n\n` or `\r\n\r\n`) using the CRLF/line-framing rules of `crates/companion-proxy/src/sse.rs` bounded by `DEFAULT_MAX_SSE_EVENT_BYTES` (`2 MiB`, matching `sse.rs:3`) so multi-line `data:` JSON frames assemble cleanly without unbounded memory growth:
       - Pass `[DONE]`, SSE comment lines (`:...`), non-`data:` fields (`event:`, `id:`, `retry:`), and empty keepalives through unchanged.
       - Parse assembled `data: <json>` payload:
         - If the parsed JSON object has a top-level `"error"` key (e.g., `CodexSseTranslator` `response.failed`/`error` frames at `codex/translate.rs:1995-2012` or `NdjsonToGeminiSseStream` `sanitized_502_sse_error_frame` at `ollama/ndjson.rs:244-250`, both emitted over HTTP `200 text/event-stream`), pass `data: <json>\n\n` through **unwrapped**.
         - If the parsed JSON object already has a top-level `"response"` key, pass it through **unwrapped** (idempotency guard).
         - Otherwise emit `data: {"response":<json>}\n\n` (preserving `responseId`, `candidates`, `usageMetadata`, `finishReason` verbatim).
     - **Unary (`application/json`):** Parse bounded JSON (`DEFAULT_MAX_JSON_TEE_BYTES` = `8 MiB`): if it is an array of chunks, emit a JSON array of `{"response":<chunk>}` objects; if it is a top-level `{"error": ...}` or already `{"response": ...}`, pass through unwrapped; otherwise emit `{"response":<raw_json>}`.
   - Emit `Content-Type: text/event-stream` / `application/json`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, and omit `Content-Encoding` (since re-wrapped bytes are uncompressed).
   - Note: `UsageCollector` / `GeminiUsageMetadata::extract_from_object` already handles both unwrapped `{...}` and `{"response": {...}}` payloads!

### 3.3 Target Thinking Level Extraction, Clamping & Override Policy

Every mapped rule carries `target_thinking_level: Option<TargetThinkingLevel>` (`None` = `"Match incoming (auto)"`, `Some(level)` = explicit override). Before provider dispatch, `routes/cloudcode.rs` executes two deterministic steps (and relies on `codex/translate.rs` + `ollama/translate.rs` fixes so direct and mapped paths agree):

#### Step A: Extract Incoming Thinking Intent (`target_thinking_level == None`)
1. Inspect `inner_req["generationConfig"]["thinkingConfig"]` (supporting camelCase `generationConfig`/`thinkingConfig` and snake_case `generation_config`/`thinking_config`):
   - **`thinkingLevel` / `thinking_level`:**
     - String (trimmed, ASCII-uppercased, optional `THINKING_LEVEL_` prefix stripped): `"NONE" | "OFF"` → `Off`; `"MINIMAL"` → `Minimal`; `"LOW"` → `Low`; `"MEDIUM"` → `Medium`; `"HIGH"` → `High`; `"XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA"` → `Xhigh`; `"MAX"` → `Max`; `"MODEL_DEFAULT" | "UNSPECIFIED"` → fall through to `thinkingBudget` / `includeThoughts`.
     - Numeric proto enum (`slots.rs:26-66` & `ollama/translate.rs:849-853`): `1 | 4` → `Low` (`4` is `MINIMAL` in GenAI proto / CloudCode), `2` → `Medium`, `3` → `High`, `5 | 7 | 100` → `Xhigh`, `6 | 200` → `Max`, `0` → `Unspecified` (fall through).
   - **Else `thinkingBudget` / `thinking_budget`:**
     - Guard Antigravity's Language Server 1-slot `Bool` sentinel (`budget == 0 && include_thoughts == Some(true)` → `On` / enable default, matching `ollama/translate.rs:865`).
     - Otherwise: `budget <= 0` → `Off`; `<= 2048` → `Low`; `<= 8192` → `Medium`; `> 8192` → `High`.
   - **Else `includeThoughts` / `include_thoughts`:** `false` → `Off`; `true` → `On` (enable target default).
2. **Inbound model suffix fallback:** If `thinkingConfig` was absent (or `MODEL_DEFAULT`/`UNSPECIFIED` without budget/thoughts), use the effort suffix extracted in Step 1 (`-off`, `-on`, `-low`, `-medium`, `-high`, `-xhigh`, `-max`) if present; otherwise `Unspecified` (omit / use provider default).

#### Step B: Apply Target Thinking Policy Across All 4 Providers

| Target Provider | `target_thinking_level: None` (`"Match incoming"`) | `target_thinking_level: Some(level)` (Explicit override) |
| --- | --- | --- |
| **`gemini` (AI Studio)** | First normalize any top-level `generation_config` → `generationConfig` (promoting nested `thinking_config` → `thinkingConfig` and removing `generation_config` / `thinking_config`), then normalize `generationConfig.thinkingConfig` onto `thinkingLevel` for the target model:<br>• `Off` / `Minimal` → `"LOW"` (since Gemini 4 & 3.8 reject `OFF`/`NONE`/`MINIMAL`)<br>• `On` (`budget == 0 && includeThoughts == true` LS sentinel, `includeThoughts: true`, or `-on` suffix) → strip `thinkingBudget` (never forward `thinkingBudget: 0` to Gemini 4/3.8), omit `thinkingLevel` (preserving model default), and preserve `includeThoughts: true`<br>• `Low` → `"LOW"`, `Medium` → `"MEDIUM"`, `High` → `"HIGH"`<br>• `Xhigh` / `Max` → `"XHIGH"` on `gemini-4-hydrogen`, `gemini-4-neon`, and custom `gemini-*`; **clamped to `"HIGH"`** on `gemini-4-carbon`, `gemini-4-argon`, and `gemini-3.8-flash`<br>• Strip conflicting `thinkingBudget` whenever setting `thinkingLevel` (preserving `includeThoughts` if explicitly set; omit `thinkingLevel` if incoming intent is `Unspecified`). | Normalize any top-level `generation_config` → `generationConfig` and remove `generation_config`, then set `inner_req["generationConfig"]["thinkingConfig"]` (removing any `thinking_config` alias and conflicting `thinkingBudget`):<br>• `thinkingLevel`: `"LOW" | "MEDIUM" | "HIGH" | "XHIGH"`<br>• `includeThoughts`: preserve existing explicit boolean, defaulting to `true`. |
| **`openai-codex`** | Normalize any top-level `generation_config` → `generationConfig` and remove `generation_config`, then pass normalized `thinkingConfig` (injecting extracted suffix effort if `thinkingConfig` was absent, and converting the LS `budget == 0 && includeThoughts == true` sentinel so `codex/translate.rs` does not treat `budget <= 0` as `None`) into `CodexProvider`, where `extract_reasoning_config(model, root)` translates:<br>• `Off` → omit `reasoning` & `include`<br>• `Low` / `Medium` / `High` → `reasoning.effort`<br>• `Xhigh` / `Max` → `"xhigh"` on `gpt-6.2-astra`, `gpt-6.2-sol`, and custom `gpt-*`/`codex-*`; **clamped to `"high"`** on `gpt-6.1-terra` and `gpt-6-luna`<br>• `Unspecified` / `On` → `reasoning: { summary: "auto" }` (model default) + `include: ["reasoning.encrypted_content"]`. | Normalize `generation_config` → `generationConfig`, then overwrite `inner_req["generationConfig"]["thinkingConfig"]`:<br>• `Off` → `{ "thinkingLevel": "OFF" }` (`CodexProvider` omits `reasoning` & `include`)<br>• `Low` / `Medium` / `High` / `Xhigh` → `{ "thinkingLevel": "<LEVEL>", "includeThoughts": true }` → Codex emits `reasoning: { effort: "<level>", summary: "auto" }` + encrypted reasoning. |
| **`ollama`** | Normalize any top-level `generation_config` → `generationConfig` and remove `generation_config`, then pass normalized `thinkingConfig` (injecting extracted suffix effort if absent) into `OllamaProvider`, where `extract_ollama_think_value(model, root)` resolves against `CURATED_OLLAMA_MODELS` `OllamaThinkingSupport`:<br>• `None` models (`minimax-m3.1-flash`, `mistral-large-4`, non-curated Ollama): omits `think`<br>• `Bool` models (`gemma4:31b`, `hy4`, `mimo-v2.6-pro`): `Off → false`, any active level/`On` → `true`, `Unspecified` → omitted<br>• `Levels` models: clamps via `ollama/translate.rs` preference lists (e.g., `Xhigh`/`Max` → `"max"` on `glm-5.3*`/`deepseek-v4*`/`kimi-k3.1-pro` or `"high"` on `gpt-oss:120b`; `Medium` → `"low"` on `glm-5.3*`/`deepseek-v4*`), and emits `think: false` for `Off` only when `allow_disable == true` (omits `think` when `allow_disable == false`, e.g., `glm-5.3*`, `gpt-oss:120b`). | Normalize `generation_config` → `generationConfig`, then overwrite `inner_req["generationConfig"]["thinkingConfig"]`:<br>• `Off` → `{ "thinkingLevel": "OFF" }` (`think: false`)<br>• `On` → `{ "includeThoughts": true, "thinkingBudget": 0 }` (hits LS `Bool` sentinel in `ollama/translate.rs:865` → `think: true`)<br>• `Low` / `Medium` / `High` / `Xhigh` / `Max` → `{ "thinkingLevel": "<LEVEL>", "includeThoughts": true }` → Ollama emits exact `think: "<level>"`. |
| **`antigravity`** | Only when Gemini-shaped (`request.contents` array): normalize `request.generation_config` → `request.generationConfig` (removing `generation_config` / `thinking_config`), clamp `thinkingConfig.thinkingLevel` (`Off`/`Minimal` → `"LOW"` on Gemini 4 / 3.8 targets; `Xhigh`/`Max` → `"HIGH"` on `carbon`/`argon`/`3.8-flash`), and strip conflicting `thinkingBudget` if clamping; preserve source suffix only on variant-capable targets. **Non-Gemini payloads (`claude-*`, Vertex OpenAI):** untouched (never inject `thinkingConfig`). | Only when Gemini-shaped: normalize `request.generation_config` → `request.generationConfig`, set `request.generationConfig.thinkingConfig.thinkingLevel` to `"LOW" | "MEDIUM" | "HIGH" | "XHIGH"` (defaulting `includeThoughts: true`), and apply `-<level>` suffix when target supports CloudCode variants. **Non-Gemini payloads:** skip `thinkingConfig` injection cleanly so Anthropic `thinking` / `output_config` payloads are never corrupted. |

*(Pre-Step-B helper: before mutating `thinkingConfig`, promote/merge any top-level snake-case `generation_config` — including nested `thinking_config` → `thinkingConfig`, keeping existing camelCase keys on conflict — into `generationConfig` and remove `generation_config` and `thinking_config` so `CodexProvider`/`OllamaProvider` do not drop sibling keys like `temperature` and AI Studio does not reject duplicate `generationConfig`/`generation_config` with `400`.)*

#### Required Codex Translator Fix (`crates/companion-providers/src/codex/translate.rs`)
1. Update `extract_reasoning_config(root: &Map<String, Value>)` → `extract_reasoning_config(model: &str, root: &Map<String, Value>)` (passing the parsed target `model` from `translate_gemini_to_codex_request_with_cache_key`).
2. Add numeric `thinkingLevel` parity with `ollama/translate.rs:849-853`: `4` → `"low"`, `5 | 100 | 6 | 200` → `"xhigh"`.
3. Clamp `"xhigh"` → `"high"` whenever `find_curated_codex_model(model)` returns a model whose `reasoning_efforts` excludes `"xhigh"` (`gpt-6.1-terra` and `gpt-6-luna`), fixing both mapped `/v1internal:*` calls and direct `/v1beta/models/*` calls at the source.
4. Ensure `{ "includeThoughts": false }` without `thinkingLevel` or `thinkingBudget` returns `None` rather than `Some(ReasoningRequest { effort: None, include_summary: false })`, avoiding emitting an unrequested `include: ["reasoning.encrypted_content"]` (and aligning with `routes/cloudcode.rs` Step B normalizing `Off` to `{ "thinkingLevel": "OFF" }`).

#### Future Provider Extensibility Note
`TargetThinkingLevel` (`Off | On | Low | Medium | High | Xhigh | Max`) is already provider-agnostic. If future releases add OpenAI-compatible Chat Completions or Anthropic providers, `Off` maps to omitting reasoning / `thinking: { type: "disabled" }`, `Low..Xhigh` map directly to `reasoning_effort` (OpenAI-compat) or `output_config.effort` / `thinking.budget_tokens` (Anthropic), and `On` maps to provider-default enabled thinking—without changing `ModelMappingRule` or `TargetThinkingLevel`.

### 3.4 Hot-Reload & Immediate Effect
`HotReloadProvider::active_provider()` (`crates/companion-proxy/src/hot_reload.rs`) performs an off-thread `inspect_file_stamp` check on `config.json` on **every incoming request**. When `save_settings` atomically swaps `config.json`, the very next `/v1internal:*GenerateContent` request rebuilds `ActiveProvider` with the updated `model_mappings` (and `target_thinking_level` policies)—requiring **zero proxy restart** and **zero Antigravity reopen** (assuming Hybrid Mode / local proxy integration is already active).

---

## 4. Config Schema, Redaction & Sidecar API Contract

### 4.1 `config.json` Schema (`crates/companion-core/src/config/mod.rs`, `schema_version = 1`)

Store mappings as an ordered `Vec<ModelMappingRule>` at the top level of `Config` (`#[serde(default)]`, preserving backward compatibility without bumping `schema_version`):

```rust
pub const MAX_MODEL_MAPPINGS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MappingTargetProvider {
    Antigravity,
    Gemini,
    #[serde(rename = "openai-codex")]
    OpenaiCodex,
    Ollama,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetThinkingLevel {
    Off,
    On,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelMappingRule {
    pub source_model: String,
    pub target_provider: MappingTargetProvider,
    pub target_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_thinking_level: Option<TargetThinkingLevel>, // None => Match incoming (auto)
    #[serde(default = "default_true")]
    pub enabled: bool,
}
```

On `Config` and `RawConfig`:
```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub model_mappings: Vec<ModelMappingRule>,
```

Example `config.json` excerpt:
```json
{
  "schema_version": 1,
  "model_mappings": [
    {
      "source_model": "gemini-4-hydrogen",
      "target_provider": "openai-codex",
      "target_model": "gpt-6.2-sol",
      "target_thinking_level": "high",
      "enabled": true
    },
    {
      "source_model": "gemini-3.5-flash-lite",
      "target_provider": "ollama",
      "target_model": "glm-5.3-flash",
      "enabled": true
    }
  ]
}
```
*(When `target_thinking_level` is omitted or `null`, the rule uses `"Match incoming (auto)"`, clamping incoming thinking config to the target model's supported limits.)*

#### Why `Vec<ModelMappingRule>` + `Option<TargetThinkingLevel>`
- Preserves user-chosen display order in the Settings card.
- Backward-compatible with existing `config.json` files (`target_thinking_level` omitted when `"Match incoming"`).
- Carries an explicit `enabled: bool` toggle so users can pause/resume a mapping without losing their configured target or thinking override.
- Serializes cleanly into `RedactedConfig` and `SaveSettingsArgs` (`ModelMappingRulePatch` accepts `Option<TargetThinkingLevel>`).

#### Validation Rules (`Config::validate` & `normalize_model_mappings`)
1. **Bounded size:** `model_mappings.len() <= MAX_MODEL_MAPPINGS` (`64`), preventing oversized `config.json` (> `1 MiB` S6 cap) or `/_api/save_settings` (`64 KiB` cap) bloat.
2. **Base-model-only source canonicalization, ASCII case-folding & uniqueness:**
   - Resolve `lookup_static_placeholder` if a user/config supplies a known `MODEL_PLACEHOLDER_M*` / numeric enum, then canonicalize via `try_canonicalize_model_id(&rule.source_model)` (stripping `models/`, `gemini-api://`, `companion/`, effort/tiered suffixes) so every rule matches strictly by canonical base built-in model ID.
   - Because `try_canonicalize_model_id` in `crates/companion-core/src/models/mod.rs` preserves ASCII case on non-Ollama IDs, `normalize_model_mappings` **ASCII-lowercases** resolved/canonicalized built-in `source_model` IDs (preserving uppercase `MODEL_PLACEHOLDER_M*` only for unresolved dynamic placeholders) and `routes/cloudcode.rs` Step 1 applies the identical ASCII case-folding on lookup so mixed-case config input matches deterministically.
   - Reject empty, `"unknown"`, `"antigravity-builtin"`, whitespace, control chars, `..`, `/`, `\`, `?`, `#`, `;`, `%`, or `len > MAX_MODEL_ID_LEN` (`128`).
   - Reject duplicate canonical `source_model` entries across `model_mappings` (one deterministic rule per base source model).
3. **Target model validation & normalization aligned with runtime dispatch (`is_codex_model` / `is_ollama_model`):**
   - `Gemini` → `validate_gemini_model(&rule.target_model)`
   - `OpenaiCodex` → `is_codex_model(&rule.target_model)` (enforces `validate_codex_model` **and** curated/`gpt-*`/`codex-*` prefix excluding `gpt-oss*`, matching `CodexProvider::parse_gemini_codex_path` so invalid slugs like `claude-4-opus` or `gpt-oss-120b` fail at save time rather than `400` at request time)
   - `Ollama` → `validate_ollama_model(&rule.target_model)` **and** `is_ollama_model(&rule.target_model)` (matches `OllamaProvider::parse_gemini_ollama_path` & `routes/gemini.rs:62`, rejecting unsupported arbitrary slugs like `phi4:14b` while permitting known Ollama Cloud families like `qwen3.5:32b`)
   - `Antigravity` → `validate_builtin_model(&rule.target_model)` (printable ASCII slug `[a-zA-Z0-9._:-]`, `1..=128` chars, no path traversal/whitespace).
   - **`target_model` case-folding / curated normalization:** In `normalize_model_mappings`, canonicalize/ASCII-lowercase `target_model` for `Gemini`, `OpenaiCodex`, `Antigravity` (non-placeholder), and curated `Ollama` matches—and make `find_curated_codex_model` / `find_curated_ollama_model` match via `eq_ignore_ascii_case` while normalizing matched curated IDs to lowercase—so mixed-case inputs like `"GPT-6.1-Terra"` or `"GLM-5.3"` never bypass `validate_target_thinking_level` or runtime thinking clamping in `codex/translate.rs` and `ollama/translate.rs`.
4. **Target thinking level validation (`validate_target_thinking_level(provider, model, level)`):**
   - `None` (`Match incoming`): always valid for every `(provider, model)`.
   - `Some(level)`: must appear in `supported_target_thinking_levels(provider, model)` (single pure helper in `companion-core::models` backed by `CURATED_GEMINI_MODELS`, `CURATED_CODEX_MODELS`, `CURATED_OLLAMA_MODELS`, and Antigravity built-in definitions below). Rejects unsupported combinations with `CoreError::InvalidModel` (e.g., `Off` on `Gemini` or `glm-5.3`; `Xhigh` on `gemini-4-carbon` or `gpt-6.1-terra`; `Medium` on `deepseek-v4-pro:0813`; `Low..Max` on `gemma4:31b`; any `Some(_)` on `minimax-m3.1-flash`, `mistral-large-4`, or non-curated Ollama models).
5. **Self-loop rejection:** Reject `target_provider == MappingTargetProvider::Antigravity && canonical(source_model) == canonical(target_model)`.

#### Per-`(provider, model)` Target Thinking Capability Matrix (`companion-core::models`)

| Target Provider | Target Model | Allowed Explicit `TargetThinkingLevel` Values | Runtime Behavior / Notes |
| --- | --- | --- | --- |
| `gemini` | `gemini-4-hydrogen`, `gemini-4-neon` | `low`, `medium`, `high`, `xhigh` | No `off` / `on` / `max` (`generateContent` Gemini 4 rejects `OFF`/`MINIMAL`/`MAX`) |
| `gemini` | `gemini-4-carbon`, `gemini-4-argon`, `gemini-3.8-flash` | `low`, `medium`, `high` | No `xhigh` / `off` / `on` / `max` |
| `gemini` | Custom `gemini-*` (3.8+/4+) | `low`, `medium`, `high`, `xhigh` | Forwarded via `GeminiProvider` |
| `openai-codex` | `gpt-6.2-astra`, `gpt-6.2-sol` | `off`, `low`, `medium`, `high`, `xhigh` | `off` omits `reasoning` & `include` |
| `openai-codex` | `gpt-6.1-terra`, `gpt-6-luna` | `off`, `low`, `medium`, `high` | **No `xhigh`** (`CURATED_CODEX_MODELS.reasoning_efforts`) |
| `openai-codex` | Custom `gpt-*` / `codex-*` | `off`, `low`, `medium`, `high`, `xhigh` | `off` omits `reasoning` & `include` |
| `ollama` | `kimi-k3.1-pro` | `off`, `low`, `medium`, `high`, `max` | `OllamaThinkingSupport::Levels` (`allow_disable: true`) |
| `ollama` | `muse-spark-open` | `off`, `low`, `medium`, `high`, `xhigh` | `OllamaThinkingSupport::Levels` (`allow_disable: true`) |
| `ollama` | `deepseek-v4-pro:0813`, `deepseek-v4.1-flash:1017` | `off`, `low`, `high`, `max` | `OllamaThinkingSupport::Levels` (no `medium`, `allow_disable: true`) |
| `ollama` | `glm-5.3`, `glm-5.3-flash` | `low`, `high`, `max` | `OllamaThinkingSupport::Levels` (`allow_disable: false` — no `off`, no `medium`) |
| `ollama` | `gpt-oss:120b` | `low`, `medium`, `high` | `OllamaThinkingSupport::Levels` (`allow_disable: false` — no `off`, no `max`) |
| `ollama` | `gemma4:31b`, `hy4`, `mimo-v2.6-pro` | `off`, `on` | `OllamaThinkingSupport::Bool` (`think: false` / `true`) |
| `ollama` | `minimax-m3.1-flash`, `mistral-large-4`, non-curated Ollama (`qwen3.5:32b`, `llama4`, etc.) | *(none — `Match incoming` / disabled only)* | `OllamaThinkingSupport::None` (`ollama/translate.rs` omits `think`) |
| `antigravity` | `gemini-4-hydrogen`, `gemini-4-neon` | `low`, `medium`, `high`, `xhigh` | Rewrites `thinkingConfig` (+ suffix if variant-capable) |
| `antigravity` | Other Gemini 4 / 3.8 / built-ins | `low`, `medium`, `high` | Rewrites `thinkingConfig` when Gemini-shaped; skipped on non-Gemini payloads |

### 4.2 `RedactedConfig`, `SaveSettingsArgs`, Capability Metadata & Sidecar Endpoints (`companion-ui` + `ui/`)

- **`RedactedConfig` (`crates/companion-core/src/redaction.rs`):** Add `#[serde(default)] pub model_mappings: Vec<ModelMappingRule>` (contains zero secrets—only model IDs, provider enum, optional `target_thinking_level`, and `enabled`).
- **`SaveSettingsArgs` (`crates/companion-ui/src/types.rs`):**
  - Keep `#[serde(default, deny_unknown_fields)]`.
  - Add `pub model_mappings: Option<Vec<ModelMappingRulePatch>>` (with `#[serde(default, deny_unknown_fields)]` on `ModelMappingRulePatch`, including `pub target_thinking_level: Option<TargetThinkingLevel>`).
  - **Critical:** Include `self.model_mappings.is_some()` in `has_config_changes` inside `SaveSettingsArgs::into_config_and_auth_patches()` so `save_settings_snapshot` (`crates/companion-ui/src/tools.rs`) persists `config.json` atomically (`0600`) via `cfg.save_secure()`.
- **Single-source thinking capability exposure (`companion-core::models` → `SettingsSnapshot` / `ui/src/types.ts`):**
  - Add structured thinking metadata on `CuratedGeminiModel` / `CURATED_GEMINI_MODELS` (e.g., `thinking_levels: &'static [TargetThinkingLevel]`) alongside existing `CURATED_CODEX_MODELS.reasoning_efforts` and `CURATED_OLLAMA_MODELS.thinking`, and expose a pure `supported_target_thinking_levels(provider, model) -> &'static [TargetThinkingLevel]` helper in `companion-core::models`.
  - Mirror curated thinking capabilities into `ui/src/types.ts` (and keep `CURATED_CODEX_MODEL_CATALOG` `meta` strings accurate: `gpt-6.1-terra` and `gpt-6-luna` list `Low / Medium / High` without `XHigh`), with a Rust↔TS fixture/parity check so the Settings editor (`#map-dst-thinking`) and `Config::validate()` never drift.
- **No catalog-refresh reminder for mapping-only edits:** In `ui/src/main.ts`, edits to `model_mappings` must **not** trigger `createCatalogRefreshReminder(...)` (which reminds the user to `Quit (⌘Q) & reopen Antigravity`), because mappings hot-reload in `companion-proxy` immediately without altering Antigravity's picker catalog.
- **Priority 3/4 Banners & Day-N Landing (`ui/src/state.ts`, `ui/src/banners.ts`):**
  - Today `ui/src/banners.ts:74` sets `suppressProxySetupNags = snap.ls_telemetry_active && !hasConfiguredByomProvider(snap)`, and `ui/src/state.ts:109` checks `hasConfiguredByomProvider(snapshot)` in `chooseInitialTab`.
  - Update `ui/src/state.ts` (e.g., `hasConfiguredRoutingOrByom(snap)` = `hasConfiguredByomProvider(snap) || snap.config.model_mappings.some(r => r.enabled)`) and wire it into `banners.ts` (`suppressProxySetupNags` and `needsSettingsAttention`) so an enabled `antigravity -> antigravity` (or unconfigured-provider) mapping rule while Hybrid Mode is off/disabled **still surfaces Priority 3 (`proxy_disabled`) / Priority 4 (`reopen_windows` / `reopen_unix`) banners and the Settings attention dot** even when no BYOM provider key is saved.

### 4.3 Built-in Model Discovery Across the `--adopt-running` Process Split

In Antigravity Desktop plugin mode (`crates/companion-cli/src/serve.rs:717-856`), `sidecar_ui` + `ls_collector` run in a separate OS process from the `bootstrap` proxy daemon (`UpstreamModelCatalog` in proxy memory is not shared directly with `sidecar_ui`, and `LoopbackProxyClient` `/api/stats` is capped at `64 KiB`).

To populate the **Observed in recent sessions** and **Antigravity built-in catalog** sections in Settings reliably without touching the proxy's `/api/stats` cap:

1. Extend `SettingsSnapshot` (`crates/companion-ui/src/types.rs`) with a bounded suggestion list (`pub const MAX_BUILTIN_MODEL_SUGGESTIONS: usize = 64;`):
   ```rust
   pub const MAX_BUILTIN_MODEL_SUGGESTIONS: usize = 64;

   #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
   pub struct BuiltinModelSuggestion {
       pub id: String,
       pub display_name: String,
       #[serde(default)]
       pub observed_calls: u64,
       #[serde(default)]
       pub source: BuiltinSuggestionSource, // "observed" | "ls_catalog" | "static"
   }
   ```
   Exposed on `SettingsSnapshot` as `#[serde(default)] pub builtin_models: Vec<BuiltinModelSuggestion>` (truncated at `MAX_BUILTIN_MODEL_SUGGESTIONS = 64` so historical `usage.db` growth never bloats `/_api/settings` payloads).
2. **`sidecar_ui` assembles `builtin_models` locally from three sources (in priority order, deduplicated by canonical `id`, capped at `64`):**
   - **Source 1 — `usage.db` (`observed`):** Query `usage_events` (and `observed_models`) where `provider = 'antigravity'` OR `source = 'builtin'` (plus `mapped_from_model` once recorded) with `ORDER BY observed_calls DESC LIMIT 64`, aggregating `COUNT(*)` as `observed_calls`. This surfaces real sub-agent/internal models like `gemini-3.5-flash-lite` even when absent from every static/LS catalog!
   - **Source 2 — `ls_collector` `ModelCatalog` (`ls_catalog`):** Add a public `pub async fn catalog_entries(&self) -> Vec<CatalogEntrySnapshot>` snapshot accessor on `LsCollectorHandle` (`crates/companion-cli/src/ls_collector.rs`, since `CollectorState.catalog` is currently private behind `Mutex`), read `GetCascadeModelConfigData` configs already fetched by `ls_collector`, resolve known placeholders to canonical `model_id` (falling back to normalized `MODEL_PLACEHOLDER_M*` if dynamic), and filter out `companion/*` / `gemini-api://*` entries.
   - **Source 3 — Static fallback (`static`):** Known built-in Antigravity models (`CURATED_GEMINI_MODELS`, `claude-opus-5-5`, `claude-sonnet-5-5`, `gemini-2.5-flash`, `gemini-pro-orchestrator*` derived from `lookup_static_placeholder`).
3. **Custom ID escape hatch:** The UI always provides a `Custom model ID…` entry so newly introduced Antigravity models can be mapped immediately before any calls are observed.

---

## 5. Usage, Cost & Monitor Attribution

### 5.1 Target Attribution & `response_id` Reconciliation

When a built-in CloudCode request is mapped to a target provider/model:

1. **`UsageTeeStream` records the effective target:**
   - Mapped to `gemini` → `UsageOrigin::GeminiProxy` (`provider = "gemini", source = "proxy", model = target_model`)
   - Mapped to `openai-codex` → `UsageOrigin::CodexProxy` (`provider = "openai-codex", source = "proxy", model = target_model`)
   - Mapped to `ollama` → `UsageOrigin::OllamaProxy` (`provider = "ollama", source = "proxy", model = target_model`)
   - Mapped to `antigravity` → `UsageOrigin::AntigravityBuiltin` (`provider = "antigravity", source = "builtin", model = target_model`)
   Because `ui/src/pricing.ts` calculates USD estimates strictly from `row.model` and groups Provider totals by `row.provider`, recording the effective target ensures **Monitor** and **Usage & Costs** reflect actual token spend and provider distribution.
2. **Preserving `main` vs `sub-agents` reconciliation (`response_id`):**
   - Antigravity's Language Server reads the CloudCode `{"response": {"responseId": "..."}}` chunk we emit and records an LS telemetry event with `parent_conversation_id` and that exact `response_id` (`CodexProvider` emits `responseId`; `OllamaProvider` synthesizes `agyc-ollama-<uuid>`).
   - `SqliteUsageSink`'s `ON CONFLICT(response_id) DO UPDATE` (`crates/companion-core/src/usage/sqlite.rs:199-339`) merges proxy and LS rows so proxy's `(provider, source, model)` wins while LS contributes `(conversation_id, root_conversation_id, parent_conversation_id, cascade_step_index)`.
3. **Fixing `sqlite.rs:301` `model_display_name` clobbering:**
   - **Bug to prevent:** Today `UsageEvent::from_*` sets `model_display_name: None`, and `sqlite.rs:301-312` runs:
     ```sql
     model_display_name = COALESCE(usage_events.model_display_name, excluded.model_display_name)
     ```
     with `telemetry_source` transitioning to `'reconciled'` after the first `ls`+`proxy` merge and the `WHERE` clause re-triggering on `OR usage_events.model_display_name IS NULL`.
     If LS writes first (stamping the *source* built-in display name `"Gemini 4 Hydrogen"`), or if proxy writes `model_display_name = None` (custom target model) and LS polls arrive later (1st poll onto `'proxy'`, or 2nd poll onto `'reconciled'`), or for same-provider `antigravity -> antigravity` mappings (`usage_events.provider == excluded.provider`), the reconciled row would display `"Gemini 4 Hydrogen"` alongside `"OpenAI Codex"` / `"gpt-6.2-sol"` (or `"Gemini 4 Neon"`)!
   - **Fix:**
     - Populate explicit `model_display_name` on proxy `UsageEvent`s for mapped calls (using canonical curated display name or `None`), **and**
     - Update `sqlite.rs:301` so LS's source display name **never** sticks onto a mapped row in *either* arrival order, on repeat LS polls (`telemetry_source IN ('proxy', 'reconciled')`), or on same-provider (`provider == excluded.provider && model != excluded.model`) mappings:
       ```sql
       model_display_name = CASE
           WHEN usage_events.telemetry_source = 'ls' AND excluded.telemetry_source = 'proxy'
               THEN COALESCE(
                   excluded.model_display_name,
                   CASE
                       WHEN usage_events.provider = excluded.provider
                            AND usage_events.model = excluded.model
                           THEN usage_events.model_display_name
                       ELSE NULL
                   END
               )
           WHEN usage_events.telemetry_source IN ('proxy', 'reconciled')
               AND excluded.telemetry_source = 'ls'
               AND (usage_events.provider != excluded.provider OR usage_events.model != excluded.model)
               THEN usage_events.model_display_name
           ELSE COALESCE(usage_events.model_display_name, excluded.model_display_name)
       END
       ```
4. **Provenance visibility (`mapped_from_model`) & Read-Only Schema Safety:**
   - Record an optional `mapped_from: Option<String>` in `ProxyStats` / `RecentCallSnapshot` (following [`docs/design/usage-accounting.md`](../design/usage-accounting.md)) so Monitor call-dot tooltips can show `"mapped from Gemini 4 Hydrogen"` without splitting `provider:source:model` aggregation.
   - If `mapped_from_model TEXT` is also persisted in `usage_events`: remember `query_session_usage` (`crates/companion-core/src/usage/session.rs:114`) opens `usage.db` with `OpenFlags::SQLITE_OPEN_READ_ONLY`! A lazy RW-only `ALTER TABLE` without bumping `USAGE_DB_SCHEMA_VERSION` would cause `sidecar_ui` to fail with `"no such column: mapped_from_model"` on an un-migrated v4 `usage.db`. Therefore, either **bump `USAGE_DB_SCHEMA_VERSION` (`4 -> 5`)** cleanly in the PR that adds `mapped_from_model` (gating `SELECT mapped_from_model` in `session.rs` on `version >= 5`, matching `version < 2` at `session.rs:124`) **or** guard read-only `SELECT`s in `session.rs` and `sidecar_ui` with `PRAGMA table_info(usage_events)` before selecting `mapped_from_model`.
5. **`ls_collector` `CascadeFoldState` caveat:**
   - Per [`docs/design/usage-accounting.md`](../design/usage-accounting.md), `ls_collector`'s in-memory fold (`CascadeFoldState`) supplies only live header gauges (`latest` call cache dot and `max_context_tokens`), while all Monitor totals and `by_model` rows come from `usage.db` (`query_session_usage`). Because `ls_collector` only observes LS's original built-in placeholder for a turn, the `max_context_tokens` gauge will still reflect the built-in model's window unless the proxy's `/api/stats` recent-call ring buffer is used when present.

---

## 6. UX Design & Interactive Mock

See the self-contained interactive prototype: **[`docs/proposals/builtin-model-mapping-mock.html`](builtin-model-mapping-mock.html)**.

### Key UX Decisions (Aligned with `.agents/rules/product-ux.md` & `engineering-craft.md`)

1. **Settings Placement:** Insert **Section B — `Model mapping`** (`Antigravity built-in routes` card) directly between **`Model providers`** (`.provider-stack`) and the collapsed **`Advanced`** disclosure (`details.adv-details`). This keeps Day-0 credential setup uncluttered while making built-in redirection immediately discoverable without burying it inside `Advanced`.
2. **Full-Width Single-Column Compact Rows (Zero-Bloat Override Badge):** Avoid wide multi-column tables (which break on `380px–460px` Aux Panel widths). Each `.map-row` stacks cleanly on narrow panes:
   - Source (`Antigravity` `.tag` + friendly name + `.mono` ID) `→` Target (`.tag-brand` provider badge + capability-ordered model display name + `.mono` ID)
   - **Thinking level display:** Visually silent when `target_thinking_level` is `null` (`"Match incoming"` — no noisy `"Auto"` pill on every row); when explicitly overridden (e.g., `high`, `xhigh`, `off`, `on`, `max`), render one compact neutral `.tag` badge right next to the target model name (`High`, `XHigh`, `Off`, `On`, `Max`).
   - Right-aligned controls: instant `ui-switch` (pause/resume without losing rule), `Edit`, `Remove`.
   - Conditional inline status lines: muted `"Paused — using built-in Antigravity"`, amber warning if target provider credentials are cleared/signed out, or subtle amber capability hint (e.g., `131K context — smaller than 1M built-in` or `No PDF/video input`).
3. **Observed Quick-Add Chips + Inline Add/Edit Editor (Zero Modals, Capability-Filtered Thinking Selector):**
   - Display `"Observed built-in:"` suggestion chips for unmapped observed models (e.g., `Gemini 4 Hydrogen · 1165`, `Gemini 4 Neon · 42`, `gemini-3.5-flash-lite · 226`); clicking a chip opens the inline editor pre-filled with that source model.
   - **Base-model-only `From` field:** Grouped Source `<select class="inp">` (*Observed in recent sessions*, *Antigravity built-in catalog*, *Custom model ID…*) with a clear helper line (`"Matches all incoming thinking levels for this base model."`) so users never create duplicate per-level rules.
   - **Target provider, model & dynamic `Thinking level` (`#map-dst-thinking`):** Target Provider `<select class="inp">` (flagging unconfigured providers with `(Not set)`) + capability-ordered Target Model `<select class="inp">` (with `(AI Studio)` / `(Codex)` / `(Ollama)` context & *Custom model ID…*), followed by `<select class="inp" id="map-dst-thinking">`:
     - Lists `Match incoming (auto)` (`""`) + **only** the explicit levels supported by the chosen `(target_provider, target_model)` per §4.1 (e.g., `Low/Medium/High` on `gemini-4-carbon`; `Low/Medium/High/XHigh` on `gemini-4-hydrogen`; `Off/Low/Medium/High` on `gpt-6.1-terra` and `gpt-6-luna`; `Off/Low/Medium/High/XHigh` on `gpt-6.2-astra` and `gpt-6.2-sol`; exact `CURATED_OLLAMA_MODELS` `Levels` / `Off`/`On` for `Bool`).
     - For `None`-thinking targets (`minimax-m3.1-flash`, `mistral-large-4`, non-curated Ollama like `qwen3.5:32b`), disables `#map-dst-thinking` with a single option `"Not supported by this model"`.
     - Changing Target Provider or Target Model recomputes allowed options and cleanly resets any now-unsupported selection back to `Match incoming (auto)` with a concise one-line `.opt-sub` notice.
   - `ui/src/style.css` must include `select` in the `button, input, select` font/color reset and explicit `select.inp` rules for Dark and Light themes.
4. **S5 Compliance & Surrounding Fidelity:**
   - Pure safe DOM creation (`createElement` / `createElementNS` / `textContent` / `replaceChildren`), zero `innerHTML`, zero `localStorage`, zero external loads.
   - Mock renders all surrounding controls unabbreviated (Header + Version/What's New popover, Priority Banners, Antigravity quota card, Google AI Studio, OpenAI Codex, Ollama, Advanced disclosure, Footer + health popover, plus live-updating Monitor & Usage & Costs tabs).

---

## 7. Security Invariants (S1–S8) & Failure / Edge-Case Matrix

### 7.1 Security Invariants

| ID | Compliance |
| --- | --- |
| **S1 (Loopback only)** | No new listeners or `--host` flags; all mapped requests remain on `127.0.0.1` inside `companion-proxy`. |
| **S2 (Secret redaction & atomic `0600`)** | `model_mappings` stores zero credentials (`RedactedConfig` exposes only model/provider IDs and `enabled`). `save_settings` uses `#[serde(deny_unknown_fields)]`, `config_write_lock`, and `fs_safe` `0600` atomic writes. |
| **S3 (SSRF & upstream auth isolation)** | Cross-provider mapped calls force `api_key_override: None` and never forward CloudCode `Authorization: Bearer` or `x-goog-user-project` headers to AI Studio, Codex, or Ollama; each provider uses only its own `AuthStore` credentials and SSRF-validated `base_url`. |
| **S4 (Zero compression & pass-through)** | Unmapped `/v1internal:*` requests remain byte-for-byte untouched (0 JSON parse). Mapped SSE re-wrapping streams frame-by-frame with uncompressed `reqwest`. |
| **S5 (Pure DOM & strict CSP)** | Settings `Model mapping` card uses safe DOM APIs only (`createElement`, `textContent`, `replaceChildren`); explicit `select.inp` CSS avoids inline scripts/styles; bundle remains well below `512,000` bytes. |
| **S6 (Path precedence & fail-closed I/O)** | `model_mappings` persists inside existing `config.json` with `MAX_MODEL_MAPPINGS = 64` bound and strict model ID character validation (`..`, NUL, `/`, `\`, control chars rejected). |
| **S7 (HTTP surface & body limits)** | Reuses existing `/v1internal:*` POST route under `MAX_PROXY_BODY_BYTES` (`64 MiB`), `MAX_SIDECAR_API_BODY_BYTES` (`64 KiB`), and `X-Content-Type-Options: nosniff` / `Cache-Control: no-store`. |
| **S8 (Packaging & child hygiene)** | Zero new external crates or launcher scripts; all 4 manifests and `ui/dist/index.html` stay synced via standard release/build checks. |

### 7.2 Failure & Edge-Case Matrix

| Edge Case / Failure Mode | Expected Behavior |
| --- | --- |
| **Target provider unconfigured or signed out** (`Codex` signed out, `Gemini`/`Ollama` key cleared) | Fail closed at request time with `401 Unauthorized` JSON naming the target provider and suggesting settings/pause; render inline `.status-line.warn` on the affected `.map-row` in Settings. |
| **Non-Gemini CloudCode payload** (user maps `claude-opus-5-5` to `gemini`/`codex`/`ollama` and `request.contents` is missing, or sets `target_thinking_level` on `antigravity -> antigravity` non-Gemini payload) | Cross-provider: guard checks `body["request"]["contents"].is_array()`; rejects cleanly with `400 Bad Request` (`"cannot map non-Gemini CloudCode payload..."`). Same-provider `antigravity -> antigravity`: rewrites `model`/path only and skips `thinkingConfig` injection so Anthropic `thinking`/`output_config` payloads are never corrupted. |
| **Incoming thinking level exceeds or violates target model limits** (e.g., `XHIGH` → `gemini-4-carbon` or `gpt-6.1-terra`; `MINIMAL`/`OFF` → AI Studio / Antigravity Gemini 4; `On` / `budget: 0, includeThoughts: true` → AI Studio Gemini 4; `MEDIUM` → `glm-5.3`; any thinking → `minimax-m3.1-flash`) | Under `Match incoming` (`None`), Step A/B promotes `generation_config` → `generationConfig` and clamps safely (`XHIGH -> HIGH` on `carbon`/`terra`/`luna`, `OFF/MINIMAL -> LOW` on AI Studio & Antigravity Gemini 4/3.8, `On` strips `thinkingBudget: 0` and omits `thinkingLevel` while keeping `includeThoughts: true` on AI Studio, `Levels` preference list on Ollama, omitted on `None` models) while stripping conflicting `thinkingBudget`. Under explicit `target_thinking_level: Some(...)`, unsupported levels are rejected at save/validate time (`validate_target_thinking_level`) and disabled/reset in the Settings UI. |
| **CloudCode `sessionId` / internal fields inside `request` for AI Studio** | Explicit `GenerateContentRequest` key allowlist (`contents`, `systemInstruction`/`system_instruction`, `tools`, `toolConfig`/`tool_config`, `generationConfig`/`generation_config`, `safetySettings`/`safety_settings`, `cachedContent`/`cached_content`) strips all CloudCode-internal fields before calling `GeminiProvider::forward_gemini`, preventing `400 INVALID_ARGUMENT` unknown-field rejections from strict proto3 JSON decoding at `generativelanguage.googleapis.com`. |
| **Foreign CloudCode `thoughtSignature` sent to AI Studio** | Tier 2 `thought_sig` retry in `routes/cloudcode.rs` (reusing `routes/thought_sig.rs`) catches `400 INVALID_THOUGHT_SIGNATURE` / missing signature, strips foreign signatures, injects `"skip_thought_signature_validator"` on first `functionCall`, and retries once. |
| **Target capability/context mismatch** (e.g., 1M built-in mapped to `gpt-oss:120b` 131K, PDF/video sent to Codex/Ollama, or `responseSchema` sent to Ollama) | Editor displays non-blocking capability hint (`131K context`, `No PDF/video`); at runtime `CodexProvider` / `OllamaProvider` returns its existing actionable `400` (`InvalidRequest`) wrapped safely as HTTP `400` JSON. |
| **Hybrid Mode inactive (`!hybrid_active` or proxy disabled)** | Built-in calls never reach `companion-proxy`. Settings shows inline `.status-line.warn` (`Reopen Antigravity (⌘Q)...`) and `ui/src/state.ts` + `ui/src/banners.ts` ensure Priority 3/4 banners & Settings attention dot alert the user whenever any enabled `model_mappings` rule exists (even with zero BYOM providers configured). |
| **Streaming disconnect or upstream error** | Mid-stream upstream error aborts cleanly without recording partial usage (`UsageTeeStream.errored = true`); mid-stream HTTP `200` SSE `{"error": ...}` frames (Codex/Ollama) pass through unwrapped (`data: {"error":...}\n\n`); upstream `4xx`/`5xx` passes status and body through cleanly without wrapping error body as `{"response": ...}`. |
| **Duplicate source rule or self-loop (`gemini-4-hydrogen -> antigravity:gemini-4-hydrogen`)** | Rejected both client-side in inline editor validation and server-side in `Config::validate()` / `apply_patch()`. |

---

## 8. Phased Incremental PR Plan & Single-Owner Test Matrix

Aligned with [`docs/design/testing-strategy.md`](../design/testing-strategy.md) and `.agents/skills/cuj-testing/SKILL.md`:

| Phase / PR | Scope & Crates | Authoritative Single-Owner Test Layer |
| --- | --- | --- |
| **PR 1: Core Schema, Capabilities & Redaction** | `companion-core`: `TargetThinkingLevel`, `ModelMappingRule` (with `target_thinking_level: Option<TargetThinkingLevel>`), `MappingTargetProvider`, `Config.model_mappings`, `ConfigPatch`, `normalize_model_mappings` (ASCII case-folding for `source_model` + `target_model` & curated normalization), case-insensitive `find_curated_codex_model`/`find_curated_ollama_model`, `is_codex_model`/`is_ollama_model` target validation, `supported_target_thinking_levels` + `validate_target_thinking_level`, `CuratedGeminiModel` thinking levels, `RedactedConfig`; `companion-core::usage::sqlite` `model_display_name` reconciliation fix + `mapped_from_model` (`USAGE_DB_SCHEMA_VERSION` bump or `PRAGMA table_info` read-only guard in `usage/session.rs`) | **Layer 2 (`cargo test -p companion-core --lib`):** serde defaults & round-trip (`target_thinking_level` omitted when `None`), max-64 bound, ASCII case-folding + placeholder canonicalization + mixed-case targets (`"GPT-6.1-Terra"`, `"GLM-5.3"`), `is_codex_model`/`is_ollama_model` rejection (`gpt-oss-120b` on Codex, `phi4:14b` on Ollama), `validate_target_thinking_level` matrix (`Off` rejected on Gemini/`glm-5.3`, `Xhigh` rejected on `carbon`/`terra`/`luna`, `Bool` vs `Levels` vs `None`), self-loop/duplicate rejection, `sqlite.rs` display name preservation across 1st/2nd LS polls & same-provider mappings, `query_session_usage` read-only safety |
| **PR 2: Proxy & Provider Thinking Translation** | `companion-providers`: `codex/translate.rs` `extract_reasoning_config(model, root)` (numeric `4`, `5\|100`, `6\|200`, `"xhigh" -> "high"` clamp for `gpt-6.1-terra`/`gpt-6-luna`, and returning `None` for `{ "includeThoughts": false }` without `thinkingLevel`/`thinkingBudget` so empty `include: ["reasoning.encrypted_content"]` is not emitted); `companion-proxy`: `ActiveProvider.model_mappings`, `routes/cloudcode.rs` base-model matching (canonical + dynamic placeholder fallback) + `generation_config` → `generationConfig` promotion/merge + Step A/B thinking extraction, clamping & explicit override (`gemini` including `On` stripping `thinkingBudget: 0`, `openai-codex`, `ollama`, `antigravity` `Off`/`Minimal` → `LOW` & Gemini-only guard) + unwrap allowlist + S3 isolation (`ProviderError::MissingApiKey -> 401` preserving `GEMINI_API_KEY` fallback) + Tier 2 `thought_sig` + event-buffered (`DEFAULT_MAX_SSE_EVENT_BYTES`) SSE/unary `{"response": ...}` re-wrap + `UsageTeeStream` target attribution | **Layer 2 (`cargo test -p companion-providers --lib` & `cargo test -p companion-proxy --lib`):** Codex numeric codes, `xhigh -> high` clamping on `gpt-6.1-terra`/`gpt-6-luna`, and `includeThoughts: false` returning `None`; unmapped S4 pass-through; base-model rule matching incoming `-low`/`-xhigh`/numeric `thinkingLevel`/budget; `generation_config` snake-case promotion; `Match incoming` clamping (`XHIGH -> HIGH` on `carbon`/`terra`, `MINIMAL/OFF -> LOW` on AI Studio & Antigravity Gemini 4/3.8, `On` stripping `thinkingBudget: 0` on AI Studio, `Bool`/`Levels`/`None` on Ollama); explicit `target_thinking_level` overrides (`Off`, `On`, `Low..Max`) + `thinkingBudget` stripping; `antigravity` non-Gemini payload guard (`claude-opus-5-5` untouched); allowlist, `thought_sig` retry, S3 header isolation, SSE/unary re-wrap, hot-reload |
| **PR 3: Sidecar Snapshot & `save_settings`** | `companion-ui`: `SaveSettingsArgs.model_mappings` (`ModelMappingRulePatch` with `target_thinking_level`, `deny_unknown_fields`, `has_config_changes`), `SettingsSnapshot.builtin_models` (`MAX_BUILTIN_MODEL_SUGGESTIONS = 64`); `companion-cli::ls_collector`: `pub async fn catalog_entries(&self)` snapshot reader; `companion-cli::sidecar_ui`: bounded `usage.db` + `ls_collector` + static built-in discovery | **Layer 2 (`cargo test -p companion-ui` & `companion-cli`):** `save_settings` persistence (including `target_thinking_level: None` vs `Some(...)` & invalid thinking rejection) + `0600` atomic write + `deny_unknown_fields` rejection + `LsCollectorHandle::catalog_entries` + bounded `builtin_models` aggregation including uncatalogued `gemini-3.5-flash-lite` |
| **PR 4: Aux Panel Settings UI & E2E Canary** | `ui/`: `select.inp` styles in `style.css`, `Model mapping` card + `#map-dst-thinking` capability-filtered selector & zero-bloat `.map-row` override badge in `settings.ts`, `types.ts` (single-source thinking capabilities + accurate `gpt-6.1-terra`/`gpt-6-luna` `meta` without `XHigh`) + `main.ts` handlers (no catalog-refresh nag), `state.ts` + `banners.ts` (`suppressProxySetupNags` / `chooseInitialTab` / `needsSettingsAttention` for enabled `model_mappings`), `ui/tests/` fixtures & behavioral tests, `ui/dist/index.html` rebuild; `e2e/`: 1 opaque-box CUJ test | **Layer 3 (`npm --prefix ui test` + `typecheck` + `build`) & Layer 4 (`e2e/run_e2e.py`):** Settings UI add/toggle/edit/remove, dynamic `#map-dst-thinking` option filtering & reset on target change, disabled control on `None` models, row badge only on explicit override, validation parity (`is_codex_model`/`is_ollama_model`), `state.ts`/`banners.ts` checks, S5/contrast checks; 1 E2E canary saving a mapping with `target_thinking_level` via `/_api/save_settings` and verifying `/v1internal:streamGenerateContent` routes to mock target with expected thinking payload and `usage.db` attribution |
