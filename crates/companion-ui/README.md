# `companion-ui`

UI service crate powering the **Antigravity Companion** Sidecar Web UI (`sidecar_ui` in `companion-cli`).

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and public UI service/type re-exports |
| `src/types.rs` | Sidecar Web UI DTOs, `SaveSettingsArgs`, provider patches (incl. `ollama_local`), OpenRouter/Local DTOs |
| `src/ui_resource.rs` | Embedded UI loader (`dist/` or `dev-debug` `dist-dev/`) and `AGY_COMPANION_UI_HTML` override (`10 MiB` cap) |
| `src/server.rs` | `CompanionUiServer` wiring proxy probes, launcher integration, Codex auth, `LocalOllamaCatalogCache`, and quota DB reads |
| `src/tools.rs` | Async settings, usage, Codex OAuth, test-connection, Local Ollama discovery, and cooldown-gated Ollama balance handlers |
| `src/dev_debug.rs` | `dev-debug`-gated `debug.json` status/update helpers (`0600` atomic write + expired cache sweep) |
| `src/openrouter.rs` | OpenRouter catalog cache, key status polling, exponential backoff, and quota DB persistence helpers |
| `src/opencode_go.rs` | OpenCode Go status/save/test handlers (atomic key + config save, usage-limit snapshot, live catalog presets) |
| `src/tests/` | Unit tests for redacted settings, provider patches, Codex/Ollama/Ollama Local/OpenRouter flows, and golden wire fixtures |
