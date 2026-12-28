# `companion-cli`

Unified `agy-companion` binary wiring together the loopback proxy, Sidecar Web UI server, diagnostics, installer, and lifecycle helpers.

## Modules

| File | Responsibility |
| --- | --- |
| `src/main.rs` | Binary entrypoint, `init_tracing<W>` setup (capping HTTP crates at `INFO`), and exit-code handling |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`), `CliError`, config/auth/data-dir prechecks, and public re-exports |
| `src/cli.rs` | `clap` CLI subcommands, arguments, and flag definitions |
| `src/serve/mod.rs` | `run_serve` orchestration, `--adopt-running`, `--replace-stale`, `--watch-pid`, bridge & Sidecar UI wiring |
| `src/serve/adopt.rs` | `AdoptUpgradeController`, recovery backoff, and Unix self-exec upgrade for `--adopt-running` |
| `src/serve/mcp_bridge.rs` | `0600` `mcp-bridge.json` lifecycle, Sidecar snapshot discovery/fetcher, and SQLite-free proxy quota loaders |
| `src/serve/startup_lock.rs` | Port startup lock acquisition and `--replace-stale` `/health` probe retries |
| `src/serve/parent_watch.rs` | Parent (`getppid()` / Windows handle) and Antigravity ancestor liveness watcher for `--adopt-running` |
| `src/serve/codex_quota.rs` | Async `CodexQuotaStore` background writer draining rate-limit observations on shutdown |
| `src/serve/openrouter_quota.rs` | Lazy `OpenRouterQuotaStore` background writer draining call costs and catalog prices on shutdown |
| `src/serve/tests.rs` | Unit tests for proxy role resolution, recovery backoff, startup locks, and stale `/health` probes |
| `src/plugin_upgrade.rs` | S6-validated plugin directory resolution, `plugin.json` reader, and cached `--version` probing |
| `src/ls_collector/mod.rs` | Public `LsCollectorHandle`, `LsCollectorConfig`, `PerPortCollectorLock`, `spawn_ls_collector*`, and re-exports |
| `src/ls_collector/catalog.rs` | `ModelCatalog` alias resolution, `parse_routing_slug()` `model_url` attribution, and legacy/metadata fallback |
| `src/ls_collector/steps.rs` | Step/summary predicates, project and root-conversation resolution, `process_steps_slice*`, and `CascadeFoldState` |
| `src/ls_collector/state.rs` | In-memory `CollectorState` machine (boot baselines, dirty queue, circuit breaker, and backfill/repair queues) |
| `src/ls_collector/hydrate.rs` | Catalog refresh, discovery error handling, generator-metadata tail-seeking, and Monitor cascade hydration |
| `src/ls_collector/worker.rs` | Background summary stream/poll loop, dirty cascade ingestion, and async project backfill/root repair tasks |
| `src/ls_collector/tests.rs` | Unit tests for LS catalog attribution, step folding, state transitions, hydration, and background ingestion |
| `src/sidecar_ui/mod.rs` | Token-gated Sidecar & standalone UI Axum server (`GET /`, `POST /_api/*`, `GET /_bridge/v1/ls-snapshot`) |
| `src/sidecar_ui/auth.rs` | Browser `?code=` exchange, `HttpOnly; SameSite=Strict` refresh cookie, and `Sec-Fetch-Site` CSRF defense |
| `src/sidecar_ui/surface.rs` | `HostSurface` (`desktop_sidecar`, `hub_sidecar`, `standalone_browser`) detection and ancestor lookup |
| `src/ui_cmd.rs` | `agy-companion ui` standalone browser dashboard (`--port`, `--no-open`, `--detach`, `ssh -L`) |
| `src/sidecar_ui/caches.rs` | Wall-clock `SystemTime` TTL `AntigravitySubscriptionCache` and `OpenCodeGoUsageCache` wiring |
| `src/sidecar_ui/ls_snapshot.rs` | `0600` `sidecar-snapshot-<pid>.json` lifecycle and `token`-gated `GET /_bridge/v1/ls-snapshot` handler |
| `src/sidecar_ui/dev_debug.rs` | `dev-debug`-only `POST /_api/{get,set}_debug_config` Sidecar UI handlers |
| `src/sidecar_ui/tests/*` | Unit tests for Sidecar Web UI auth/CSP, `ls_snapshot`, LS/subscription/Ollama/OpenCode Go overlays, updates |
| `src/mcp/mod.rs` | Read-only `agy-companion mcp` stdio forwarder module exports |
| `src/mcp/forwarder.rs` | Local stdio JSON-RPC 2.0 MCP server, `McpBridgeCache` (`FileStamp` + `401`/transport retry), and `:24141` `GET /_bridge/v1/provider-status` REST bridge client |
| `src/mcp/pid.rs` | `0600` `mcp-<pid>.pid` RAII guard and cleanup helper for uninstall lifecycle |
| `src/mcp/tests.rs` | Unit tests for stdio JSON-RPC framing, `McpBridgeCache` `FileStamp` / `401` retry, offline tool error handling, and `mcp-<pid>.pid` |
| `src/update_manager/mod.rs` | `UpdateManager`, `UpdateManagerOptions`, status snapshots, disk-state reload/commit, and public re-exports |
| `src/update_manager/fetcher.rs` | `VersionFetcher`/`HttpVersionFetcher`, S3 host allow-list, bounded HTTP fetches, and npm/PyPI/GitHub parsers |
| `src/update_manager/runner.rs` | Safe `PATH`/Homebrew/fnm/nvm executable resolution, `build_child_path`, and env-scrubbed `build_upgrade_command` |
| `src/update_manager/scheduler.rs` | Background `UpdateScheduler` loop, trigger evaluation, manual preemption, and `UpdateCheckLock` orchestration |
| `src/update_manager/upgrade.rs` | `UpgradeLockInfo` (`upgrade.lock`), detached one-click upgrade waiter, external reconcile, and `upgrade.log` hints |
| `src/update_manager/tests.rs` | Unit tests for version fetchers, runner resolution, scheduler timing, multi-window locking, and detached upgrades |
| `src/daemon.rs` | Detached daemon spawning with env scrubbing, `wait_for_daemon_healthy`, `proxy.<port>.lock`, and `proxy.pid` |
| `src/process.rs` | Zero-unsafe 4-layer PID verification (`serve` & `mcp`), OS inspection, graceful stop, and Antigravity ancestor walk |
| `src/doctor/mod.rs` | Doctor options/report types, public formatting re-exports, and `run_doctor`/`execute_doctor` orchestration |
| `src/doctor/checks_auth.rs` | S6 permission/symlink/size inspection for `auth/*.json` and multi-provider credential validation |
| `src/doctor/checks_runtime.rs` | Config, `/health` probe, `GEMINI_API_KEY`/`GOOGLE_GEMINI_BASE_URL` env, and update-cache checks |
| `src/doctor/checks_cli_hub.rs` | Non-critical `agy` CLI, `agyc` launcher, `antigravity-cli/` C5 data, watch-clients, and Hybrid Mode checks |
| `src/doctor/format.rs` | Human-readable and JSON report formatters plus update-check age formatting |
| `src/doctor/tests.rs` | Unit tests for `doctor` permissions, symlink/size guards, key redaction, multi-provider auth, and health probes |
| `src/models.rs` | `customModelsConfig` generator emitting canonical `<provider_code>--<escaped>` slugs for enabled providers |
| `src/launch/{mod,cli}.rs` | `agy-companion launch` Desktop & `agyc` / `--cli` Hybrid Mode launcher with MCP env restoration |
| `src/reopen/mod.rs` | Windows "Reopen with Companion" (`ReopenManager`, `reopen.lock`, ancestor walk, `launch --after-exit`) |
| `src/reopen/windows.rs` | Native process-handle exit wait; hidden PowerShell for WMI discovery, helper creation and token-verified cancellation |
| `src/reopen/tests.rs` | Unit tests for ancestor filtering, path quoting, `reopen.lock` lifecycle, and exit-wait behavior |
| `src/hook_env.rs` | Fast `hook-env` helper detecting Antigravity parent PIDs, ensuring daemon startup, and printing port |
| `src/integration.rs` | `integration` CLI subcommand (`enable`, `disable`, `status`) formatting and orchestration |
| `src/install/mod.rs` | `run_install` orchestration, Windows versioned `bin/<ver>/` staging/pruning, channel persistence, `InstallReport` |
| `src/install/uninstall.rs` | `run_uninstall` (RC, `env.sh`, plugin-before-proxy/MCP stop, versioned `bin/`, stale discovery cleanup, `--purge`) |
| `src/install/bundle.rs` | 9-file `EMBEDDED_PLUGIN_FILES` staging, `~/.local/bin` symlinks, and two-step atomic swaps |
| `src/install/safety.rs` | Directory-chain symlink checks (`companion-core::fs_safe`), safe removal guards, and path normalization |
| `src/install/proxy.rs` | Install-time proxy startup and same-version/version-skew daemon replacement |
| `src/install/windows.rs` | Windows `sidecar.json` & `mcp_config.json` manifest derivation and Start Menu `.lnk` shortcut management |
| `src/install/windows_plugin.rs` | Windows sibling-staged plugin swaps, S6-safe in-place sync fallback, and locked-dir uninstall recovery |
| `src/install/format.rs` | Human-readable and JSON formatting for install/uninstall reports |
| `src/install/tests.rs` | Unit tests for 9-file bundle parity, plugin docs/skill contracts, Windows manifests, and swap rollback |
| `tests/common/mod.rs` | Shared integration test harness (`ChildGuard`, `DetachedPidFileGuard`, port allocator, `spawn_serve_*`) |
| `tests/cli_integration.rs` | Integration tests for `serve`, `mcp`, `doctor`, `models`, `hook-env`, `integration`, `launch`, and `install` |
| `tests/cli_integration/mcp.rs` | Integration tests for `agy-companion mcp` stdio lifecycle and `stdout` purity |
| `tests/cli_integration/dev_debug.rs` | Release (`404`) and `dev-debug` integration tests (capture, redaction, TTL sweep, `--purge`) |
