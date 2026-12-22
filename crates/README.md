# `crates/` — Rust Workspace

The 5-crate Rust workspace (`edition = "2024"`, `#![forbid(unsafe_code)]`) powering the unified `agy-companion` binary.

| Crate | Role | Depends On |
| --- | --- | --- |
| [`companion-core`](companion-core/README.md) | Nested v1 config, `fs_safe` TOCTOU/atomic guards, `AuthStore` (`auth/{gemini,codex,ollama,opencode-go}.json`), `models` catalogs, `usage` (`usage.db` v4 + session/project queries), `codex_quota` / `ollama_quota` caches, `update` / `update_policy`, secret redaction, and zero-`eval` `integration/` shell hooks | — |
| [`companion-providers`](companion-providers/README.md) | `ProviderAdapter` trait, canonical `GeminiAdapter<AiStudioDialect>` (`GeminiProvider`), `CodexProvider` (OAuth + Responses API translator), `OllamaProvider` (native `/api/chat` translator + quota client), loopback `LsClient`, and pooled `LoopbackProxyClient` (`probe_client`) | `companion-core` |
| [`companion-proxy`](companion-proxy/README.md) | Loopback Axum HTTP proxy, multi-provider `/v1beta/models` routing, CloudCode Hybrid Mode bridge & slot/icon/catalog merging, CloudCode `agyc:*` thought-signature sanitization, SSE usage tee, hot-reload, RSS sampler, and idle-shutdown tracking | `companion-core`, `companion-providers` |
| [`companion-ui`](companion-ui/README.md) | Embedded Sidecar Web UI asset loader and redacted settings, usage, Codex OAuth, Ollama balance, LS subscription, launcher, and update-status service layer | `companion-core`, `companion-providers` |
| [`companion-cli`](companion-cli/README.md) | Unified `agy-companion` CLI (`serve`, `sidecar_ui`, `ls_collector`, `update_manager`, `plugin_upgrade`, `daemon`, `process`, `doctor`, `models`, `launch`, `hook-env`, `integration`, `install/*`) and `tests/cli_integration.rs` | `companion-core`, `companion-providers`, `companion-proxy`, `companion-ui` |

See [`docs/design/architecture.md`](../docs/design/architecture.md) for the end-to-end architecture and [`AGENTS.md`](../AGENTS.md) for workspace invariants (`S1`–`S8`).
