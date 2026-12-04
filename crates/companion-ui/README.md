# `companion-ui`

UI service crate powering the **Antigravity Companion** Sidecar Web UI (`sidecar_ui` in `companion-cli`).

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and public UI service/type re-exports |
| `src/types.rs` | Sidecar Web UI DTOs, `SaveSettingsArgs`, provider patches, `AntigravitySubscription`, and `UiServerOptions` |
| `src/ui_resource.rs` | Embedded `ui/dist/index.html` loader and fail-closed `AGY_COMPANION_UI_HTML` override (`10 MiB` cap) |
| `src/server.rs` | `CompanionUiServer` wiring proxy health/stats, launcher integration, Codex auth, and `ollama-quota.db` |
| `src/tools.rs` | Async settings, usage, Codex OAuth, provider test-connection, and cooldown-gated Ollama balance handlers |
| `src/tests.rs` | Unit tests for redacted settings, provider patches, Codex/Ollama flows, quota snapshots, and HTML loading |
