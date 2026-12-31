# `companion-core`

Shared domain types, config/auth persistence, quota stores, usage accounting, and login-shell integration for `agy-companion`.

## Modules

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | Crate re-exports and `#![forbid(unsafe_code)]` enforcement |
| `src/config/mod.rs` | Nested v1 non-secret `Config` (incl. `custom_endpoints[]`), `apply_patch`, validation, and `0600` saves (`S2`) |
| `src/config/paths.rs` | XDG/Windows config, data, usage, and plugin path resolution with `S6` traversal/NUL validation |
| `src/config/raw.rs` | Raw JSON deserialization DTOs (`RawConfig`, `RawProxyConfig`, provider raw structs) for domain error mapping |
| `src/config/custom_endpoints.rs` | `CustomEndpointConfig`, `CustomManualModelConfig`, timeout, and URL/model bounds |
| `src/config/ollama_local.rs` | `OllamaLocalConfig`, `OllamaLocalConfigPatch`, and default-omitted Local Ollama config schema |
| `src/config/tests.rs` | Unit tests for `Config` schema v1, transactional `apply_patch`, XDG/Windows path precedence, and `0600` I/O |
| `src/custom_endpoints/` | `ChatCompletionCapabilities`, `BUILTIN_CUSTOM_ENDPOINT_PRESETS` (`deepseek`), ID/model validators |
| `src/auth/mod.rs` | `AuthStore` (`auth/*.json`), `SecretString`, `0700`/`0600` atomic writes, and locks |
| `src/auth/custom_endpoints.rs` | `CustomEndpointsCredentials`, `0600` `custom-<endpoint_id>.json` store, and key validation |
| `src/auth/openrouter.rs` | `OpenRouterCredentials`, API key validation/quarantine, and `<auth_dir>/openrouter.json` path helpers |
| `src/auth/tests.rs` | Unit tests for `AuthStore` roundtrips, `SecretString` redaction, `0600`/symlink guards, and refresh locks |
| `src/fs_safe.rs` | `FsError`, path validation, atomic writes with Windows retry, symlink/FIFO guards, and TOCTOU bounded reads |
| `src/protocol.rs` | Shared compiled wire DTOs (`HealthResponse`, `StatsSnapshot`, `ProxyHealthSummary`, `CloudCodeStatus`) |
| `src/validation.rs` | Placeholder key constant, redacted `ApiKey`/`CsrfToken`, loopback `LsEndpoint`, and RFC 3986 URL validators |
| `src/models/mod.rs` | Curated Gemini 3.8+/4+, Ollama, and OpenRouter catalogs, compaction window helpers, and model canonicalization |
| `src/models/codex.rs` | Curated GPT-6.x Codex catalog, ID validation, and compaction window defaults (`258_000`, `64_000..=783_700`) |
| `src/models/routing/` | `ProviderId` (+ `CustomOpenAi`), `CanonicalModelRef`, `RoutingEffort`, slug codec |
| `src/models/ollama_local.rs` | `LocalOllamaModelInfo`, `num_ctx` / tag validation (incl. Hugging Face `/` & `:`), and `(Ollama Local)` labels |
| `src/models/openrouter.rs` | OpenRouter ID validation, `or--` proxy slug helpers (delegating to `models/routing/`), and curated starter catalog |
| `src/models/tests.rs` | Unit tests for curated provider catalogs, model validation, static placeholders, and canonicalization |
| `src/redaction.rs` | `RedactedConfig`, `RedactedCustomEndpointConfig`, and key/account masking helpers |
| `src/update.rs` | `InstallChannel`, strict `SemVer` parser/comparator, `UpdateState` v2 persistence, and `0600` update locks |
| `src/update_policy/mod.rs` | Sans-I/O `UpdateScheduler` with dual-clock wake detection, jittered TTL, backoff, and `304` state merging |
| `src/update_policy/tests.rs` | Unit tests for `UpdateScheduler` jittered TTL, sleep/wake & NTP clamping, backoff ladders, and state merging |
| `src/wake.rs` | Dual-clock `WakeDetector` tracking sleep/wake and long-gap epochs for outbound HTTP pool rotation |
| `src/usage/` | `UsageEvent`/`UsageSummary`, `sqlite/` v4 sink (`cache_write_tokens`, `custom:<id>`), `session` |
| `src/codex_quota.rs` | Passive Codex rate-limit DTOs and optional `0600` `codex-quota.db` store scoped by opaque sign-in binding |
| `src/opencode_go/` | OpenCode Go IDs, curated `seed.rs`, `/v1/models` parser, effort & tool capabilities (`mod.rs`, `seed.rs`, `tests.rs`) |
| `src/ollama_quota/` | Ollama Cloud balance/quota DTOs and optional `0600` `ollama-quota.db` cache with poll cooldowns |
| `src/openrouter_quota/` | OpenRouter key status, model price, and per-call cost DTOs plus optional `0600` `openrouter-quota.db` store |
| `src/integration/` | Modular zero-`eval` shell hooks (`mod`, `templates`, `markers`, `fs_inspect`, `lifecycle`, `enable`, `disable`, `strip`) |
| `src/dev_debug/` | Optional (`dev-debug`) `DebugConfig`, secret redaction, `0700`/`0600` `DebugCacheStore`, and capture TTL sweeper |
