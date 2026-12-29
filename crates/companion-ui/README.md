# `companion-ui`

UI service crate powering the **Antigravity Companion** Sidecar Web UI (`sidecar_ui` in `companion-cli`).

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and public UI service/type re-exports |
| `src/types.rs` | Sidecar Web UI DTOs, `SaveSettingsArgs`, provider patches, OpenRouter/Local/Custom endpoint DTOs |
| `src/ui_resource.rs` | Embedded UI loader (`dist/` or `dev-debug` `dist-dev/`) and `AGY_COMPANION_UI_HTML` override (`10 MiB` cap) |
| `src/server.rs` | `CompanionUiServer` wiring proxy probes, launcher integration, Codex auth, `LocalOllamaCatalogCache`, and quota DB reads |
| `src/tools.rs` | Async settings, usage, Codex OAuth, test-connection, Local Ollama, and quota-read handlers |
| `src/custom_endpoints.rs` | Custom endpoint save/delete (rollback + config-before-auth), `/models` discovery, and connection tests |
| `src/dev_debug.rs` | `dev-debug`-gated `debug.json` status/update helpers (`0600` atomic write + expired cache sweep) |
| `src/openrouter.rs` | OpenRouter catalog cache, key status polling, exponential backoff, and quota DB persistence helpers |
| `src/opencode_go.rs` | OpenCode Go status/save/test handlers (atomic key + config save, usage-limit snapshot, live catalog presets) |
| `src/tests/` | Unit tests for redacted settings, patches, Codex/Ollama/Local/OpenRouter/Custom endpoints, and fixtures |
