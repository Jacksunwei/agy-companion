---
status: canonical
last_verified: 2026-12-14
---

# Local Ollama Provider (`ollama-local`)

- **Status:** Canonical
- **Scope:** Native Local Ollama provider (`http://127.0.0.1:11434`), coexisting independently alongside Ollama Cloud (`https://ollama.com`) via `ProviderId::OllamaLocal`, `M900..=M999` placeholder slots, live `/api/tags` + `/api/show` discovery, keyless `/api/chat` translation, and the Aux Panel **Ollama Local** Settings card.
- **Related specs:** [Project Charter](../CHARTER.md), [ADR 0001: Ollama Native Adapter](../decisions/0001-ollama-native-adapter.md), [ADR 0003: Unified Canonical Model ID & Bijective Wire Routing Slug](../decisions/0003-canonical-model-routing-slug.md), [Architecture Specification](architecture.md), [Aux Panel UI Design Spec](aux-panel-ui.md), [Testing Strategy](testing-strategy.md).

---

## 1. Overview & Constraints

- **Goal:** Connect `agy-companion` directly to a local Ollama daemon (default `http://127.0.0.1:11434`) or a TLS-secured remote Ollama server (`https://`) over Ollama's **Native API** (`/api/chat`, `/api/tags`, `/api/show`), independently of and coexisting alongside Ollama Cloud.
- **Charter compliance ([`docs/CHARTER.md`](../CHARTER.md) `C1`–`C5`):**
  - Zero prompt, response, thinking text, or tool payload retention (`C1`).
  - Loopback-only proxy binding (`C2`).
  - Plaintext `http://` allowed **strictly** on loopback (`127.0.0.1` / `localhost`); any non-loopback host requires `https://`, redirects are disabled (`Policy::none()`), and loopback clients set `.no_proxy()` (`C3`).
  - Zero unsolicited `~/.gemini/config/config.json` mutation (`C4`).
  - `#![forbid(unsafe_code)]`, pure-DOM UI with zero `innerHTML`, and fail-closed validation (`C5`).
- **Backwards compatibility:** Zero shifts to existing `MODEL_PLACEHOLDER_M*` bindings (`M334..=M399`, `M700..=M799`, `M800..=M899`), `usage.db` remains at schema `v4`, and `config.json` omits `providers.ollama_local` when left at defaults.

---

## 2. Routing, Config & Slot Allocation

### 2.1 Canonical Routing (`crates/companion-core/src/models/routing/`)

- `ProviderId::OllamaLocal`:
  - Wire prefix: `"olocal"` (`olocal--<escaped_upstream>[~e<effort>]`).
  - Canonical `usage.db` / stats provider string: `"ollama-local"`.
- Upstream model syntax for `ProviderId::OllamaLocal` permits `/` and `:` (bijectively escaped as `~s` and `~c`, with `~` → `~0`) so Hugging Face and custom registry tags such as `hf.co/unsloth/Qwen3-8B-GGUF:Q4_K_M` or `qwen3:32b` round-trip safely through Go `url.Parse` and `/v1beta/models/<slug>:<action>`, while failing closed on `..`, whitespace, `?`, `#`, `\`, `%`, `;`, non-ASCII, and encoded slug length `> MAX_ROUTING_SLUG_LEN` (`256`).
- `routes/gemini.rs` dispatches `ProviderId::OllamaLocal` explicitly in its exhaustive `match`, returning `503` when disabled and never colliding with Ollama Cloud bare IDs.

### 2.2 Configuration (`crates/companion-core/src/config/ollama_local.rs`)

`OllamaLocalConfig` lives on `ProvidersConfig` with `#[serde(default, skip_serializing_if = "OllamaLocalConfig::is_default")]`:

| Field | Type | Default | Validation |
| --- | --- | --- | --- |
| `enabled` | `bool` | `false` | Gates catalog injection and active dispatch. |
| `base_url` | `String` | `"http://127.0.0.1:11434"` | `validate_upstream_url` (`http://` strictly loopback `127.0.0.1` / `localhost`, `https://` remotely; no userinfo/query/fragment/traversal). |
| `enabled_models` | `Vec<String>` | `[]` | Deduplicated, trimmed, routing-valid bare upstream model IDs (capped at `100` models). |
| `timeout_secs` | `u64` | `900` | Must be `> 0`. |
| `num_ctx` | `Option<u64>` | `None` | Optional override in `512..=16_777_216`. Omitted from JSON and `/api/chat` `options` when `None` so Ollama's own VRAM/Modelfile settings apply by default. |

No file in `auth/` is created or read for Local Ollama. `RedactedProvidersConfig` exposes `ollama_local` with `skip_serializing_if = "RedactedOllamaLocalConfig::is_default"`.

### 2.3 Disjoint Placeholder Enum Band (`crates/companion-proxy/src/cloudcode/slots.rs`)

- Claims **`MODEL_PLACEHOLDER_M900..=M999`** (`OLLAMA_LOCAL_ENUM_START = 900`, `OLLAMA_LOCAL_ENUM_END = 999`, 100 slots), immediately above OpenCode Go (`M800..=M899`); Gemini Helium occupies its own disjoint `M1000..=M1099` band above it.
- Uses atomic FNV-1a + linear probing (`assign_ollama_local_placeholder_enums`) so each enabled model's full thinking-variant set is admitted atomically without shifting `M334..=M899` or colliding with upstream `used_enums`.

---

## 3. Native Engine, Discovery & Translation

### 3.1 Parameterized `OllamaProvider` (`crates/companion-providers/src/ollama/`)

`OllamaMode` (`Cloud` | `Local`) reuses the native NDJSON/tool/thinking engine without duplicating framing or sanitization:

| Behavior | `OllamaMode::Cloud` | `OllamaMode::Local` |
| --- | --- | --- |
| **Auth header** | `Authorization: Bearer <key>` (`auth/ollama.json`) | Keyless (`OllamaAuthSource::None`; zero `Authorization` header, zero `auth/` I/O) |
| **Accepted slugs** | `ProviderId::Ollama` (`ollama--...` + legacy Cloud slugs) | `ProviderId::OllamaLocal` (`olocal--...` only) |
| **Health check (`Test`)** | `GET /api/balance` | `GET /api/tags` (`5s` timeout) |
| **Quota DB / polling** | `ollama-quota.db` (`/api/balance`, `/api/usage`) | None |
| **Structured outputs** | Rejects `responseSchema` / `application/json` (`400`) | Maps `application/json` → `"json"` and normalized `responseSchema` → Ollama native `format` (rejects invalid schemas with `400`) |
| **Thinking metadata** | `CURATED_OLLAMA_MODELS` static table | Live `LocalOllamaCatalogCache` (`/api/show`), defaulting to `OllamaThinkingSupport::None` when uncached |
| **`options.num_ctx`** | Omitted | Omitted when `None`; set to `num_ctx` when configured |

### 3.2 Live `/api/tags` + `/api/show` Discovery (`local_catalog.rs`)

- In-memory `LocalOllamaCatalogCache` (no SQLite DB) stores `LocalOllamaModelInfo` (`id`, `display_name`, `context_window`, `size_bytes`, `parameter_size`, `quantization_level`, `family`, `supports_tools`, `supports_vision`, `supports_thinking`, `thinking_levels`, `thinking_default`, `thinking_allow_disable`).
- Discovery runs `GET /api/tags` followed by bounded concurrent `POST /api/show` (`buffer_unordered(4)`) under a `5s` timeout. Authoritative `/api/show` `thinking` metadata takes precedence over `"thinking"` in `capabilities` ([ADR 0001](../decisions/0001-ollama-native-adapter.md)), and pure embedding/non-completion models are excluded from the picker catalog.
- Proxy startup warms the cache non-blockingly when `ollama_local.enabled == true`; `HotReloadProvider` also reconciles startup config races so sidecar `save_settings` updates take effect immediately on the active daemon.

---

## 4. Aux Panel UI, Picker & Privacy Boundary

### 4.1 Settings Card & Wire Endpoints

- **`POST /_api/get_ollama_local_models`** (token- and `application/json`-gated per `S2`) returns `GetOllamaLocalModelsResult` (`{ reachable, models, cached, error? }`), locked by Rust↔TS golden fixture [`ui/tests/fixtures/ollama_local_models.json`](../../ui/tests/fixtures/ollama_local_models.json).
- **`POST /_api/save_settings`** persists `providers.ollama_local` (including explicit JSON `null` to clear `num_ctx`). **`POST /_api/test_connection`** accepts `{ "provider": "ollama_local" }`.
- **Aux Panel card (`ui/src/ollama_local_settings.ts`):** Symmetric `.prov-card[data-provider="ollama-local"]` at the end of `.provider-stack` with enable `.ui-switch.is-ok`, status pill (`Off` / `Connected · N models` / `Offline`), accessible `<form>` for Base URL + optional `num_ctx` override (client-side post-interaction validation + `aria-invalid`), `Test` & `↻` buttons, `createModelChipStrip` with non-blocking `No tools` and `Missing` badges, `$0.00` rate tooltips, and `> 10`-model collapse toggle. Lazily fetches models only when enabled (zero boot traffic while Off).

### 4.2 Picker, Monitor, Usage & CLI

- **Model picker:** `<Display Name> (Ollama Local)` with Ollama family SVG icons (`data:image/svg+xml;utf8,...`) and `/api/show`-derived context window (or `num_ctx` override) + thinking submenus.
- **Monitor & Usage & Costs:** `provider = "ollama-local"` renders as **`Ollama Local`** and resolves to `$0.00` in `ui/src/pricing.ts` so mixed local + cloud sessions preserve exact total spend readouts.
- **CLI:** `agy-companion models --json` emits canonical `gemini-api://http://127.0.0.1:<port>/models/olocal--<escaped>` entries; `agy-companion doctor --json` passes with Local Ollama alone (no cloud API keys required).

### 4.3 Privacy & Security Boundary

- **Strictly local:** All prompts, code snippets, tool arguments/outputs, and completions sent to an `(Ollama Local)` model stay on `127.0.0.1` (`Antigravity → agy-companion → Local Ollama`) with zero retention in Companion (`C1`).
- **Antigravity Desktop host boundary:** In Antigravity Desktop, Companion injects picker entries by merging metadata into Google's `/v1internal:fetchAvailableModels` response and passes other host-initiated `/v1internal*` calls through to CloudCode; Antigravity itself may also make direct non-proxied calls (auth, telemetry, or built-in helpers). Users requiring strict air-gapped isolation should pair `agy` CLI (`customModelsConfig` + `GOOGLE_GEMINI_BASE_URL`) with OS-level network isolation.
