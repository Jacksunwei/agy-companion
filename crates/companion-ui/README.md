# `companion-ui`

UI service crate powering the **Antigravity Companion** Sidecar Web UI (`sidecar_ui` in `companion-cli`).

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and public UI service/type re-exports |
| `src/types.rs` | Sidecar Web UI DTOs, `SaveSettingsArgs`, provider patches, OpenRouter DTOs, and `UiServerOptions` |
| `src/ui_resource.rs` | Embedded `ui/dist/index.html` loader and fail-closed `AGY_COMPANION_UI_HTML` override (`10 MiB` cap) |
| `src/server.rs` | `CompanionUiServer` wiring proxy probes, launcher integration, Codex auth, and quota DB reads |
| `src/tools.rs` | Async settings, usage, Codex OAuth, test-connection, and cooldown-gated Ollama balance handlers |
| `src/openrouter.rs` | OpenRouter catalog cache, key status polling, exponential backoff, and quota DB persistence helpers |
| `src/opencode_go.rs` | OpenCode Go status/save/test handlers (atomic key + config save, usage-limit snapshot, live catalog presets) |
| `src/tests.rs` | Unit tests for redacted settings, provider patches, Codex/Ollama/OpenRouter flows, and HTML loading |
