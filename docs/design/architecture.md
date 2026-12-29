---
status: canonical
last_verified: 2026-12-29
---

# `agy-companion` Architecture Specification

> **Status:** Canonical (`v0.2.x` baseline)
> **Scope:** Antigravity plugin + Rust local proxy sidecar + Sidecar Web UI + cross-platform npm/PyPI distribution.

---

## 1. Naming, Positioning & SEO/ASO Discovery

Follows the Antigravity CLI community convention (`agy-resume`, `agy-export`, `agy-discord-mcp`) for short daily CLI ergonomics while keeping full `"Google Antigravity"` visibility for human search (Google, GitHub, npm, PyPI) and agent marketplace search (`search_marketplace`):

| Surface | Value | Purpose |
| --- | --- | --- |
| **Repo / npm / PyPI / Plugin `name`** | `agy-companion` | Short, memorable install & run UX (`npx agy-companion`, `uvx agy-companion`). |
| **npm platform binary packages** | `@agy-companion/<os>-<arch>` | Scoped org packages (the `esbuild` / `turbo` / `oxlint` pattern) under `optionalDependencies`; prevents squatting and keeps npm search clean. |
| **Plugin `displayName` & user-facing brand** | `Antigravity Companion` | Unified product brand across Antigravity UI cards, Marketplace listings, Sidecar Web UI header, sidecar (`Antigravity Companion Proxy`), and CLI `models` labels. |
| **Plugin `description` & keywords** | *"Bring your own models (BYOM) and track token usage and costs in Google Antigravity (agy). Runs a local Rust proxy sidecar for Gemini API (with context caching), Ollama Cloud, and more."* | Covers high-intent human & agent substrings (`antigravity`, `agy`, `byom`, `model`, `proxy`, `sidecar`, `gemini`, `cache`, `ollama`, `usage`, `cost`, `companion`). |
| **CLI binaries (`bin` / `scripts`)** | `agy-companion` + short alias `agyc` | Natural everyday command (`agy-companion serve`, `agyc doctor`, `agyc usage`). |

---

## 2. Antigravity Integration Surfaces & Plugin Architecture

| Antigravity Surface | Official Custom Endpoint Hook | Wire Format | How `agy-companion` Integrates |
| --- | --- | --- | --- |
| **Antigravity CLI (`agy`)** | `modelProvider: "gemini"` + `GEMINI_API_KEY` + `GOOGLE_GEMINI_BASE_URL` + `customModelsConfig` (`gemini-api://<base_url>/models/<model>`) | **Gemini API** | Native `/model` picker entries pointing directly at `http://127.0.0.1:<port>`. |
| **IDE Extensions** (Xcode, Zed, JetBrains, etc.) | `"auth": { "type": "gemini-api-key" }` + `GOOGLE_GEMINI_BASE_URL` | **Gemini API** | Points directly at local `agy-companion` proxy. |
| **Antigravity SDK** | `GEMINI_API_KEY` + `GOOGLE_GEMINI_BASE_URL` | **Gemini API** | Points directly at local `agy-companion` proxy. |
| **Antigravity App (desktop)** | Manages plugin **Sidecars** (`has_web_ui: true`); no documented `customModelsConfig` yet | **Gemini API** (when exposed) | Sidecar manages `agy-companion serve`, which hosts both the local proxy and the native **Sidecar Web UI** in the side panel (`aux_pane`) and full-page sidebar (`global`). |

### Plugin Bundle Components (Single Rust Binary)

| Component | Path | Role |
| --- | --- | --- |
| **Sidecar & Web UI** | `plugin/sidecars/proxy/sidecar.json` | Launches `agy-companion serve` (`has_web_ui: true`) on `127.0.0.1:<port>` with automatic restart and logs under `~/.gemini/antigravity/sidecar_data/`. Serves both the local proxy and the embedded single-file Sidecar Web UI (`sidecar_ui/mod.rs`) with `X-Sidecar-Token`-gated `/_api/*` endpoints and `token`-gated `GET /_bridge/v1/ls-snapshot`. |
| **MCP Quota Status Server** | `plugin/mcp_config.json` | Launches `agy-companion mcp` as a local per-session `stdio` MCP server (handling JSON-RPC 2.0 locally and calling `:24141` `GET /_bridge/v1/provider-status` via `0600` `mcp-bridge.json`; returns an `isError: true` tool error when `:24141` is offline). Exposes a single read-only tool (`provider_status` under `agy-companion_mcp`). |
| **Skill (`companion`)** | `plugin/skills/companion/SKILL.md` | Guides `customModelsConfig` setup, opens the Settings panel, runs health checks (`agy-companion doctor`), and inspects status/usage. |
| **Skill (`lead-worker`)** | `plugin/skills/lead-worker/SKILL.md` | Slash-command-only cross-session Lead delegation & independent review skill; queries `provider_status` for live readiness, quotas, credit balances, and cooldowns before resolving model IDs via `GetCascadeModelConfigData`. |
| **Skill (`worker`)** | `plugin/skills/worker/SKILL.md` | Companion slash-command-only Worker protocol skill loaded by the Worker on `T-001` (`[ACK]`, `[PROGRESS]`, `Publish Policy`, `[REPORT]`, review verdicts, Lead-only provider routing). |

---

## 3. Repository Layout & Zero-Prereq Distribution

### Distribution Channels (No Node or Python Required at Runtime)

The core artifact is a standalone, zero-dependency native Rust binary built once per target (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`, `win32-x64`). The `ui/` frontend compiles to a single HTML file at build time and embeds into `companion-ui` via `include_str!`. End users need **zero** Node, Python, or Rust installed at runtime:

| Channel | Runtime Required | How It Works |
| --- | --- | --- |
| **Plugin launcher** *(zero-prereq default)* | None | POSIX launcher (`plugin/scripts/run-companion.sh`) used by `sidecar.json` (`serve`): checks (1) version-matched installed/cached binary in `${PLUGIN_DATA}/bin/` (`$XDG_DATA_HOME/agy-companion/bin/`) before `$ANTIGRAVITY_EXECUTABLE_DATA_DIR/bin/`, (2) `agy-companion` on `$PATH`, or (3) auto-downloads the SHA-256-verified binary from GitHub Releases on first run. |
| **Direct binary / install script / Homebrew** | None | `curl -fsSL ... \| sh` (same pattern as `agy` CLI). |
| **npm** (`esbuild` / `turbo` / `oxlint` pattern) | Node (only if chosen) | Unscoped meta-package `agy-companion` + scoped `@agy-companion/<os>-<arch>` `optionalDependencies` + thin `bin/agy-companion.js` `execFileSync` shim. |
| **PyPI** (`ruff` / `uv` pattern) | Python / `uv` (only if chosen) | `maturin` (`bindings = "bin"`) platform wheels shipping the same binary + thin Python launcher. |

### Repository Tree

```text
agy-companion/
├── AGENTS.md                         # Canonical agent contract
├── .agents/                          # Antigravity repo rules & skills
├── Cargo.toml                        # Cargo workspace root (single version source of truth)
├── Cargo.lock
├── crates/
│   ├── companion-core/               # Core Rust domain & safe filesystem primitives:
│   │                                 #   nested v1 config (incl. custom_endpoints[]), fs_safe TOCTOU/atomic guards,
│   │                                 #   auth/ AuthStore (incl. 0600 auth/custom-<id>.json), quota stores,
│   │                                 #   custom_endpoints/ (ChatCompletionCapabilities & preset registry),
│   │                                 #   update policy, protocol wire DTOs, validation, provider catalogs, redaction,
│   │                                 #   models/routing/{mod,tests}.rs (CanonicalModelRef & unified slug codec),
│   │                                 #   usage/{mod,sqlite,query,session,agy_projects}, and shell hooks
│   ├── companion-providers/          # Upstream provider adapters (raw reqwest + rustls, direct 1-hop Gemini <-> Provider):
│   │                                 #   gemini (GeminiAdapter<AiStudioDialect>: canonical normalization, agyc:aistudio:v1: isolation, SSE/unary fast-path)
│   │                                 #   responses (reusable ResponsesAdapter + ResponsesDialect)
│   │                                 #   codex (CodexProvider composing ResponsesAdapter<CodexDialect> + ChatGPT OAuth/quota)
│   │                                 #   ollama (OllamaProvider: Ollama Native Cloud + keyless Local modes & live discovery)
│   │                                 #   chat_completions (reusable ChatCompletionAdapter + ChatCompletionDialect)
│   │                                 #   anthropic_messages (reusable AnthropicMessagesAdapter + AnthropicMessagesDialect; ExtraUsageSlot cache_write_tokens sideband)
│   │                                 #   openrouter (OpenRouterProvider composing ChatCompletionAdapter + /models & /key)
│   │                                 #   opencode_go (OpenCodeGoProvider: ChatCompletionAdapter + ResponsesAdapter + AnthropicMessagesAdapter dialects, live catalog)
│   │                                 #   custom_openai (CustomOpenAiProvider composing ChatCompletionAdapter + smart base URL norm + /models discovery)
│   │                                 #   ls_client (Antigravity Language Server RPC client)
│   ├── companion-proxy/              # Axum/Hyper local HTTP server, parse_routing_slug() dispatch, SSE tee, CloudCode catalog, /api/stats,
│   │                                 #   per-provider 429 cooldowns, and plain REST GET /_bridge/v1/provider-status bridge
│   ├── companion-ui/                 # Embedded Sidecar Web UI (`ui/dist/index.html` via include_str!,
│   │                                 #   SettingsSnapshot/UsageSummary DTOs, redacted settings & custom endpoint handlers)
│   └── companion-cli/                # Single binary `agy-companion` (`serve` [proxy + sidecar_ui], `mcp`, `install`,
│                                     #   `uninstall`, `integration`, `hook-env`, `launch`, `models`, `doctor`)
├── ui/                               # Sidecar Web UI frontend (zero-runtime-dep Vite + TypeScript + vite-plugin-singlefile)
│   ├── package.json                  # Build-time only; outputs single HTML file embedded into companion-ui
│   └── src/                          # Monitor, Usage & Settings panels, same-origin /_api/* transport, theme tokens
├── packages/
│   ├── npm/
│   │   ├── agy-companion/            # Meta package: package.json (`optionalDependencies`: @agy-companion/*) + bin/agy-companion.js
│   │   └── platforms/                # Per-target package generator (`@agy-companion/<os>-<arch>`)
│   └── python/
│       ├── pyproject.toml            # Maturin `bindings = "bin"` -> PyPI `agy-companion`
│       └── python/agy_companion/     # Thin Python launcher shim
├── plugin/                           # Distributable Antigravity plugin (`agy plugin validate --strict ./plugin`)
│   ├── plugin.json                   # Manifest (version synced from Cargo.toml, `"logo": "assets/logo.svg"`)
│   ├── mcp_config.json               # Read-only MCP server (`mcpServers.mcp` -> `bash scripts/run-companion.sh mcp`)
│   ├── assets/
│   │   └── logo.svg                  # Bundled standalone SVG plugin icon (128x128, light/dark legible)
│   ├── README.md                     # Pre-install / Marketplace docs
│   ├── scripts/
│   │   └── run-companion.sh          # Zero-prereq binary resolver & launcher (used by sidecar.json and mcp_config.json)
│   ├── sidecars/
│   │   └── proxy/
│   │       └── sidecar.json          # Launches `run-companion.sh serve` (`has_web_ui: true`) managed by Antigravity App
│   └── skills/
│       ├── companion/
│       │   └── SKILL.md              # Open settings panel, configure customModelsConfig, run doctor
│       ├── lead-worker/
│       │   └── SKILL.md              # Cross-session Lead delegation & independent review skill
│       └── worker/
│           └── SKILL.md              # Companion Worker reply & evidence protocol skill
├── docs/
│   ├── design/                       # Canonical design specs
│   ├── proposals/                    # Active feature proposals
│   └── decisions/                    # ADRs
└── scripts/
    └── agent_check.sh                # Local Gate 1: repo checks + cargo test + version sync + agy plugin validate --strict ./plugin
```

### Cargo Profiles (`Cargo.toml`)

- **`[profile.dev]`**: Sets `debug = "line-tables-only"` for workspace crates and `[profile.dev.package."*"] debug = false` for external dependencies. This keeps local `target/debug/` artifacts smaller and link times faster while preserving full `file:line` panic and test backtraces. For `lldb` sessions that need local variable inspection, override per invocation with `CARGO_PROFILE_DEV_DEBUG=2`.
- **`[profile.release]`**: Uses `lto = "thin"` and `strip = "symbols"`.

---

## 4. Core Proxy Pipeline: Single Inbound Schema, Unified Routing Slug & Direct Adapters

Because Antigravity CLI, IDE extensions, and SDK all speak **one inbound wire format — the Gemini API** (`/v1beta/models/{slug}:generateContent` & `:streamGenerateContent`) — **no Canonical IR is needed**. Direct 1-hop `Gemini ↔ Provider` adapters already scale `O(N)`, halve boilerplate, and avoid losing Gemini-native fields (thought signatures, `parts`, `cachedContent`) through a middle struct.

```mermaid
flowchart LR
    Caller["Antigravity CLI / IDE / SDK (Gemini API inbound)"] --> Router["companion-proxy routes/gemini.rs (127.0.0.1:24141)<br/>parse_routing_slug() -> exhaustive match ProviderId"]
    Router -->|"ProviderId::Gemini<br/>(forward full gemini--&lt;upstream&gt;[~e&lt;effort&gt;] slug)"| GeminiAdapter["GeminiAdapter&lt;AiStudioDialect&gt;<br/>(canonical normalize + agyc:aistudio:v1: SSE/unary)"]
    Router -->|"Codex / OpenRouter / OpenCode Go / CustomOpenAi<br/>(upstream_model + Option&lt;RoutingEffort&gt;)"| Adapter["Direct 1-Hop Adapter (Gemini to Provider)"]
    Router -->|"ProviderId::Ollama / OllamaLocal<br/>(upstream_model + Option&lt;RoutingEffort&gt;)"| OllamaNative["OllamaProvider<br/>(/api/chat NDJSON/unary)"]
    GeminiAdapter --> Gemini["Gemini API (generativelanguage.googleapis.com)"]
    Adapter -->|"ChatCompletions"| Chat["ChatCompletionAdapter<br/>(/chat/completions)"]
    Adapter -->|"Responses"| Resp["ResponsesAdapter<br/>(/openai/v1/responses)"]
    Adapter -->|"Messages"| Msg["AnthropicMessagesAdapter<br/>(/anthropic/v1/messages)"]
    Chat --> Upstream["Upstream Provider (OpenRouter / OpenCode Go / Custom Endpoints)"]
    Resp --> Upstream["Upstream Provider (Codex / OpenCode Go / Responses)"]
    Msg --> Upstream["Upstream Provider (OpenCode Go / Messages)"]
    Gemini -.->|"usageMetadata"| Sink["UsageSink Trait (SqliteUsageSink)"]
    Upstream -.->|"token counts"| Sink
    OllamaNative -->|"POST /api/chat"| OllamaUp["Ollama Cloud (ollama.com) / Local Ollama (127.0.0.1:11434)"]
    Msg -.->|"ExtraUsageSlot: cache_write_tokens"| Sink
    UI["Antigravity Sidecar Web UI (Aux Pane / Global)"] <-->|"redacted config + health/stats"| Router
```

### Unified Bijective Wire Routing Slug ([ADR 0003](../decisions/0003-canonical-model-routing-slug.md))

| Component | Contract |
| --- | --- |
| **Canonical types (`companion-core/src/models/routing/`)** | `ProviderId` (`Gemini` / `OpenAiCodex` / `Ollama` / `OllamaLocal` / `OpenRouter` / `OpenCodeGo` / `CustomOpenAi`), `CanonicalModelRef { provider, upstream_model, endpoint_id }`, `RoutingEffort` (`Off`, `On`, `Minimal`, `Low`, `Medium`, `High`, `XHigh`, `Max`), and `RoutedModel { target, effort }`. |
| **Wire slug format** | `<provider_code>--<escaped_upstream>[~e<effort>]` with provider codes `gemini`, `codex`, `ollama`, `olocal`, `or`, `ocgo`, plus `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` (`endpoint_id` forbids `--` and `~`); bijective escapes `~` → `~0`, `/` → `~s`, `:` → `~c`; optional `~e<effort>` suffix; bounded printable ASCII (`<= 256` bytes, no `?`, `#`, `\`, `%`, `;`, `/`, `..`). |
| **Single parse & dispatch boundary (`routes/gemini.rs`)** | `parse_routing_slug()` validates and decodes once before an exhaustive `match routed.target.provider`. Malformed known `<provider_code>--` slugs fail closed with `400` without falling back; unprefixed inputs delegate indefinitely to `parse_legacy_slug()` (bare Gemini/Codex/Ollama IDs and legacy `ocgo-<id>[-<effort>]`). |
| **AI Studio path rewrite** | For `ProviderId::Gemini`, `routes/gemini.rs` forwards the full `gemini--<upstream>[~e<effort>]` slug to `GeminiAdapter<AiStudioDialect>::forward_gemini`, which resolves `routed.effort` and rewrites the outbound path to `/v1beta/models/<upstream_model>:<action>[?query]` with no reactive `thought_sig` `400` retry; on the CloudCode return path, `routes/cloudcode.rs` invokes `routes/thought_sig.rs` (`sanitize_cloudcode_agyc_thought_signatures`) to strip foreign `agyc:*` signatures on generation requests. |
| **Catalog, CLI & attribution** | `cloudcode/catalog.rs` emits `modelUrl: "gemini-api://<routing_slug>"` and `companion-cli models --json` emits `models/<routing_slug>`, leaving `groupedModels` keys (`companion/<id>`) and `MODEL_PLACEHOLDER_M*` slot tables untouched and keeping `GET /v1beta/models` legacy-compatible (`models/gemma4:31b`, `models/ocgo-*`). `ls_collector/catalog.rs` decodes `model_url` via `parse_routing_slug()` first before legacy fallback heuristics. |
| **Rolling-alias resolution (`deepseek-v4.1-flash`)** | Rolling models that update checkpoints in place under one version expose only each provider's latest checkpoint in code catalogs while storing version-less `"deepseek-v4.1-flash"` in `config.json` and picker keys/`modelUrl`s (migrating legacy snapshot IDs on load with deduplication). `companion_core::resolve_upstream_model()` resolves `"deepseek-v4.1-flash"` (and cached legacy snapshots) at request time to the concrete upstream ID (`deepseek-v4.1-flash:1214` for Ollama, `deepseek/deepseek-v4.1-flash-1214` for OpenRouter, `deepseek-v4.1-flash` for OpenCode Go), which `usage.db`, `openrouter-quota.db`, and `ProxyStats` record while Companion UI strips picker suffixes to render `"DeepSeek V4.1 Flash"`. |

If a second inbound format is ever added later, shared types can be factored into an IR when real duplication exists.

---

## 5. Provider Roadmap & Milestone 1 Design

### Milestone 1 (v1 Core): Gemini via API Key + Implicit Cache Observability + Aux Panel Settings UI

#### A. Proxy & Implicit Context Caching (Canonical Gemini Dialect)
- **Endpoint, Auth & Client:** Official Gemini API (`https://generativelanguage.googleapis.com/v1beta`, `x-goog-api-key` header — never `?key=` in URLs) via `GeminiAdapter<AiStudioDialect>` (`reqwest` + `rustls`, TLS ALPN HTTP/2 with `15s`/`10s` `while_idle` keepalive, zero compression, and a 15-minute streaming read timeout matching Gemini 4 guidance for long thinking turns).
- **Deterministic Prefix Stability & Implicit Cache Preservation:** Gemini 2.5, 3, and 4 enable **implicit caching by default** (95% discount on Gemini 4 cache hits; explicit `cachedContents` is not supported on Gemini 4 Argon and onward). `gemini/request.rs` normalizes generation payloads (unwrapping CloudCode envelopes, deduplicating camel/snake keys, normalizing per-model `thinkingConfig` with `XHIGH` clamped to `HIGH` outside Helium/Neon/Hydrogen) and serializes via `BTreeMap` (`serde_json::to_vec`) for deterministic turn `1..N` prefix stability while leaving `cachedContent` and `tools[].functionDeclarations[].parameters` untouched.
- **Proactive `agyc:aistudio:v1:` Thought Isolation & Streaming Fast-Path:** `gemini/sse.rs` (`GeminiSseTranslator`) and `gemini/response.rs` wrap AI Studio `thoughtSignature` values as `base64("agyc:aistudio:v1:" + raw_bytes)` on egress, while non-signature SSE events take a zero-copy raw pass-through fast-path (and `> 16 MiB` non-signature events fall back to raw pass-through; rewritten `> 1 MiB` events carrying `usageMetadata` split `usageMetadata` into a compact trailing SSE frame for `2 MiB` `SseUsageTracker` safety). On ingress, `gemini/request.rs` unwraps `agyc:aistudio:v1:`, strips foreign provider/CloudCode signatures, prunes empty carrier parts, and injects `skip_thought_signature_validator` on the first unsigned `functionCall`—eliminating reactive `400` retries and preserving implicit cache prefixes across turns. Conversely, `routes/thought_sig.rs` strips `agyc:*` signatures on CloudCode generation paths (`routes/cloudcode.rs`) with a zero-copy fast-path when absent.
- **Placeholder Slot Fidelity:** Base curated Gemini models keep their existing `M334..=M350` bindings (Hydrogen `M334..=M337`); Gemini Helium variants are pinned to `M1000..=M1003` in their own disjoint `M1000..=M1099` band and admitted independently of the `M334..=M399` budget; curated Ollama Cloud `Levels { allow_disable: true }` `Off` variants are pinned to `M1100..=M1103` in `M1100..=M1199`; and custom OpenAI-compatible endpoints occupy the disjoint `M1200..=M1299` band so `M334..=M1199` slots stay completely unshifted.
- **Incremental Usage & Cache Observability:** Stream SSE frames incrementally to `agy` without buffering to EOF while tee-ing `usageMetadata` (`promptTokenCount`, `candidatesTokenCount`, `cachedContentTokenCount`, `thoughtsTokenCount`) into in-memory rolling stats (`GET /api/stats`) and the WAL-mode `SqliteUsageSink` (`usage.db`).
- **Live End-to-End Verification:** Verify live against the local `agy` binary via `GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:<port>`.

#### B. Aux Panel Settings UI (`companion-ui` + `sidecar_ui.rs` + `ui/`)
- **Surfaces:** Registered with `aux_pane` (side panel `+` menu / beside chat) and `global` (full-page from **Plugins** in left sidebar) entrypoints, themed with Antigravity host CSS variables (`--color-background-*`, `--color-text-*`, `--color-border-*`).
- **3-Tab Layout ([`aux-panel-ui.md`](aux-panel-ui.md)):**
  1. **Monitor:** Live session card (active model, context/compaction bar, call health strip, session cache/input/output tiles, estimated cost bar) + whole-tree **Usage by model** card.
  2. **Usage & Costs:** SQLite-backed `Today` / `7 days` / `30 days` analytics with `$` / `Tokens` toggle, daily chart, and `Provider` / `Project` / `Model` breakdowns.
  3. **Settings:** Multi-provider `.provider-stack` (**Google AI Studio**, **OpenAI Codex**, **Ollama Cloud**, **OpenRouter**, **OpenCode Go**, **Ollama Local**, **Custom Endpoints**), **Antigravity** subscription quota card, and collapsed **Advanced** (`Antigravity plan`, `Auto-check for updates`, Unix `Local proxy` toggle).
  4. **Pinned Header & Footer:** Version/update pill (`#version-popover`, `What's New`, one-click upgrade) and `● Live` footer health popover + right-side `XX MB RAM` readout.
- **Antigravity Subscription Overlay:** When the sidecar runs inside Antigravity (`ls_collector` present), `sidecar_ui.rs` overlays `antigravity_subscription` (`tier_name`, `email`, quota `groups` → `buckets` with `window` `5h`/`weekly`, clamped `remaining_fraction`, `resets_at_ms`, `disabled`) and `antigravity_subscription_state` (`"loading" | "ready" | "unavailable"`) onto `SettingsSnapshot`. Within each group, when `weekly` has `remaining_fraction <= 0.0`, `AntigravitySubscription::from_ls` (and the UI quota renderers for both Antigravity groups and active Codex limits) caps the `5h` window to `0%` (setting `disabled: true` when `5h` had remaining quota) while preserving `resets_at_ms` and isolating other groups. `AntigravitySubscriptionCache` calls LS `GetUserStatus` + `RetrieveUserQuotaSummary` concurrently in a background refresh behind a non-blocking stale-while-revalidate cache (`60s` healthy TTL, `15s` error TTL, guarded by `SubscriptionRefreshResetGuard`): cold sidecar reads return `(None, Some("loading"))`, consumer quotas return `(Some(sub), Some("ready"))`, transient LS errors preserve any previously loaded value (`"ready"` stale-while-error) or surface `(None, Some("unavailable"))` when cold, `Unauthenticated` clears cached state to `(None, Some("unavailable"))`, and authoritative `Ok(None)` (missing consumer `userTier` or empty quota summary) as well as standalone runs (`ls_collector` absent) omit both fields so organization/pay-as-you-go accounts and standalone runs never show the card. The LS response is the source of truth for gating; the proxy's `account_plan` routing setting is not consulted. Email is never logged (`Debug` redacts it, and cache errors log fixed `tracing::debug!` strings only).

#### C. Configuration, Usage Data Paths & Atomic Persistence

Path resolution lives in pure, deterministic helpers in `companion-core` and applies identically across `serve`, `doctor`, and `models`:

**Resolution Precedence:**

| Artifact | Precedence (Highest → Lowest) | Validation & XDG Rules |
| --- | --- | --- |
| **Config file** | 1. `--config <path>` CLI flag<br>2. `AGY_COMPANION_CONFIG` env var<br>3. `$XDG_CONFIG_HOME/agy-companion/config.json`<br>4. Platform default (table below) | Non-secret settings only (`providers.*` model preferences, `providers.custom_endpoints[]`, proxy port, launcher auto-start). Explicit overrides (`--config`, `AGY_COMPANION_CONFIG`) and `XDG_CONFIG_HOME` values are validated via `fs_safe::validate_path` and platform-aware traversal/NUL checks (any `..` traversal or NUL byte fails closed with `CoreError::Fs(FsError::...)`, even on relative traversal payloads). Per the XDG Base Directory Specification, unset, empty/whitespace, or benign relative `XDG_CONFIG_HOME` values (without `..` or NUL) are ignored and fall back to the platform default. Higher-precedence valid overrides short-circuit lower tiers. |
| **Auth credentials (`auth/`)** | Sibling `auth/` directory next to the resolved `config.json` (`auth/{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json`, managed via `AuthStore`) | Provider secrets live strictly outside `config.json` in `0700` `auth/` (`0600` atomic `auth/{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json`, `<= 64 KiB`). Symlinks, FIFOs, `..`, and NUL bytes fail closed via `fs_safe`. |
| **Usage & quota data directory** | 1. `config.usage_dir`<br>2. `$XDG_DATA_HOME/agy-companion/usage`<br>3. Platform default (table below) | `config.usage_dir` and `XDG_DATA_HOME` values reject `..` traversal and NUL bytes fail-closed with `CoreError::Fs(FsError::...)` (even on relative traversal payloads). Unset, empty/whitespace, or benign relative `XDG_DATA_HOME` values are ignored and fall back to the platform default. Stores WAL-mode SQLite databases (`usage.db` at `PRAGMA user_version = 4` per [`usage-accounting.md`](usage-accounting.md), plus sibling quota/pricing caches `codex-quota.db`, `ollama-quota.db`, and `openrouter-quota.db`) inside the resolved directory. |

**Platform Defaults:**

| Platform | Default Config & Auth Files | Default Usage Data Directory |
| --- | --- | --- |
| **macOS & Linux** (`#[cfg(not(windows))]`) | `~/.config/agy-companion/config.json` + `auth/{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json` *(intentional XDG default on macOS — no `~/Library/Application Support/` drift)* | `~/.local/share/agy-companion/usage` |
| **Windows** (`#[cfg(windows)]`) | `%APPDATA%\agy-companion\config.json` + `auth\{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json` *(via `dirs::config_dir()`, falling back to `%USERPROFILE%\.config\agy-companion\...` if unavailable)* | `%LOCALAPPDATA%\agy-companion\usage` *(via `dirs::data_local_dir()`, falling back to `%USERPROFILE%\.local\share\agy-companion\usage` if unavailable)* |

**Atomic Persistence & Platform Hardening (`Config::save_secure` & `FileAuthStore`):**
- Writes JSON to a unique sibling temp file, flushes with `sync_all()`, closes the handle, and atomically replaces the target via `fs::rename` (cleaning up the temp file on any error).
- **Unix (`#[cfg(unix)]`):** Creates missing parent directories with mode `0700` (`config` dir and sibling `auth/` dir) and enforces mode `0600` on `config.json`, `auth/{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json`, and SQLite database files (`usage.db`, `codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db`, `-wal`, `-shm`).
- **Windows (`#[cfg(windows)]`):** Relies on NTFS user-profile ACLs under `%APPDATA%` / `%LOCALAPPDATA%` and wraps `fs::rename` in a bounded retry (`3` attempts total with `25ms` → `50ms` backoff) retrying **only** on transient `ErrorKind::PermissionDenied` (such as concurrent reads or Windows Defender scans), immediately returning all other errors and removing the temp file only after failure.

### Milestones 2 & 3 (Deferred Until After M1): Codex Pro & Claude Subscriptions

- Deferred until Milestone 1 ships and stabilizes.
- M1 establishes a clean async `ProviderAdapter` trait in `companion-providers` so new backends plug into `companion-proxy` with zero router changes.
- When entering M2/M3, evaluate reference patterns (such as `openclaw`) alongside sanctioned options: official CLI subprocess adapters (`codex` / `claude`) and official API key adapters (`OPENAI_API_KEY` / `ANTHROPIC_API_KEY`).

### Milestone 4: Ollama Native (`OllamaProvider`) & Reusable `ChatCompletionAdapter` (`OpenRouterProvider`)

- Ollama Cloud supports Ollama Native (`/api/chat`, `/api/tags`, `/api/show`, `/api/balance`, `/api/usage`), OpenAI (`/v1/chat/completions`), and Anthropic (`/v1/messages`), **not** the Gemini API schema.
- **Ollama Native (`OllamaProvider`, Cloud & Local modes):** Direct 1-hop `Gemini ↔ Ollama Native` adapter (`POST /api/chat` NDJSON/unary, `GET /api/tags`, `POST /api/show`, `GET /api/balance`, `GET /api/usage`). **Ollama Cloud** (`OllamaMode::Cloud`) targets `https://ollama.com` with `Authorization: Bearer <OLLAMA_API_KEY>` in `0600` `auth/ollama.json` (`M365..=M399`, [ADR 0001](../decisions/0001-ollama-native-adapter.md)). **Ollama Local** (`OllamaMode::Local`, `ProviderId::OllamaLocal`, `olocal--`) connects keyless to `http://127.0.0.1:11434` (or remote `https://`), discovers installed chat models via `/api/tags` + `/api/show`, supports optional `num_ctx` and native `format` structured outputs, and allocates disjoint `M900..=M999` slots. See [`ollama-local-provider.md`](ollama-local-provider.md).
- **Reusable `ChatCompletionAdapter` + `OpenRouterProvider`:** Direct 1-hop composition-based `Gemini ↔ /v1/chat/completions` adapter parameterized by `ChatCompletionDialect` (`crates/companion-providers/src/chat_completions/`) serving **OpenRouter** (`auth/openrouter.json`, Policy 3 coding-fitness tagging, Tier 3 `zdr_only` enforcement, disjoint `M700..=M799` slots, bijective `or--` proxy slugs, `openrouter-quota.db`) and future OpenAI-compatible backends (DeepSeek, Groq, Together, LiteLLM, vLLM, Fireworks). See [ADR 0002](../decisions/0002-chat-completions-adapter-and-openrouter.md), [`openrouter-provider.md`](openrouter-provider.md), and [`aux-panel-ui.md`](aux-panel-ui.md).
- **OpenCode Go (`OpenCodeGoProvider`):** Subscription backend (`auth/opencode-go.json`, live public `GET /v1/models` catalog, disjoint `M800..=M899` slots, canonical `ocgo--<escaped>[~e<effort>]` routing slugs with legacy `ocgo-*` fallback, bare `upstream_model` usage accounting) whose chat-completions models run through `ChatCompletionAdapter` (`OpenCodeGoDialect`), Responses-only models run through `ResponsesAdapter` (`OpenCodeGoResponsesDialect`), and Anthropic Messages models run through `AnthropicMessagesAdapter` (`OpenCodeGoMessagesDialect`, `POST /anthropic/v1/messages` with `x-api-key` + `anthropic-version: 2023-06-01`, prompt caching, and `cache_write_tokens` tracking via the `ExtraUsageSlot` sideband into `usage.db`). See [`opencode-go-provider.md`](opencode-go-provider.md).
- **Custom OpenAI-Compatible Endpoints (`CustomOpenAiProvider`):** Multi-endpoint backend (`providers.custom_endpoints[]` in `config.json`, `0600` `auth/custom-<id>.json`, `ProviderId::CustomOpenAi`, bijective `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` slugs, `"custom:<endpoint_id>"` `usage.db` attribution, disjoint `M1200..=M1299` slots) composing `ChatCompletionAdapter<CustomOpenAiDialect>` with `ChatCompletionCapabilities` and declarative presets (`BUILTIN_CUSTOM_ENDPOINT_PRESETS`, starting with `deepseek`), smart base URL normalization (preserving `/v1`, `/api/v3`, `/api/paas/v4`, `/v1beta/openai`), keyless loopback support (`.no_proxy()`), and tolerant `GET /models` discovery with manual model fallback. See [`custom-openai-endpoints.md`](custom-openai-endpoints.md).

---

## 6. Usage, Upgrade Lifecycle & Open Follow-Ups

- **Usage & Cost Accounting:** See [`usage-accounting.md`](usage-accounting.md) for the single-source `usage.db` (`v4`) invariant, `query_session_usage` tree walk, `agy_projects.rs` attribution, and sibling quota/pricing DBs (`codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db`). Remaining CLI `usage` subcommand rollup work is tracked in [GitHub Issue #198](https://github.com/Jacksunwei/agy-companion/issues/198).
- **User Version Upgrades & Lifecycle:** See [`dock-launcher-and-install.md`](dock-launcher-and-install.md) for `UpdateScheduler` v2 (`update-state.json`), `upgrade.lock` (`start_token`), Unix `execve` self-convergence, and panel auto-reload. Remaining Windows sidecar self-convergence and automated `schema_version` config migrations are tracked in [GitHub Issue #199](https://github.com/Jacksunwei/agy-companion/issues/199) and [GitHub Issue #200](https://github.com/Jacksunwei/agy-companion/issues/200).

---

## 7. Security & Hardening Invariants

All Milestone 1 components enforce the following boundaries:

1. **Loopback-Only Binding:** `companion-proxy` MUST bind exclusively to `127.0.0.1` (never `0.0.0.0`).
2. **Secret Redaction & Storage:**
   - `POST /_api/get_settings` MUST NEVER return plaintext API keys — only nested redacted hints (`providers.gemini.api_key_configured: true, providers.gemini.api_key_hint: "AIza...9x2Q"`), and every `/_api/*` endpoint requires `X-Sidecar-Token` (`401`) and `application/json` (`415`).
   - Store secrets outside any workspace and outside `config.json` via `AuthStore` (`FileAuthStore` writing sibling `auth/{gemini,codex,ollama,openrouter,opencode-go,custom-endpoints}.json` via atomic temp-file + rename persistence alongside `Config::save_secure`): Unix enforces mode `0600` files / `0700` `auth/` and parent directories; Windows stores under user-profile ACLs (`%APPDATA%`) with a bounded retry (`3` attempts, `25ms` → `50ms` backoff) on transient `ErrorKind::PermissionDenied` during rename. Never log API keys or send them in URL query parameters (always use `x-goog-api-key`, `x-api-key`, or `Authorization: Bearer` header).
3. **Frontend XSS & CSP Discipline (`ui/`):**
   - Enforce a strict CSP on the Sidecar Web UI response; no external CDN scripts, no `localStorage`, and `fetch(` is allowed only in `ui/src/transport.ts` targeting same-origin `/_api/*` with `X-Sidecar-Token`.
   - Zero `innerHTML`, `outerHTML`, `document.write`, or `dangerouslySetInnerHTML` — build DOM strictly with `textContent`, `document.createElement`, and `replaceChildren`.
   - Persist edits eagerly via strict nested `save_settings` patches (`#[serde(deny_unknown_fields)]`, ensuring immediate persistence if the panel is closed).
4. **Upstream URL & Path Validation:**
   - Upstream remote base URLs must use `https://` (allow `http://127.0.0.1` / `http://localhost` only for local providers or tests).
   - Validate all explicit config/data paths (`--config`, `AGY_COMPANION_CONFIG`, `config.usage_dir`, `--data-dir`) and `XDG_CONFIG_HOME` / `XDG_DATA_HOME` values against traversal (`..`) and NUL bytes (fail-closed, including relative traversal payloads), while ignoring unset, empty/whitespace, or benign relative XDG env vars per the XDG Base Directory Specification; verify SHA-256 checksums before executing any binary downloaded by `plugin/scripts/run-companion.sh`.
5. **Minimal HTTP Method Surface & Headers:** Proxy exposes only required methods (`GET`, `POST`) and sets `X-Content-Type-Options: nosniff` and `Cache-Control: no-store` on internal `/health`, `/api/stats`, and `/_bridge/v1/provider-status` endpoints. `GET /_bridge/v1/provider-status` and `GET /_bridge/v1/ls-snapshot` enforce separate `0600` random 32-byte hex `token` Bearer secrets (strictly isolated from `X-Sidecar-Token` and `ANTIGRAVITY_CSRF_TOKEN`), while `agy-companion mcp` handles MCP JSON-RPC 2.0 locally over `stdio` and caps `:24141` bridge HTTP responses at `64 KiB` (`16 KiB` `provider_status` tool outputs).
6. **Zero Prompt, Response, or Conversation Content Retention (`C1`/`S9`):** Never persist, trace, retain beyond request flight, or log user prompts, completions, tool payloads, or conversation summaries in `usage.db`, quota DBs, `config.json`, in-memory DTOs/caches, or default diagnostics. See [`docs/CHARTER.md`](../CHARTER.md).

## 8. Outbound Provider Header Contract

All outbound provider and helper HTTP clients in `companion-providers` share `OUTBOUND_USER_AGENT` (`agy-companion/<version>`). Provider-specific attribution or gating headers stay isolated inside their respective provider modules and are never generalized across unrelated upstreams:

| Provider | Universal Header | Provider-Specific Headers (Scoped to Provider Module) |
| --- | --- | --- |
| **Google AI Studio (Gemini)** | `User-Agent` | `x-goog-api-key` |
| **OpenRouter** | `User-Agent` | `HTTP-Referer`, `X-Title` (OpenRouter App Attribution) |
| **OpenAI Codex** | `User-Agent` | `originator`, `version`, `OpenAI-Beta`, `ChatGPT-Account-Id`, `session_id` |
| **Ollama** | `User-Agent` | `Authorization: Bearer` (when API key configured) |
| **OpenCode Go** | `User-Agent` | `Authorization: Bearer` / `x-api-key`, `anthropic-version` (Messages API), `x-opencode-session` |
| **Custom OpenAI-Compatible** | `User-Agent` | `Authorization: Bearer` (optional; omitted on keyless endpoints) |

### CloudCode Request Header Policy

For CloudCode `/v1internal:*` pass-through traffic, the proxy selects the request header policy by target host:

- **Official Google CloudCode hosts (`https://daily-cloudcode-pa.googleapis.com`, `https://cloudcode-pa.googleapis.com`)**: filtered passthrough. All inbound end-to-end headers are forwarded (preserving multiple values) after stripping hop-by-hop headers, RFC `Connection`-nominated tokens, `Host`/`Content-Length` framing headers, browser `cookie`, local CSRF tokens (`x-antigravity-csrf-token`, `x-codeium-csrf-token`), and proxy-internal headers (`x-sidecar-token`). Route overrides still apply: metadata RPCs force `accept-encoding: identity`, and `strip_user_project` removes `x-goog-user-project` for Enterprise accounts. New Antigravity headers therefore forward automatically without allowlist churn.
- **Custom/non-official `cloudcode.upstream` targets**: strict `ALLOWED_REQUEST_HEADERS` allowlist (only first value per allowlisted header, printable ASCII only).
- Dropped header names (never values) are emitted as structured warning diagnostics for both policies.
