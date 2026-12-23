---
status: canonical
last_verified: 2026-12-22
---

# Native Dock/Launcher Integration, CloudCode Transparency, Install & Upgrade Lifecycle

> **Status:** Canonical (`v0.2.x`)
> **Scope:** CloudCode Pro/PayGo/Enterprise transparency, Managed On-Demand Daemon, zero-`eval` login-shell integration, one-command `install`/`uninstall`, Windows parity, and sleep-resilient update/upgrade lifecycle.

This design documents how `agy-companion` integrates seamlessly with the stock Google Antigravity desktop Dock/Spotlight/Launcher icon across macOS, Linux, and Windows while keeping personal Google AI Pro, PayGo, and Enterprise CloudCode routing transparent and reversible.

---

## 1. Problem & Timing Constraints

When Antigravity App starts from macOS Dock/Spotlight or a Linux desktop launcher, Electron resolves the user's login-shell environment (`$SHELL -ilc ...` with `ANTIGRAVITY_RESOLVING_ENVIRONMENT=1`, bounded at 10s), then spawns `language_server` before the plugin sidecar manager starts:

- `language_server` reads `CLOUD_CODE_URL` at **`T+72ms`** and calls `POST /v1internal:fetchAvailableModels` at **`T+839ms`**.
- `SidecarManager` starts the plugin's `proxy` sidecar *after* authentication completes at **`T+~2,200ms`** (~1.5s too late for initial model catalog discovery and unable to inject env vars into `language_server`).

**Non-invasive contract:** `agy-companion` **never** patches `/Applications/Antigravity.app` (preserves code signing) and **never** mutates `~/.gemini/config/config.json`.

### End-to-End Boot, Runtime & Env-Isolation Flow

```text
  [macOS / Linux: User clicks stock Antigravity Dock / Spotlight / Launcher icon]
         |
         v
  Electron main process runs: $SHELL -ilc ... (ANTIGRAVITY_RESOLVING_ENVIRONMENT=1)
         |
         v  Zsh (~/.zlogin) / Bash (existing login profile or ~/.profile) / Fish (conf.d/agy-companion.fish)
  Sources owned 0600 ${XDG_DATA_HOME:-$HOME/.local/share}/agy-companion/env.sh
         |-- If SSH_CONNECTION or SSH_CLIENT is set (and AGY_COMPANION_ALLOW_REMOTE_SSH != 1)
         |      -> no-op (Remote SSH safe)
         |-- If ANTIGRAVITY_RESOLVING_ENVIRONMENT=1 and AGY_COMPANION_HOOK_ACTIVE != 1:
         |      -> Runs: agy-companion hook-env --ensure-running --print-port (ZERO eval!)
         |            |-- Verifies ~/.gemini/config/plugins/agy-companion/plugin.json exists (else fail-open)
         |            |-- Probes http://127.0.0.1:<port>/health (250ms timeout, 64 KiB body cap)
         |            |-- If unreachable: spawns detached Managed On-Demand Daemon
         |            |     agy-companion serve --idle-shutdown-secs 1800 [--watch-pid <ANTIGRAVITY_PID>]
         |            |     (walks ancestor PIDs under ANTIGRAVITY_RESOLVING_ENVIRONMENT=1 to tie lifetime
         |            |      to Antigravity.app, inherits live HTTPS_PROXY / XDG_*, writes 0600 proxy.pid & proxy.log)
         |            `-- Prints validated u16 port ONLY (or empty stdout, exiting 0 -> fail-open to stock Google)
         |      -> Exports CLOUD_CODE_URL, GOOGLE_GEMINI_BASE_URL, conditional GEMINI_API_KEY
         |         (NEVER overwrites or copies a real GEMINI_API_KEY or GOOGLE_API_KEY),
         |         sets AGY_COMPANION_HOOK_ACTIVE=1, and merges JETSKI_MCP_ENV_RESTORE_PREFIX / _VARS.
         v
  language_server boots (T+0ms)
         |-- T+72ms:  Overrides CloudCodeServerURL -> http://127.0.0.1:<port>
         |-- T+839ms: POST /v1internal:fetchAvailableModels -> local proxy (ALREADY WARM)
         |              |-- Day-0 (no real API key saved): returns upstream JSON UNTOUCHED
         |              `-- Key saved: preserves ALL native Google models + appends (AI Studio) models
         |-- T+2.2s:  SidecarManager runs `serve --adopt-running` (500ms health poll; owns Aux Panel UI; NEVER binds :24141)
         |              |-- Watches spawning parent (`getppid()` / Windows process handle) & Antigravity ancestor;
         |              |     exits cleanly (closing Sidecar UI before bootstrap spawn or self-`exec`) if orphaned
         |              |-- Adopts warm bootstrap daemon (toggling/restarting plugin never breaks :24141)
         |              |-- Watches `<plugin_dir>/plugin.json` (`AGY_COMPANION_PLUGIN_DIR` -> `AGY_PLUGINS_DIR`
         |              |     -> default plugins dir) in standby
         |              |-- Converges toward `desired_version = plugin.json.version ?? running_version`:
         |              |     * Direct skew (`health != running == desired`): spawns `current_exe()` `--replace-stale`
         |              |     * Plugin advance/rollback (`health != desired != running`): passively polls local
         |              |       candidate binaries (`AGY_COMPANION_BIN` -> dev `target/{debug,release}` -> startup
         |              |       `current_exe()` -> cache `bin/` -> `$PATH`) gated by `(dev, ino, len, mtime)` + `--version`
         |              |       and spawns the matching binary with `--replace-stale` (+ `--watch-pid`, sidecar
         |              |       UI/LS/plugin env scrubbed) for ~10-20ms zero-drop SSE handoff; old sidecar stays
         |              |       alive and goes idle once `/health.version == desired_version`
         |              |     * Same-version rebuild (`health == desired == running`, Unix): on the 2s poll, if
         |              |       `startup_exe`'s `(dev, ino, len, mtime)` fingerprint changed and `--version` still
         |              |       matches `desired` (fail-closed), self-`exec`s in-place (preserving PID and re-binding
         |              |       the Sidecar Web UI without a version bump or `Cmd+Q`; Windows unchanged)
         |              `-- Recovers :24141 in <1s on any mid-session crash by spawning a detached `bootstrap`
         |                  daemon (sidecar UI/LS/plugin env scrubbed; killing the sidecar leaves :24141 alive)
         |-- MCP servers (gemini-api, 3P): restored via JETSKI_MCP_ENV_RESTORE_* + run-companion.sh scrub
         `-- Integrated terminals ($SHELL -l): env.sh value-guarded ${VAR+x} 3-state scrub restores clean env
```

---

## 2. PR 1 — Google AI Pro / PayGo / Enterprise CloudCode Transparency & Daemon Primitives

### 2.1 Accurate, OAuth-Refresh-Safe CloudCode `auto` Routing

Consumer Google AI Pro accounts populate a non-empty managed `cloudaicompanionProject` field, so treating any `"project"` key as PayGo/Business misrouted personal accounts to `prod`. PR 1 deletes `request_hints_business_project` and enforces a strict precedence order in `crates/companion-proxy/src/cloudcode/` (`routing.rs` / `metadata.rs`):

1. **Explicit fixed `cloudcode.upstream`** (any value other than `"auto"`): honors the configured upstream directly.
2. **Enterprise entitlement hint:** `fetchAvailableModels` request body containing `entitlement.userTier` routes to `https://cloudcode-pa.googleapis.com` (`prod`) with `strip_user_project = true`.
3. **`User-Agent` `auth_method=` hint:** `auth_method=gcp` or `auth_method=adc` routes to `prod`; `auth_method=consumer` routes to `https://daily-cloudcode-pa.googleapis.com` (`daily`).
4. **`loadCodeAssist` tier inspection:** inspects both `paidTier.usesGcpTos` and `currentTier.usesGcpTos` plus `gcp-*` tier prefixes, with `prod` -> `daily` fallback on non-2xx/transport failure.
5. **Unresolved `fetchAvailableModels`:** defaults to `daily` first with metadata-only `daily` <-> `prod` fallback when upstream returns non-2xx or empty `models`.

**Per-Account LRU & Hot-Reload Preservation (zero new crates):**
- An 8-entry bounded LRU keyed by 128-bit SipHash-1-3 (`std::collections::hash_map::RandomState` x2; raw Bearer tokens are never stored on the heap) stores `AccountRoute { use_prod, strip_user_project }`.
- On hourly OAuth token refresh (cache miss on `forward_raw`), routing checks `User-Agent` `auth_method=` and falls back to `last_resolved_prod`, preventing PayGo/Enterprise sessions from bouncing back to `daily`.
- `HotReloadProvider` preserves the `Arc<CloudCodeClient>` (and routing cache) across config hot-reloads whenever `cloudcode.upstream` and `timeout_secs` are unchanged.

**Hard Idempotency Invariant:**
- `daily` <-> `prod` fallback and the 1-time Enterprise `403` retry without `x-goog-user-project` run **ONLY** on read-only metadata RPCs (`fetchAvailableModels`, `loadCodeAssist`, `listExperiments`) — **NEVER** on generation or streaming RPCs (`streamGenerateContent`, etc.).

**Transport, Timeout & Model Slot Fidelity:**
- Conditional `.no_proxy()` on `CloudCodeClient` (only for loopback upstream URLs) preserves corporate `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`.
- `.http1_only()` + `.read_timeout(>=600s)` for long streaming turns, plus `tokio::time::timeout(60s)` on buffered metadata calls.
- Forwards `x-goog-request-reason` and `content-encoding`; preserves upstream `Content-Encoding` verbatim on raw fallback and Day-0 pass-through (S4).
- Deterministic placeholder enum slot assignment across `MODEL_PLACEHOLDER_M334..=M399` plus Gemini Helium's disjoint `M1000..=M1099` band (`M1000..=M1003` curated, independent of `default_model` ordering; see [ADR 0001](../decisions/0001-ollama-native-adapter.md)) and `XHigh` (`thinkingLevel: 7`) support.

### 2.2 Day-0 UX, Sentinel Quarantine & Managed On-Demand Daemon

- `PROXY_PLACEHOLDER_API_KEY` (`"agy-companion-local"`) lives in `companion-core` (`is_placeholder_api_key`) and is quarantined across `companion-providers`, `companion-proxy`, `companion-ui`, and `doctor` so it never leaks upstream or false-passes diagnostics.
- On Day-0 (`!has_configured_api_key`), `POST /v1internal:fetchAvailableModels` returns upstream JSON and headers untouched (hiding `(AI Studio)` models until a real API key is saved).
- `GET /api/stats` exposes structured `StatsSnapshot` JSON (`{ "usage": { ... }, "cloudcode": { "mode", "resolved_upstream", "last_catalog_refresh_at_ms", "last_catalog_included_proxy_models" } }`).
- Unsupported non-Gemini-3.8+/4+ `400` responses include the actionable hint `unset GOOGLE_GEMINI_BASE_URL to reach Gemini API directly`.
- Managed On-Demand Daemon primitives: `--watch-pid <PID>` (zombie- and PID-reuse-safe parent tracking that exits cleanly within ~1–2s after `Antigravity.app` quits once `in_flight_requests == 0`), `--idle-shutdown-secs 1800` fallback guarded by active in-flight requests and open SSE streams (passive `/health` and `/api/stats` probes do not reset idle time), `--replace-stale` smooth version-skew handoff (pre-initialized `ProxyState` and pre-lock `watch_pid` snapshot, serialized per-port via an S6-validated 0-byte OS startup lock `proxy.<port>.lock` acquired before bind and released right before `serve_on_listener`, carrying over `last_catalog_refresh_at_ms` / `last_catalog_included_proxy_models` from the outgoing daemon's `/api/stats` so Hybrid Mode detection never resets across handoffs, fail-closed `proxy.pid`/PID-verification and non-companion `/health` rejection with zero `SIGTERM`, 4-layer OS-verified non-blocking `SIGTERM` without `SIGKILL`, `10ms` bind tight-poll while the old daemon drains active SSE streams, and idempotent exit `0` when a matching version already owns the port), `64 KiB`-capped `/health` probe with optional `role` (`"bootstrap"` | `"standalone"` — port `24141` is exclusively owned by a detached `bootstrap` daemon or manual `standalone` `agy-companion serve`, never a sidecar), `500ms` `--adopt-running` standby polling with parent/Antigravity-ancestor liveness watching (exits cleanly and shuts down Sidecar UI if orphaned at startup or on parent/ancestor exit before spawning a bootstrap daemon or self-`exec`ing), detached-bootstrap crash recovery, and plugin-manifest self-upgrade watching (`plugin/scripts/run-companion.sh` exports `AGY_COMPANION_PLUGIN_DIR`; `serve --adopt-running` never binds the proxy port in-process or touches `proxy.<port>.lock`, recovers an unreachable `listen_port` in `<1s` by spawning a detached `bootstrap` daemon with sidecar UI/LS/plugin env scrubbed so killing or restarting the sidecar leaves `:24141` alive, fail-closed reads `plugin.json`, passively polls local candidate binaries gated by `(dev, ino, len, mtime)` on Unix (`(len, mtime)` on Windows) + exact `--version` match whenever `/health` differs from `plugin.json`, spawns the matching binary with `--replace-stale` + `--watch-pid` while scrubbing `ANTIGRAVITY_SIDECAR_WEB_PORT`, `ANTIGRAVITY_SIDECAR_UI_TOKEN`, `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and `AGY_COMPANION_PLUGIN_DIR`, and once `/health` converges self-`exec`s the upgraded binary in-place on Unix — preserving PID and re-binding the Sidecar Web UI with zero version skew (and likewise self-`exec`s on Unix same-version local dev rebuilds when `startup_exe`'s `(dev, ino, len, mtime)` fingerprint changes and `--version` still matches `desired_version` on the 2s poll, without a version bump or `Cmd+Q`) — while staying alive without downgrading on Windows), atomic `0600` structured `proxy.pid` (PID-matched `ProxyPidGuard::drop` race safety), and `0600` rotating `5 MiB` `proxy.log`.

| Criterion | OS User Service (`launchd` / `systemd --user`) | Managed On-Demand Daemon + `SidecarManager` (Chosen) |
| --- | --- | --- |
| Live `HTTPS_PROXY` & `~/.zshrc` `XDG_*` | Stripped by OS service manager | Inherited automatically from `$SHELL -ilc` |
| macOS Login Items alert | Triggers "Background Items Added" popup | Zero OS popups |
| Idle footprint after `Cmd+Q` | Runs 24/7 | Exits cleanly within ~1–2s via `--watch-pid` (with `--idle-shutdown-secs 1800` fallback) |
| Version bump / rebuild handoff | Manual restart drops active streams | ~10–20ms zero-drop SSE handoff via sidecar `--adopt-running` -> detached `--replace-stale` |
| Mid-session crash recovery | Fast, but fights `SIGTERM` / port changes | `<1s` detached `bootstrap` respawn via `SidecarManager` `serve --adopt-running` (`500ms` poll; sidecar never binds `:24141`) |
| Cross-platform portability | Divergent (`launchd` / `systemd` / Windows Task) | One unified lifecycle across macOS, Linux, WSL, containers, Windows |

---

## 3. Dock / Launcher Integration (`env.sh`, Shell RC Hooks & Sidecar Web UI)

- **Zero-`eval` `0700`/`0600` owned `env.sh`:** Written to `${XDG_DATA_HOME:-$HOME/.local/share}/agy-companion/env.sh`. Invokes `agy-companion hook-env --ensure-running --print-port` and validates the numeric port via POSIX `case` (zero `eval`, zero `| source`).
- **Remote SSH guard:** Skips injection whenever `SSH_CONNECTION` or `SSH_CLIENT` is non-empty unless `AGY_COMPANION_ALLOW_REMOTE_SSH=1` is explicitly exported.
- **Collision-safe native MCP restoration:** Reuses any valid pre-existing `JETSKI_MCP_ENV_RESTORE_PREFIX` (defaulting to `AGY_COMPANION_ORIG_`) and appends overridden variables to `JETSKI_MCP_ENV_RESTORE_VARS`. Never touches `GOOGLE_API_KEY` and never copies or overwrites an existing real `GEMINI_API_KEY`.
- **Value-guarded 3-state integrated-terminal scrub:** When `AGY_COMPANION_HOOK_ACTIVE=1` is inherited by integrated login terminals (`$SHELL -l`), `env.sh` restores original `CLOUD_CODE_URL`/`GOOGLE_GEMINI_BASE_URL` via POSIX `${VAR+x}` 3-state checks, unsets `GEMINI_API_KEY` only when equal to `"agy-companion-local"`, and clears all companion hook variables.
- **Shell RC placement & dotfile safety:**
  - Zsh: `${ZDOTDIR:-$HOME}/.zlogin` (runs after `.zshrc`, survives `.zshrc` `ANTIGRAVITY_RESOLVING_ENVIRONMENT` early returns, leaves Stow/Nix `.zshrc` untouched, and is deleted cleanly on disable/uninstall when empty).
  - Bash: first existing of `~/.bash_profile`, `~/.bash_login`, `~/.profile`, falling back to `~/.profile`.
  - Fish: `${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/agy-companion.fish` (zero `| source`).
  - Symlinked or read-only RC files (Nix, Home Manager, Stow, Chezmoi) are never silently mutated; status reports `state: "manual_required"` with a 1-line static snippet (CLI opts in explicitly via `--follow-rc-symlink`).
  - Marker parser matches `# >>> agy-companion` and `# <<< agy-companion` prefixes and fails closed with exact 1-based line numbers on unbalanced or corrupted markers.
- **CLI & Sidecar Web UI:** Provides `hook-env --ensure-running --print-port`, `integration enable|disable|status [--shell] [--rc-file] [--binary] [--follow-rc-symlink] [--json]`, `launch` (`JETSKI_MCP_ENV_RESTORE_*` + `--idle-shutdown-secs 1800`), `POST /_api/set_launcher_integration` (`{ enabled: bool }`, `#[serde(deny_unknown_fields)]`, async mutex serialized, `follow_rc_symlink: false`), and the embedded single-file Sidecar Web UI (`< 512,000` bytes, strictly S5 zero-`innerHTML`; see [`aux-panel-ui.md`](aux-panel-ui.md)).

---

## 4. One-Command Install, Upgrade, Clean Uninstall & Windows Parity

### 4.1 Distribution Policy (`npx` / `npm` / `uvx` — No Web Bootstrap Scripts)

Across macOS, Linux, and Windows, distribution leads exclusively with package-managed native binary shims delegating to the single Rust `install` / `uninstall` engine:

- **Hero one-command install:** `npx -y agy-companion@latest install`
- **Global npm alternative:** `npm i -g agy-companion && agy-companion install`
- **Python / `uvx` alternative:** `uvx --refresh agy-companion install`
- **Upgrade:** Re-run `npx -y agy-companion@latest install` (or `npm i -g agy-companion@latest && agy-companion install`), or click **Update** in the Sidecar Web UI header.
- **Uninstall:** `npx -y agy-companion@latest uninstall [--purge]` (or `agy-companion uninstall [--purge]`).

Standalone web bootstrap scripts are intentionally omitted to avoid duplicate downloader maintenance, pipe-to-shell trust friction, and platform script drift.

### 4.2 Embedded 9-File Plugin Bundle & Race-Free `install`

- All 9 files in `plugin/` (`README.md`, `assets/logo.svg`, `sidecars/proxy/sidecar.json`, `skills/companion/SKILL.md`, `skills/lead-worker/SKILL.md`, `skills/worker/SKILL.md`, `scripts/run-companion.sh`, `mcp_config.json`, and `plugin.json` **last**) are embedded into `crates/companion-cli/src/install/bundle.rs` via `include_str!` and enforced by a byte-for-byte Rust unit test against `./plugin/`.
- `agy-companion install [--plugins-dir <PATH>] [--no-launcher-hook] [--no-start-proxy] [--force] [--channel <npx|uvx|direct|local>] [--json]`:
  1. Validates `--plugins-dir` (S6 fail-closed) and enforces a **dev-symlink guard** refusing to overwrite symlinked plugin checkouts unless `--force` is passed (which unlinks only the symlink, never its target).
  2. On fresh install (when `config.json` does not exist), probes `127.0.0.1:24141..=24150` (even with `--no-start-proxy`) and persists an auto-selected free port to `0600` `config.json` if `24141` is occupied by a non-companion process.
  3. Stages the stable binary (`<data_dir>/bin/agy-companion[.exe]`), `.version`, and 9-file plugin directory (`.agy-companion.stage.<uuid>`, writing `plugin.json` last) with RAII cleanup guards. On Windows, staging also prepares `<data_dir>/bin/<version>/agy-companion.exe` for `mcp_config.json` (while `sidecars/proxy/sidecar.json` points to `stable_bin`) and uses the verified parent of `--plugins-dir` outside watched `plugins/` (falling back to direct creation if unavailable).
  4. Executes a tight atomic swap for the binary + `.version`, creates an optional `~/.local/bin/agy-companion` symlink (never overwriting existing regular files or foreign symlinks), and performs a 2-step same-filesystem plugin swap (`.backup.<uuid>` with rollback on rename failure and zero leftover staging/backup dirs). On Windows, `<data_dir>\bin\<version>\agy-companion.exe` is committed **before** `apply_windows_plugin_install` on both fresh installs and upgrades so `mcp_config.json` never points to a missing binary (afterwards pruning older `<version>` subdirectories best-effort); on upgrades, `plugin_target` is updated *before* `stable_bin` / `.version` so a locked manifest never leaves the binary ahead of `plugin.json`; if the 2-step directory move hits a Windows handle lock (`os error 5 | 32 | 33`), it falls back to an S6-validated, bounded-snapshot in-place sync (`plugin.json` last, skipping identical bytes, warning on locked empty stale subdirectories, and rolling back on file lock errors).
  5. Starts the detached daemon from the permanent `stable_bin` path (not an ephemeral `npx` cache path), or replaces a version-skewed running proxy using **4-layer zero-`unsafe` PID verification** (PID sanity -> optional `/health` -> OS `argv[0]`/`serve` identity check via `/proc`, `/bin/ps`, or `Get-CimInstance` -> graceful stop + re-verified escalation).
  6. Configures the login-shell hook on Unix (or reversible Start Menu `Antigravity (Companion).lnk` on Windows) and prints `$PATH`-aware uninstall guidance plus explicit `Cmd+Q` / full-quit instructions.

### 4.3 Race-Free `uninstall` Ordering

`agy-companion uninstall [--plugins-dir <PATH>] [--purge] [--dry-run] [--json]` executes in strict race-free order:

1. Strip marker blocks across all known shell RC files (`.zlogin`, `.zprofile`, `.zshrc`, `.bash_profile`, `.bash_login`, `.profile`, `fish/conf.d/agy-companion.fish`), deleting empty `.zlogin` and `agy-companion.fish` while preserving user lines and reporting symlinked/read-only files in `rc_manual_remaining`.
2. Delete `<data_dir>/env.sh` (instant global neutralization even on read-only Nix dotfiles).
3. **Delete `<plugins_dir>/agy-companion` BEFORE stopping the proxy/MCP processes** to eliminate Antigravity `SidecarManager`'s `"restart_policy": "on-failure"` and MCP respawn races. Unlinks symlinks without deleting targets, and refuses to delete foreign directories (missing or non-companion `plugin.json`) with a warning and exit `0`. On Windows, if directory removal hits a handle lock (`os error 5 | 32 | 33`), `plugin.json`, `mcp_config.json`, and `sidecars/proxy/sidecar.json` are deleted first, cleanup retries after Step 4 stops the proxy and MCP processes, and any still-held empty directory warns cleanly without aborting Steps 5–6.
4. Stop any verified companion proxy (`proxy.pid`) and active `mcp` processes (`mcp-<pid>.pid`) via 4-layer zero-`unsafe` PID verification (never signaling unrelated PIDs), clean up stale `mcp-bridge.json` / `sidecar-snapshot-*.json` discovery files, and remove `proxy.pid` + Windows `.lnk`.
5. Verify `~/.local/bin/agy-companion` symlink ownership **before** removing `stable_bin` (so macOS `/var` -> `/private/var` canonicalization succeeds), then delete `stable_bin`, `.version`, `<bin_dir>/<version>/` directories (warning cleanly on locked old version dirs), and empty `bin/`.
6. Preserve `config.json` and `usage/` by default; `--purge` deletes `config.json`, `usage/`, `proxy.log`, `proxy.log.1`, `mcp-bridge.json`, `sidecar-snapshot-*.json`, `mcp-*.pid`, `sidecar_data/agy-companion/`, and prunes empty parent directories. `~/.gemini/config/config.json` and `/Applications/Antigravity.app` are **never** touched.

### 4.4 Hardened `plugin/scripts/run-companion.sh` & Windows Parity

- `plugin/scripts/run-companion.sh` (Bash 3.2 `/bin/bash -n` & S8 clean): scrubs injected proxy env vars via `exec_clean` before every `exec` (preserving real `GEMINI_API_KEY` and `GOOGLE_API_KEY`), keeps `stdout` completely pure for `mcp` stdio JSON-RPC framing, honors `XDG_DATA_HOME` (absolute, no `..`), and checks version-matched cache directories **before** unversioned `$PATH` (falling back to `$PATH` when `.version` mismatches or cache is missing).
- **Windows parity:** `launch.rs` auto-discovers `%LOCALAPPDATA%\Programs\Antigravity\Antigravity.exe` and `%ProgramFiles%\Antigravity\Antigravity.exe`; `install/windows.rs` synthesizes direct-`.exe` `sidecars/proxy/sidecar.json` (`<data_dir>\bin\agy-companion.exe`) and `mcp_config.json` (`<data_dir>\bin\<version>\agy-companion.exe`, avoiding `ERROR_SHARING_VIOLATION` locks during upgrades) on `#[cfg(windows)]` (zero `bash` dependency) and manages a reversible Start Menu shortcut `Antigravity (Companion).lnk` (`CREATE_NO_WINDOW`, `WindowStyle = 7`). Registry environment mutations and `setx`-style global overrides are strictly prohibited.

### 4.5 Windows "Reopen with Companion" (`reopen/{mod,windows}.rs`)

When Antigravity is opened on Windows from a taskbar pin or the regular `Antigravity` shortcut, `CLOUD_CODE_URL` is unset, so the Aux Panel offers a one-click **Reopen with Companion** action (`POST /_api/reopen_with_companion`):

- **Why WMI `Win32_Process.Create` is required:** `Antigravity.exe` places the plugin sidecar inside a Windows Job Object with `LimitFlags = 0x2000` (`KILL_ON_JOB_CLOSE`) without `BREAKAWAY_OK`, so `CreateProcess` with `CREATE_BREAKAWAY_FROM_JOB` fails with `ERROR_ACCESS_DENIED (5)`. Spawning via `powershell.exe` `Invoke-CimMethod` (`Win32_Process.Create`) runs the helper as a child of `WmiPrvSE.exe` outside the job, surviving when the user quits Antigravity (zero new crates; `#![forbid(unsafe_code)]`).
- **Hidden, clean-env, zero-interpolation spawn:** Launches `agy-companion launch --after-exit <antigravity-pid> --config <cfg> --app <exe>` with `ShowWindow = 0`, `CreateFlags = 8` (`DETACHED_PROCESS`), and `CREATE_NO_WINDOW`. Omitting `Win32_ProcessStartup.EnvironmentVariables` gives the helper a clean user default environment (never inheriting `CLOUD_CODE_URL` or sidecar secrets/vars), with an explicit live `CurrentDirectory` (`config` dir -> home -> temp) and validated, double-quoted absolute paths + integer PID passed via `AGY_COMPANION_REOPEN_CMDLINE` / `AGY_COMPANION_REOPEN_CWD` env vars (zero PowerShell string interpolation).
- **Ancestor discovery, `reopen.lock`, cancel & wait-then-launch:** `Win32_Process` parent traversal (`MAX_ANCESTOR_HOPS = 8`) locates the `Antigravity.exe` main process while excluding `--type=*` workers and Electron-as-Node script runners (`--ms-enable-electron-run-as-node`, `--import`, `--require`, `-e`, `--eval`) and preserving `-r`. `reopen.lock` (`0600` atomic JSON `{ pid, start_token, antigravity_pid }` in `runtime_data_dir`) tracks the helper by PID + OS `CreationDate` FileTimeUtc token so dead or recycled PIDs never stick `reopen_pending`. **Cancel** (`POST /_api/cancel_reopen_with_companion`) and `uninstall` Step 4 terminate only the start-token-verified helper via `Win32_Process.Terminate` (never Antigravity), and `uninstall --purge` deletes `reopen.lock`.
- **Exit wait:** On Windows, `launch --after-exit` opens a non-inheritable `SYNCHRONIZE` handle and waits on that process in `spawn_blocking`, without PowerShell polling. The handle stays bound to the same process after attachment. A missing PID counts as exited; other open or wait failures release the helper's own lock and abort. After exit, the helper allows Electron's single-instance lock to clear, releases its own `reopen.lock`, and delegates to `run_launch`.

---

## 5. Verification & Residual Caveats

- **Verification gates:** `./scripts/agent_check.sh` (all 7 repo checks, Rust `fmt`/`clippy -D warnings`/`test`, S5 UI scanning, plugin manifest/SVG/`agy plugin validate --strict ./plugin`) plus the opaque-box isolated-`$HOME` E2E suite (`e2e/run_e2e.py --suite all`, run via `python3 -B`).
- **Residual non-login `run_command` subshells:** Non-login agent tool subshells inherit `GOOGLE_GEMINI_BASE_URL`; keeping `/v1beta/models/*` strictly Gemini-3.8+/4+-only with the explicit `400` `unset GOOGLE_GEMINI_BASE_URL to reach Gemini API directly` hint avoids widening S7 or silently billing the companion key for unrelated scripts.
- **Windows host smoke test:** Cross-platform Rust unit tests validate Windows `.exe` discovery, direct-`.exe` manifests, and PowerShell shortcut quoting on macOS/Linux; end-to-end Start Menu execution should be smoke-tested on a native Windows host when cutting releases.

---

## 6. Sleep-Resilient Update Checks & One-Click Upgrade Lifecycle

- **Channel & v2 state (`crates/companion-core/src/update.rs`):** `install --channel npx|uvx|direct|local` (auto-propagated by `bin/agy-companion.js` via `AGY_COMPANION_INSTALL_CHANNEL`) persists the install channel, `ETag`, and check timestamps in `0600` locked v2 `update-state.json` under the runtime data directory (serialized with `update-state.lock` and `update-check.lock` + `merge_update_state` for multi-window safety). `agy-companion doctor` surfaces offline update status without making network calls.
- **`UpdateScheduler` (`crates/companion-core/src/update_policy/mod.rs`):** Pure dual-clock (`wall_ms` + monotonic clock) scheduler driving `1h ± 10%` jittered checks against `registry.npmjs.org` (`npx`), `pypi.org` (`uvx`), or GitHub Releases (`direct`/`local`) with `If-None-Match` (`304 Not Modified`), wake-jump detection + wake-grace jitter, transient retry ladder, upstream rate-limit backoff, and manual check cooldown. Respects live `config.check_for_updates` (Settings → Advanced toggle, keeping manual checks working) as well as hard-disable via `AGY_COMPANION_NO_UPDATE_CHECK=1` or `CI`.
- **Detached upgrade, `upgrade.lock` (`start_token`) & Unix `execve` convergence (`crates/companion-cli/src/{update_manager,serve}.rs`):**
  - `POST /_api/start_upgrade` spawns a detached `npx`/`uvx` installer (or returns a copyable fallback command for `direct`/`local`), scrubbing sensitive env vars (`CLOUD_CODE_URL`, `GEMINI_API_KEY`, `ANTIGRAVITY_SIDECAR_*`, `ANTIGRAVITY_LS_*`, `AGY_COMPANION_*`, etc.) and recording `0600` `upgrade.lock` (`{ pid, started_at_ms, start_token }`). OS `start_token` verification defeats PID recycling and NTP clock jumps, while terminal `Succeeded`/`Failed` state commits to `update-state.json` *before* removing `upgrade.lock` so sibling windows never observe a stale race.
  - On Unix, once `--adopt-running` sees `/health.version` converge to the new `plugin.json` version, the sidecar self-`execve`s (`CommandExt::exec` in `serve/adopt.rs`) into the upgraded binary in-place (preserving PID and re-binding `ANTIGRAVITY_SIDECAR_WEB_PORT`). Likewise, `agy-companion mcp` refreshes `mcp-bridge.json` via `FileStamp` on `provider_status` calls (invalidating and retrying once on `401` if credentials rotated) without background HTTP polling or waking `--idle-shutdown-secs`. The Aux Panel UI (`ui/src/update_header.ts`) polls `/_api/get_update_status` every 2s, holds `Upgrading…` across brief `execve` reconnect blips, suppresses transient `Reopen needed` skew warnings, and auto-reloads cleanly on Unix once `binary_version` converges (on Windows, transitioning to green `✓ Updated to {version}`).
- **Open follow-ups:**
  - Windows sidecar self-convergence parity without `execve`: [GitHub Issue #199](https://github.com/Jacksunwei/agy-companion/issues/199).
  - Automated `schema_version` config migrations (`v1 -> v2+`) with pre-migration backup: [GitHub Issue #200](https://github.com/Jacksunwei/agy-companion/issues/200).
