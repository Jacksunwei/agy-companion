---
status: canonical
last_verified: 2026-12-20
---

# OpenAI Codex Provider & Unified `auth/` Storage Design

> **Status:** Canonical (`v0.2.x`)
> **Scope:** Unified secret-free `config.json` + sibling `auth/` `AuthStore` across all providers (`gemini`, `codex`, `ollama`), one-click Aux Panel OAuth 2.0 PKCE login (`auth.openai.com`) with zero terminal required, direct 1-hop `Gemini GenerateContent ↔ OpenAI Codex Responses API` streaming translator, Antigravity model-picker injection (`M351..=M364` within `M334..=M399`), `codex-quota.db` rate-limit tracking, and Settings card.
> **Non-Goals (Current Baseline):** CLI `auth codex` subcommands (login happens directly from the Antigravity Aux Panel); `~/.codex/auth.json` token sharing (avoids rotating refresh-token conflicts); OS Keychain backend (deferred behind `AuthStore` until release binaries are code-signed); OpenAI Platform `OPENAI_API_KEY` billing mode (kept cleanly pluggable behind `CodexAuth`).

---

## 1. Motivation & Design Goals

1. **Bring ChatGPT Plus/Pro Codex subscriptions into Antigravity (OpenClaw pattern):** Let users sign in once with their existing ChatGPT Plus or Pro subscription via OAuth 2.0 PKCE (`auth.openai.com`) and select OpenAI Codex models directly inside Antigravity's native model picker—with working thinking-effort levels, tool calling, streaming reasoning summaries, and usage/cache telemetry—without paying per-token API fees or installing Node/Python/Codex CLI at runtime.
2. **Clean pre-release credential separation (`config.json` vs `auth/`):** Because `agy-companion` is unreleased, make the clean architectural break now with **zero legacy dual-read or migration baggage**:
   - `config.json` stores **non-secret settings only** (proxy port, enabled models, Antigravity plan, launcher auto-start).
   - All provider credentials live in a sibling `0700` `auth/` directory as `0600` atomic JSON files managed by a single `AuthStore` trait in `companion-core`.
   - Background Codex OAuth token refreshes write only `auth/codex.json`—never rewriting `config.json` or triggering proxy config hot-reloads.
3. **Zero external runtime dependencies & S1–S8 parity:** Preserve the single native Rust binary (`#![forbid(unsafe_code)]`), loopback-only network boundaries (S1), zero secret leaks (S2), SSRF defenses (S3), zero-compression streaming (S4), pure-DOM CSP-strict UI (S5), and XDG/Windows fail-closed path rules (S6).

---

## 2. Unified Credential Storage Architecture (`AuthStore`)

### 2.1 On-Disk Layout & Path Derivation

Credentials live in an `auth/` directory **sibling to the resolved `config.json`**:

```text
<config_dir>/                   # e.g. ~/.config/agy-companion/ or %APPDATA%\agy-companion\
├── config.json                 # Non-secret settings ONLY (proxy, cloudcode, provider model prefs)
└── auth/                       # 0700 dir (Unix) / user-profile ACL (Windows) — RejectSymlinkAndTighten
    ├── gemini.json             # 0600 atomic — Google AI Studio API key
    ├── codex.json              # 0600 atomic — ChatGPT/Codex OAuth tokens + non-secret account metadata
    ├── ollama.json             # 0600 atomic — Ollama Cloud API key (see ADR 0001)
    ├── opencode-go.json        # 0600 atomic — OpenCode Go API key (see opencode-go-provider.md)
    └── .codex-refresh.lock     # 0600 cross-process lock serializing rotating OAuth refresh-token grants
```

Runtime and telemetry state remains cleanly separated under XDG data (`~/.local/share/agy-companion/` or `%LOCALAPPDATA%\agy-companion\`): `usage/usage.db`, `usage/codex-quota.db`, `usage/ollama-quota.db`, `env.sh`, `proxy.pid`, `proxy.log`, `integration.lock`.

**Why sibling to `config.json`?**
Deriving `auth_dir = config_path.parent().unwrap_or(Path::new(".")).join("auth")` means every existing isolation mechanism (`--config <path>`, `AGY_COMPANION_CONFIG`, `XDG_CONFIG_HOME`) **automatically isolates credentials** with zero extra CLI flags or env vars.

### 2.2 Clean Pre-Release Schema Break (Zero Legacy Shim)

- Remove `api_key: Option<ApiKey>` from `GeminiConfig` and `RawGeminiConfig` in `crates/companion-core/src/config/mod.rs`.
- Because `RawGeminiConfig` uses standard serde deserialization (without `deny_unknown_fields`), any pre-existing developer `config.json` containing an old `"api_key"` field will simply ignore it on load and omit it on the next save—zero crash, zero migration code.
- `Config::redacted_with_auth(&auth_snapshot)` (or `RedactedConfig::from_config_and_auth(&config, &auth_status)`) builds the redacted snapshot from non-secret `Config` plus `AuthStore` metadata so `companion-ui` and `ui/` keep their exact redacted wire contract (`providers.gemini.api_key_configured`, `providers.gemini.api_key_hint`) plus new redacted `providers.codex` auth status.
- `save_settings` in `companion-ui` continues to accept `providers.gemini.api_key: Option<ApiKeyPatch>`, routing that patch directly to `AuthStore::save_gemini` / `clear_gemini` instead of `config.json`.

### 2.3 `AuthStore` Trait & Implementations (`crates/companion-core/src/auth/mod.rs`)

```rust
pub const AUTH_SCHEMA_VERSION: u32 = 1;
pub const MAX_AUTH_FILE_BYTES: u64 = 64 * 1024; // 64 KiB

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeminiCredentials {
    pub schema_version: u32,
    pub api_key: ApiKey, // printable-ASCII validated, placeholder quarantined, redacted Debug
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexCredentials {
    pub schema_version: u32,
    pub auth_mode: CodexAuthMode,         // ChatGptOAuth (future: ApiKey)
    pub access_token: SecretString,       // redacted Debug, never logged or exposed in Sidecar UI
    pub refresh_token: SecretString,      // redacted Debug
    pub id_token: Option<SecretString>,   // redacted Debug
    pub account_id: String,               // ChatGPT workspace/account ID for `chatgpt-account-id` header
    pub expires_at_ms: u64,               // UTC epoch ms extracted from JWT `exp` (or `expires_in`)
    pub plan_type: Option<String>,        // e.g. "pro", "plus", "team", "enterprise" (non-secret UI badge)
    pub email_hint: Option<String>,       // masked display hint e.g. "j***@example.com" (non-secret)
    pub last_refresh_utc: String,         // RFC 3339 UTC timestamp
}

pub trait AuthStore: Send + Sync {
    fn auth_dir(&self) -> Option<&Path>;

    fn load_gemini(&self) -> Result<Option<GeminiCredentials>, CoreError>;
    fn save_gemini(&self, creds: &GeminiCredentials) -> Result<(), CoreError>;
    fn clear_gemini(&self) -> Result<(), CoreError>;

    fn load_codex(&self) -> Result<Option<CodexCredentials>, CoreError>;
    fn save_codex(&self, creds: &CodexCredentials) -> Result<(), CoreError>;
    fn clear_codex(&self) -> Result<(), CoreError>;

    fn load_ollama(&self) -> Result<Option<OllamaCredentials>, CoreError>;
    fn save_ollama(&self, creds: &OllamaCredentials) -> Result<(), CoreError>;
    fn clear_ollama(&self) -> Result<(), CoreError>;
}
```

#### `FileAuthStore` Security & Concurrency Properties
- **Fail-closed reads (S6):** Uses `fs_safe::read_regular_file_utf8_bounded(&path, MAX_AUTH_FILE_BYTES, SymlinkPolicy::Reject)` after verifying `auth/` itself is not a symlink (`fs_safe::inspect_existing_dir`). Rejects symlinks, FIFOs, oversized files, `..`, and NUL bytes.
- **Atomic `0600`/`0700` writes (S2):** Uses `fs_safe::write_atomic` with:
  - `file_mode: 0o600`, `dir_mode: 0o700`
  - `parent_policy: ParentDirPolicy::RejectSymlinkAndTighten`
  - `target_policy: TargetFilePolicy::RejectSymlinkAndNonRegular`
- **Safe deletion (`clear_*`):** Rejects symlink target before `fs::remove_file` (ignores `ErrorKind::NotFound`).
- **Lightweight hot-observation without touching `config.json`:** `FileAuthStore` caches `(FileStamp, Option<T>)` per credential file (or checks `inspect_file_stamp` off-thread in `companion-proxy`), so:
  - Saving a Gemini key or completing **Sign in with ChatGPT ↗** in the Aux Panel is observed on the **very next request** and **very next `fetchAvailableModels`** with zero proxy restart.
  - Background Codex token refresh writes `auth/codex.json` without ever dirtying `config.json`.
- **Test & future Keychain seams:**
  - `MemoryAuthStore` enables fast, hermetic unit tests with zero disk I/O.
  - A future `KeychainAuthStore` (if binaries are later Apple/Windows code-signed) implements `AuthStore` without changing a single provider, proxy, Sidecar UI, or CLI caller.

---

## 3. Configuration & Redacted View Extensions

### 3.1 `Config` (`schema_version = 1`, additive)

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexConfig {
    pub base_url: String,                     // default: "https://chatgpt.com/backend-api/codex"
    pub default_model: String,                // default: "gpt-6.2-sol"
    pub enabled_models: Vec<String>,          // default: ["gpt-6.3-astra", "gpt-6.2-sol"]
    pub timeout_secs: u64,                    // default: 900
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_window: Option<u64>,       // omitted when None; effective_compaction_window() -> 258_000
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    pub gemini: GeminiConfig,
    pub codex: CodexConfig,
    pub ollama: OllamaConfig,
}
```

`providers.codex.compaction_window` (`Option<u64>`, omitted from `config.json` when `None`) overrides Antigravity's checkpointer compaction ceiling for Codex models (`DEFAULT_CODEX_COMPACTION_WINDOW = 258_000`; validated range `64_000..=783_700` via `validate_codex_compaction_window` in `models/codex.rs`). Exposed presets are **`258k`** (Recommended, `258_000`), **`500k`** (Medium, `500_000`), and **`784k`** (Max, `783_700`).

### 3.2 `RedactedConfig` (`companion-core/src/redaction.rs`)

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedCodexConfig {
    pub base_url: String,
    pub default_model: String,
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    pub authenticated: bool,
    pub account_hint: Option<String>, // masked email or short account suffix, never raw JWT/token
    pub plan_type: Option<String>,    // "pro" | "plus" | "team" | "enterprise"
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_window: Option<u64>, // omitted when None
}
```

No `access_token`, `refresh_token`, or `id_token` ever enters `RedactedConfig`, `SettingsSnapshot`, `tracing` logs, or error strings.

---

## 4. OpenAI Codex OAuth 2.0 + PKCE Authentication

### 4.1 Protocol Parameters (OpenClaw / Codex CLI Parity)

| Parameter | Value | Notes |
| --- | --- | --- |
| **Authorize endpoint** | `https://auth.openai.com/oauth/authorize` | Overridable via internal test hook only (`CODEX_OAUTH_ISSUER` in tests) |
| **Token endpoint** | `https://auth.openai.com/oauth/token` | Used for both `authorization_code` exchange and `refresh_token` grants |
| **Client ID** | `app_EMoamEEZ73f0CkXaXp7hrann` | Public PKCE client (no client secret) |
| **Redirect URI** | `http://localhost:1455/auth/callback` | Loopback listener bound strictly to `127.0.0.1:1455` (S1) |
| **PKCE** | `S256` (`32` CSPRNG bytes via `getrandom`, `sha2`, `base64` URL-safe no-pad) | All 3 crates are already present in `Cargo.lock` (zero new transitive supply-chain risk) |
| **CSRF `state`** | `32` CSPRNG bytes, verified before token exchange | Rejects mismatched or missing state fail-closed |
| **Scopes & flags** | `openid profile email offline_access`, `id_token_add_organizations=true`, `codex_cli_simplified_flow=true`, `originator=codex_cli_rs` | Matches OpenClaw / Codex CLI subscription flow |

### 4.2 Aux Panel One-Click Login Flow (Zero Terminal Required)

```mermaid
sequenceDiagram
    participant User as User / Browser
    participant UI as Antigravity Aux Panel (Settings)
    participant Sidecar as Sidecar Web UI (companion-ui /_api/*)
    participant Loopback as 127.0.0.1:1455 Callback
    participant OAI as auth.openai.com
    participant Store as FileAuthStore (auth/codex.json)

    User->>UI: Click "Sign in with ChatGPT ↗"
    UI->>Sidecar: POST /_api/start_codex_login
    Sidecar->>Loopback: bind 127.0.0.1:1455 (5m TTL, replaces any prior pending session)
    Sidecar-->>UI: { authorize_url, manual_fallback }
    UI->>User: Open authorize_url in system browser (with inline copy/paste fallback)
    User->>OAI: Sign in with ChatGPT Plus/Pro & approve
    OAI-->>Loopback: 302 /auth/callback?code=...&state=...
    Loopback->>Sidecar: verify state + exchange code + code_verifier
    Sidecar->>OAI: POST /oauth/token (grant_type=authorization_code)
    OAI-->>Sidecar: access_token, refresh_token, id_token, expires_in
    Sidecar->>Sidecar: decode JWT payload (exp, chatgpt_account_id, chatgpt_plan_type, masked email)
    Sidecar->>Store: atomic 0600 write auth/codex.json
    Loopback-->>User: static HTML "Signed in — return to Antigravity" & close listener
    UI->>Sidecar: background poll POST /_api/get_settings (2s while pending)
    Sidecar-->>UI: SettingsSnapshot (codex.authenticated = true, plan_type, account_hint)
```

- **Zero terminal, resilient to closing the pane:** The `agy-companion serve` sidecar (`companion-ui` + `sidecar_ui.rs`) stays alive in Antigravity's sidecar host even if the user closes/reopens the Aux Panel while signing in on their browser, so the callback still completes and persists `auth/codex.json` cleanly.
- **Single bounded pending session:** Clicking **Sign in with ChatGPT ↗** again (or clicking **Cancel** → `cancel_codex_login`) aborts any previous pending listener and releases `127.0.0.1:1455` immediately. Pending listeners auto-expire after `5` minutes.
- **Inline fallback (still zero terminal):** If `127.0.0.1:1455` is occupied or browser launch is blocked, the card reveals a copyable sign-in URL and a compact `"Paste redirect URL"` input wired to `complete_codex_login` right inside the Aux Panel.
- **Why native PKCE instead of sharing `~/.codex/auth.json`:** OpenAI refresh tokens rotate on use. Minting our own PKCE session via the Aux Panel gives `agy-companion` an independent refresh-token family that will never log out a user's separate Codex CLI session.

### 4.3 Rotating Refresh Token Concurrency (Cross-Process Lock)

Because `agy-companion serve` (proxy + Sidecar Web UI `test_connection`) and `agy-companion doctor` can run across separate OS processes, **unserialized token refreshes would race and burn rotating single-use refresh tokens**.

Refresh protocol inside `CodexAuthManager::valid_credentials()`:
1. Fast path: load cached `CodexCredentials` (stat-checked against `auth/codex.json`); if `now_ms + 300_000 < expires_at_ms` (5-minute proactive margin), return immediately.
2. Slow path (near expiry or after an upstream HTTP `401` retry):
   - Acquire in-process `tokio::sync::Mutex` **and** cross-process `<auth_dir>/.codex-refresh.lock` (`0600`, reusing the same cross-process lock pattern as `<data_dir>/integration.lock`).
   - Re-read `auth/codex.json` under the lock. If another process/task already refreshed it (newer `expires_at_ms` or different `access_token`), return the fresh credentials without calling `auth.openai.com`.
   - Otherwise `POST https://auth.openai.com/oauth/token` (`grant_type=refresh_token`), extract updated JWT claims, atomically save `auth/codex.json` (`0600`), and release the lock.
   - On `invalid_grant` / `401` during refresh, surface a clear `ProviderError::AuthExpired("OpenAI Codex session expired — sign in again")` without deleting user model preferences.

### 4.4 Subscription Policy & Future Fallback Seam

Routing via ChatGPT Plus/Pro OAuth uses the same consumer-subscription endpoint (`chatgpt.com/backend-api/codex/responses`) as OpenClaw and Codex CLI. It is subject to ChatGPT Plus/Pro rolling rate limits and any future OpenAI policy/endpoint changes. Keeping token acquisition behind a `CodexAuth` trait means standard OpenAI Platform `OPENAI_API_KEY` (`https://api.openai.com/v1/responses`) can plug into the exact same Responses translator later with zero protocol changes.

---

## 5. Codex Model Catalog & Antigravity Slot Allocation

### 5.1 Curated GPT-6.x Codex Models & Thinking Effort Variants

Verified directly against OpenAI's official `openai/codex` `codex-rs/models-manager/models.json` (Dec 2026) — shipping only the current GPT-6.x generation tiers (omitting previous-gen / legacy `gpt-6.2-astra`, `gpt-6-sol`, `gpt-6.1-sol`, `gpt-6-astra`, and `gpt-5.*` entries):

| Chip Label | Model ID | Default | Context Window | Compaction Window | Reasoning Efforts | Slot Cost | Best-For Tooltip |
| --- | --- | :---: | ---: | ---: | --- | :---: | --- |
| **`6.3 Astra`** | `gpt-6.3-astra` | **ON** | `1.05M` | `783.7K` | `Low`, `Medium`, `High`, `XHigh` | 4 | `Best for complex coding, hard debugging, architecture, and deep professional work.` |
| **`6.2 Sol`** | `gpt-6.2-sol` | **ON** | `1.05M` | `783.7K` | `Low`, `Medium`, `High`, `XHigh` | 4 | `Best as the fast, go-to model for everyday coding and large-context repositories.` |
| **`6.1 Terra`** | `gpt-6.1-terra` | OFF | `1.05M` | `783.7K` | `Low`, `Medium`, `High` | 3 | `Best for visual understanding, screenshots, and efficient computer-use workflows.` |
| **`6 Luna`** | `gpt-6-luna` | OFF | `1.05M` | `783.7K` | `Low`, `Medium`, `High` | 3 | `Best for fast, lightweight edits and preserving ChatGPT subscription quota.` |

All four models are available on ChatGPT Plus, Pro, Team, and Enterprise plans (`available_in_plans`). Custom GPT-6+ model IDs remain valid when configured in `config.json` via `validate_codex_model()` (strict ASCII slug `[a-zA-Z0-9._-]`, `<= 128` chars, non-empty, rejecting Gemini prefix collisions).

### 5.2 Collision-Free Placeholder Slot Partition (`M334..=M399`)

In `crates/companion-proxy/src/cloudcode/slots.rs`, Antigravity provides **66 deterministic placeholder slots** (`MODEL_PLACEHOLDER_M334..=M399`, below Antigravity's `M400` built-in floor):

- **Gemini curated range (`0..=16` → `M334..=M350`, 17 slots):** Unchanged—existing Gemini conversations never shift enum bindings (Hydrogen `M334..=M337`, Argon `M338..=M340`, Neon `M341..=M344`, Carbon `M345..=M347`, 3.8 Flash `M348..=M350`).
- **Gemini Helium disjoint band (`M1000..=M1099`, curated `M1000..=M1003`):** Low/Medium/High/XHigh variants occupy `M1000..=M1003` in their own `M1000..=M1099` band above Local Ollama (`M900..=M999`), admitted atomically and independently of the `M334..=M399` budget.
- **Codex curated range (`17..=30` → `M351..=M364`, 14 slots):**
  - Default 2 Codex models (`gpt-6.3-astra`, `gpt-6.2-sol`) use **8 slots** (`M351..=M358`).
  - All 4 curated GPT-6.x Codex models enabled use **14 slots** (`M351..=M364`), alongside the **5 `M334..=M350` Gemini models** and **Ollama slots (`M365..=M399`)** without collision; Gemini Helium uses its separate `M1000..=M1099` band (see [ADR 0001](../decisions/0001-ollama-native-adapter.md)).
- **Slot injection condition:** Codex models are merged into `POST /v1internal:fetchAvailableModels` **only when** `codex_authenticated && !codex.enabled_models.is_empty()` (mirroring Gemini's `has_configured_api_key && !gemini.enabled_models.is_empty()` gate).
- **Important Antigravity metadata differences for Codex models (`catalog.rs`):**
  - `modelUrl`: `"gemini-api://codex--<escaped>[~e<effort>]"` (e.g., `"gemini-api://codex--gpt-6.3-astra~ehigh"`, routing exclusively through `GOOGLE_GEMINI_BASE_URL` → `http://127.0.0.1:<port>/v1beta/models/codex--gpt-6.3-astra~ehigh:streamGenerateContent?alt=sse`, while `groupedModels` keys remain `companion/<id>` and `M351..=M364` slots remain unchanged).
  - `displayName`: `"GPT-6.3 Astra (Codex) (High)"` (collapses into `"GPT-6.3 Astra (Codex)"` with native Low/Medium/High/Extra effort flyout via Antigravity's `EFFORT_LABEL_RE`).
  - **Do NOT blindly copy Gemini `modelExperimentIds`** from upstream Gemini templates. Set explicit Codex metadata:
    - `maxTokens`: `1_050_000` for all four curated models (`272_000` fallback for uncurated custom Codex slugs)
    - `maxOutputTokens`: `128_000`
    - `modelExperiments`: Injects `experiments.CASCADE_USE_EXPERIMENT_CHECKPOINTER.stringValue = "{\"maxTokenLimit\":<compaction_window>}"` (guarded on `compaction_window > 0`) so Antigravity uses the configured Codex compaction ceiling instead of falling back to its built-in default. Each model's ceiling is `compute_compaction_window(context_window, max_output_tokens)` (`85%` of `maxTokens - maxOutputTokens`, leaving `15%` headroom for turn overflow, compaction summary prompt, and tokenizer variance: `783,700` for curated `1.05M / 128K` Codex models and `122,400` for `272K / 128K` fallback slugs). In `fetchAvailableModels`, `build_injected_codex_variant_details` clamps per-model as `codex_compaction_window.unwrap_or(DEFAULT_CODEX_COMPACTION_WINDOW).min(model_max_compaction)` (default `258_000`; uncurated fallback slugs clamp safely to `122_400`). Changes to `providers.codex.compaction_window` hot-reload into `ActiveProvider.codex_compaction_window` on the next `fetchAvailableModels` call with zero proxy restart.
    - `supportsThinking`: `true`, `thinkingLevel`: `1 | 2 | 3 | 7`, `supportsThoughtCirculation`: `true` *(circulates standard-base64 `agyc:codex:v1:<json>` encrypted reasoning envelopes — valid proto3 `bytes` — across turns; foreign Gemini signatures are ignored by Codex and foreign Codex signatures are stripped proactively by `GeminiAdapter<AiStudioDialect>` on ingress when switching to Google AI Studio mid-conversation)*
    - `supportsImages`: `true`, `supportsVideo`: `false`, `supportsPdf`: `false`
    - `supportedMimeTypes`: `text/plain`, `image/png`, `image/jpeg`, `image/webp`
    - `iconDetails`: `{ "uri": "data:image/svg+xml;utf8,...", "darkUri": "data:image/svg+xml;utf8,..." }` *(self-contained light/dark OpenAI mark on injected `models["companion/..."]` entries; omitted from `groupedModels`)*
    - `quotaInfo`: `{ "remainingFraction": 1.0 }`

---

## 6. Direct 1-Hop Protocol Translation: Gemini ↔ OpenAI Codex Responses API

```mermaid
flowchart LR
    AGY["Antigravity App / CLI<br/>POST /v1beta/models/{slug}:streamGenerateContent?alt=sse"] --> Route["companion-proxy/src/routes/gemini.rs<br/>parse_routing_slug() -> match ProviderId"]
    Route -->|"ProviderId::Gemini<br/>(forward full gemini--&lt;upstream&gt;[~e&lt;effort&gt;] slug)"| Gem["GeminiAdapter&lt;AiStudioDialect&gt;<br/>Canonical Gemini dialect (S4)"]
    Route -->|"ProviderId::OpenAiCodex<br/>(codex--&lt;escaped&gt;[~e&lt;effort&gt;] or legacy bare ID)"| Codex["CodexProvider<br/>Direct 1-hop Gemini ↔ Responses"]
    Gem --> GemAPI["generativelanguage.googleapis.com"]
    Codex --> CodexAPI["chatgpt.com/backend-api/codex/responses"]
    Gem -.->|"provider=gemini"| Tee["UsageTeeStream → ProxyStats + SqliteUsageSink"]
    Codex -.->|"provider=openai-codex"| Tee
```

`CodexDialect::resolve_model` decodes `(upstream_model, Option<RoutingEffort>)` via `parse_routing_slug()` (bypassing Gemini cross-provider collision guards on explicit `codex--` slugs via `validate_codex_model_syntax`, while preserving `parse_legacy_slug()` compatibility for bare `gpt-*`/`codex-*` IDs). `RoutingEffort::Off` sets `ResolvedResponsesModel.disable_reasoning = true` (suppressing `"reasoning"` and `"include"` even when `default_reasoning_when_omitted()` is `true`), `On`/`None` defers to `thinkingConfig` / defaults, `Minimal..=XHigh` maps directly to `effort_override`, and `Max` clamps to `"xhigh"`.

### 6.1 Upstream HTTP Request Contract

- **URL:** `POST {codex.base_url}/responses` (default `https://chatgpt.com/backend-api/codex/responses`, SSRF-validated per S3; `Policy::none()` on redirects; zero compression per S4).
- **Headers:**
  - `Authorization: Bearer <access_token>`
  - `chatgpt-account-id: <account_id>`
  - `OpenAI-Beta: responses=experimental` *(verify live header acceptance during PR 2 smoke check; keep constant centralized)*
  - `originator: codex_cli_rs`
  - `version: 0.177.1` *(live `chatgpt.com/backend-api/codex` server gate for `gpt-6.3-astra`)*
  - `session_id: <prompt_cache_key>` *(Antigravity `conversation_id`, or deterministic `agyc-<32 hex>` SHA-256 prefix hash fallback when absent; omitted on health checks)*
  - `Content-Type: application/json`
  - `Accept: text/event-stream`

### 6.2 Request Translation (`Gemini GenerateContent → Codex Responses`)

| Gemini Inbound Field | Codex Responses Outbound Field | Edge-Case Handling |
| --- | --- | --- |
| `systemInstruction.parts[].text` | `input[0]` `{ type: "message", role: "developer", content: [{ type: "input_text", text }] }` + constant `instructions: "You are a helpful coding assistant."` | `chatgpt.com/backend-api/codex/responses` requires a non-empty `instructions` string and places implicit prompt-cache breakpoints after initial `developer` messages in `input[]` (not on top-level `instructions`). Join non-thought text parts with `\n\n` into `input[0]` (`role: "developer"`), omitting the `developer` item when absent/blank. |
| `conversation_id` (or prefix hash) | `prompt_cache_key: String` (mirrored in `session_id` header) | Routes sequential turns of the same conversation to the same KV-cache shard. Validates `[0-9a-zA-Z_-]` (`<= 64` chars) or falls back to `agyc-<32 hex>` SHA-256 of `(model, developer_instructions, first_content_item)`. |
| *(always)* | `store: false`, `stream: true` | Required by `chatgpt.com/backend-api/codex/responses`. If the inbound caller used unary `:generateContent`, the adapter still streams upstream and aggregates into a single Gemini JSON response. |
| `contents[]` (`role: "user"`) | `input[]` `{ type: "message", role: "user", content: [...] }` | `text` → `{ type: "input_text", text }`; `inlineData` (`image/*`) → `{ type: "input_image", image_url: "data:<mime>;base64,<data>" }`; unsupported binary MIME types return a clean `400` instead of silent data loss. |
| `contents[]` (`role: "model"`) | `input[]` `reasoning` + assistant `message` + `function_call` items | Decode & replay our namespaced `agyc:codex:v1:` `thoughtSignature` envelope (base64-encoded `agyc:codex:v1:<json>`, valid proto3 `bytes`, from `thought: true` or sibling parts) as `{ type: "reasoning", id?, summary, encrypted_content }` in chronological order (deduplicated by `id`, safely ignoring foreign Gemini `thoughtSignature`s). Skip plain `thought: true` text. Emit `text` as `{ type: "message", role: "assistant", content: [{ type: "output_text", text }] }`. Emit each `functionCall` as `{ type: "function_call", call_id, name, arguments: json_str }`. |
| `contents[]` `functionResponse` | `input[]` `{ type: "function_call_output", call_id, output: json_str }` | **Deterministic `call_id` correlation:** Gemini may omit `functionCall.id` / `functionResponse.id`. Maintain a per-function FIFO queue of emitted `call_id`s (`call_<turn>_<idx>`, `<= 64` chars) across the history so every `functionResponse` matches its exact `function_call`. |
| `tools[].functionDeclarations[]` | `tools: [{ type: "function", name, description, parameters }]` | Normalize Gemini Schema dialect: uppercase `type` (`OBJECT`, `STRING`, `ARRAY`, `INTEGER`, `NUMBER`, `BOOLEAN`) → lowercase; convert `nullable: true` → `type: [<t>, "null"]`; strip Gemini-only keys (`propertyOrdering`, `format` values rejected by strict schema validators). |
| `toolConfig.functionCallingConfig` | `tool_choice` | `AUTO` → `"auto"`, `NONE` → `"none"`, `ANY` → `"required"`. |
| `generationConfig.thinkingConfig` | `reasoning: { effort?, summary: "auto" }` + `include: ["reasoning.encrypted_content"]` | Strip optional `THINKING_LEVEL_` proto prefix: `MINIMAL`/`LOW`/`1` → `"low"`, `MEDIUM`/`2` → `"medium"`, `HIGH`/`3` → `"high"`, `XHIGH`/`EXTRA_HIGH`/`VERY_HIGH`/`EXTRA`/`MAX`/`7` → `"xhigh"`. `MODEL_DEFAULT`/`UNSPECIFIED`/`0` or omitted `thinkingConfig` still emit `reasoning: { summary: "auto" }` + `include: ["reasoning.encrypted_content"]` so Antigravity UI receives thought summaries and encrypted reasoning tokens. `NONE`/`OFF` or `thinkingBudget <= 0` disable both `reasoning` and `include`; `thinkingBudget > 0` buckets `<= 2048` → `"low"`, `<= 8192` → `"medium"`, `> 8192` → `"high"`. `includeThoughts: false` omits `summary` while preserving `effort` and `include`. |
| `temperature`, `topP`, `maxOutputTokens` | *(omitted by default)* | Codex backend rejects unsupported sampling/token params with HTTP `400`; omit them unless explicitly supported by the target model. |

### 6.3 Streaming Response Translation (`Codex Responses SSE → Gemini SSE`)

Every Codex SSE event (`data: { "type": "..." }`) is parsed incrementally with bounded per-event memory (reusing S4/S7 bounded framing) and transformed directly into Gemini `data: { ... }\n\n` frames:

| Codex SSE Event `type` | Emitted Gemini SSE Chunk | Notes |
| --- | --- | --- |
| `response.reasoning_summary_part.added` / `.done` | *(tracks paragraph boundary)* | Ensures subsequent `response.reasoning_summary_text.delta` parts in the same reasoning item are separated by `\n\n` without stray leading/trailing newlines. |
| `response.reasoning_summary_text.delta` | `candidates[0].content.parts = [{ text: delta, thought: true }]` | Renders natively in Antigravity's collapsible thinking block. |
| `response.output_item.done` (`type == "reasoning"`) | Fallback `{ text: summary, thought: true }`, followed by optional `{ text: "", thought: true, thoughtSignature: "<base64(agyc:codex:v1:<json>)>" }` | If no summary delta was emitted for the item, emit its nonblank `summary_text` entries in order, even without `encrypted_content`. Emit the signature separately when non-empty `encrypted_content` can be encoded as proto3-`bytes`-compatible standard base64; `UnaryGeminiAggregator` preserves it on the aggregated thought part. |
| `response.output_text.delta` | `candidates[0].content.parts = [{ text: delta }]` | Zero-buffering token-by-token streaming. |
| `response.output_item.added` (`type == "function_call"`) | *(buffer `call_id`, `name`)* | Never emit partial/unparseable JSON arguments. |
| `response.function_call_arguments.delta` | *(append to item buffer, bounded)* | Bounds total argument size to prevent OOM. |
| `response.output_item.done` (`type == "function_call"`) | `candidates[0].content.parts = [{ functionCall: { id, name, args } }]` | Parse buffered JSON object (fallback `{}` if empty string) and emit cleanly once complete. |
| `response.completed` | Final chunk with `finishReason` (`"STOP"` or `"MAX_TOKENS"` if `incomplete_details.reason == "max_output_tokens"`) + `usageMetadata` | Map `input_tokens` → `promptTokenCount`, `input_tokens_details.cached_tokens` → `cachedContentTokenCount`, `output_tokens` → `candidatesTokenCount`, `output_tokens_details.reasoning_tokens` → `thoughtsTokenCount`. |
| `response.failed` / `error` | Gemini error frame / mapped HTTP status | Actionable message (`ChatGPT Codex quota limit reached`, `OpenAI Codex session expired`, etc.) with zero token leakage. |

Because the translated stream emits standard Gemini `usageMetadata`, **`UsageTeeStream` automatically records every Codex turn** into `ProxyStats` and `SqliteUsageSink` under a new `UsageOrigin::CodexProxy` (`provider = "openai-codex"`, `source = "proxy"`). Both UX v2's **Monitor** tab and **Usage** tab (`Provider` breakdown) pick up Codex traffic with zero schema changes to `usage.db`!

---

## 7. Aux Panel UX, Sidecar Web UI APIs & Diagnostics

### 7.1 Sidecar Web UI APIs (`companion-ui` + `sidecar_ui.rs` `/_api/*`)
- Extend `save_settings` with `providers.codex: Option<CodexSettingsPatch>` (`enabled_models`, `default_model`, `compaction_window`). Because `save_settings_affects_catalog` treats any `providers.codex` patch as catalog-affecting, saving `compaction_window` hot-reloads `ActiveProvider.codex_compaction_window` without restarting the proxy and automatically calls `LsClient::refresh_available_models()` (`GetAvailableModels { forceRefresh: true }`) on macOS/Linux in Hybrid Mode so Antigravity immediately fetches the updated `fetchAvailableModels` metadata.
- Extend `test_connection` with optional `provider: Option<"gemini" | "codex">` (defaults to `"gemini"` for backward compatibility).
- Add OAuth lifecycle endpoints under `POST /_api/*` (authenticated with `X-Sidecar-Token` + `application/json`, strict `#[serde(deny_unknown_fields)]`):
  - `start_codex_login` → starts (or replaces) the bounded loopback PKCE listener on `127.0.0.1:1455` (5-min TTL) and returns `{ authorize_url, callback_listening, manual_fallback }` so the Aux Panel opens `authorize_url` in the system browser (with inline copy/paste fallback).
  - `cancel_codex_login` → aborts any pending login listener and releases `127.0.0.1:1455`.
  - `complete_codex_login` *(inline manual fallback)* → accepts a pasted redirect URL/code if port `1455` was busy or browser launch was blocked, exchanges PKCE tokens, writes `auth/codex.json`, and returns a fresh `SettingsSnapshot`.
  - `disconnect_codex` → clears `auth/codex.json`, aborts any pending login, and returns a fresh `SettingsSnapshot`.
- `SettingsSnapshot` adds `supported_codex_models: Vec<ModelPreset>` and `codex_login_pending: bool` alongside `config.providers.codex` (`RedactedCodexConfig`).

### 7.2 UX v2 Aux Panel Card (`ui/src/settings.ts`, stacked after PR C merges)
- Plugs directly into UX v2's `.provider-stack` below **`Google AI Studio`**:
  - **Signed-out state:** Header **`OpenAI Codex`** + muted `Not signed in` pill + primary **`Sign in with ChatGPT ↗`** button (calls `/_api/start_codex_login` and opens `authorize_url` in the system browser).
  - **Pending sign-in state:** Inline `"Complete sign-in in your browser…"` indicator (2s `get_settings` poll) + **`Cancel`** + secondary **`Copy link`** / collapsible `"Having trouble? Paste callback URL"` fallback (still zero terminal).
  - **Signed-in state:** Status pill (`● Pro · j***@…` or `● Plus`), **`Test`** button, right-aligned **`Sign out`** (inline 2-click confirm, zero `window.confirm()`), **`Enabled models`** checkbox chips (`6.3 Astra`, `6.2 Sol`, `6.1 Terra`, `6 Luna`) with clamped `"Best for ..."` tooltips, and a **`Context window`** selector (`258k` Recommended / `500k` Medium / `784k` Max (`783_700`)) with an `(i)` tooltip explaining the `>272k` long-context tier and `"Compacts at ..."` / `"Saved · ..."` status.

### 7.3 Usage limits

The default Codex backend reports usage in `x-codex-{primary,secondary}-*` headers. The proxy and Settings both accept the exact default base URL with or without trailing slashes. The proxy observes the final authenticated 2xx or 429 response and identifies the 5-hour and weekly windows by duration, not header slot. A missing or invalid window does not replace an existing observation. This makes no extra upstream requests; there is no idle refresh or generation probe.

The listening proxy queues numeric observations off the inference path and keeps the latest values in a bounded, disposable `codex-quota.db` beside `usage.db`, without changing the usage schema. Each window is ordered by writer generation and request dispatch sequence. An opaque sign-in binding changes on explicit login and survives same-account refresh. Still-valid older credentials can gain a binding on first use without a network refresh; a short local write lock makes that update conditional on the stored credentials still matching. Authenticated Settings projects only the active binding’s percentages and times, retaining last-known values through access-token expiry or a transient Settings read failure. Elapsed observations are shown as stale, not as reset capacity.

### 7.4 Diagnostics (`companion-cli`)
- No `auth codex` CLI subcommands (keeping the CLI minimal and zero-terminal-first).
- `agy-companion doctor` reports redacted status for both Gemini (`auth/gemini.json` / `GEMINI_API_KEY`) and Codex (`auth/codex.json` presence & expiry), passing cleanly whenever at least one provider is configured.

---

## 8. S1–S8 Security & Architecture Invariant Matrix

| Invariant | How Unified `auth/` + Codex Satisfies It |
| --- | --- |
| **S1 (Loopback only)** | Proxy remains `127.0.0.1` only; OAuth PKCE callback listener binds strictly to `127.0.0.1:1455` (never `0.0.0.0`). |
| **S2 (Secret redaction & atomic `0600`)** | All secrets leave `config.json` and live in `0700` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json` (`0600` atomic writes, `RejectSymlinkAndTighten` / `RejectSymlinkAndNonRegular`), with passive quota headers stored separately in `0600` `codex-quota.db`. `SecretString` redacts `Debug`; `RedactedConfig` never includes plaintext keys or tokens; `hyper`/`hyper_util`/`h2`/`reqwest` tracing stays capped at `INFO`. |
| **S3 (SSRF & upstream auth)** | `auth.openai.com` and `chatgpt.com` require `https://` (`http://127.0.0.1`/`localhost` only for tests); `Policy::none()` on redirects; Bearer token only in `Authorization` header (never query string). |
| **S4 (Canonical Gemini dialect & zero compression)** | `reqwest` keeps zero compression features; `GeminiAdapter<AiStudioDialect>` uses deterministic canonical normalization with `agyc:aistudio:v1:` isolation and a zero-copy non-signature SSE fast-path; Codex SSE translates token-by-token without buffering full responses. |
| **S5 (Pure DOM & strict CSP)** | Codex UI card uses `document.createElement` / `textContent` and safe external navigation — zero `innerHTML`, `fetch()` restricted to same-origin `/_api/*` in `ui/src/transport.ts`, zero CSP relaxation, bundle stays `< 512 KiB`. |
| **S6 (XDG + Windows paths & fail-closed)** | `auth/` derives from resolved `config_path` parent (`--config` → `AGY_COMPANION_CONFIG` → `XDG_CONFIG_HOME` → platform default); `fs_safe` rejects symlinks, FIFOs, `..`, NUL bytes, and oversized files (`> 64 KiB`). |
| **S7 (HTTP surface & limits)** | No new proxy HTTP methods or endpoints needed for inference (reuses `/v1beta/models/{*rest}` and `/v1internal:fetchAvailableModels` under existing `64 MiB` limit and headers). |
| **S8 (Packaging & zero-prereq)** | Pure Rust using crates already in `Cargo.lock` (`sha2`, `base64`, `getrandom`, `reqwest`, `axum`); zero Node/Python/Codex CLI runtime requirement. |
