---
status: proposed
last_verified: 2026-12-28
---

# Proposal: Supporting `agy` CLI & `agy --hub` in `agy-companion`

> **Status:** Proposal (design for review — baseline `1.1.1-dev.0` @ `a5ac8d4`)
> **Scope:** Non-invasive `agyc` launcher (`launch --cli` + `argv[0]` dispatch), single shared `:24141` multi-PID `WatchRegistry`, dual-mode UI (`hub_sidecar` + standalone `agy-companion ui`), and `~/.gemini/antigravity-cli/` data/diagnostics parity.
> **Non-goal:** Modifying user `.bashrc` / `.zshrc` / shell RC files for CLI interception (deferred as an optional future opt-in).

---

## 1. Executive Summary & Core Gaps

Hybrid Mode already works end-to-end on `agy` CLI and `agy --hub` (`http://localhost:4400`) whenever **both** `CLOUD_CODE_URL=http://127.0.0.1:24141` and `GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:24141` (plus conditional `GEMINI_API_KEY=agy-companion-local` and `JETSKI_MCP_ENV_RESTORE_*`) are present.

If only `CLOUD_CODE_URL` is set while `GOOGLE_GEMINI_BASE_URL` is missing, `fetchAvailableModels` hits `:24141` (so companion models appear in `/model`), but `GenerateContent` falls through to real `generativelanguage.googleapis.com` and fails with:

```text
Error 400: GenerateContentRequest.model: unexpected model name format
```

Four architectural gaps separate that manual proof-of-concept from a smooth, low-friction user experience:

1. **Zero-Friction CLI / `--hub` Entry Gap:** Today `env.sh` only injects Hybrid Mode during Desktop App's `ANTIGRAVITY_RESOLVING_ENVIRONMENT=1` probe (login RCs `.zlogin`/`.profile`), and explicitly scrubs those variables in integrated terminals. Terminal, WSL, container, Windows, and SSH users have no effortless way to start `agy` or `agy --hub` in Hybrid Mode.
2. **Single Shared Proxy Lifetime Gap (`--watch-pid`):** Desktop App spawns `:24141` with a single `--watch-pid <Antigravity PID>`, so `Cmd+Q` terminates `:24141` ~1–2s later even if `agy` or `agy --hub` is still active. Running two proxies against the same config/data dir would collide on `proxy.pid`, `proxy.log`, and Codex single-use OAuth refresh tokens.
3. **Dual-Mode UI & Sidecar Gap:** Public `agy` builds load plugins from `~/.gemini/config/plugins/agy-companion` but do **not** run sidecars yet (`Plugins > No plugins available` in `--hub`), whereas internal/upcoming `agy --hub` builds **do** run sidecars natively. In addition, `Monitor` shows `"No calls yet"` whenever `ls_collector` is absent.
4. **CLI Data & Diagnostics Parity Gap:** `agy` CLI and `agy --hub` store `conversation_summaries.db` and `sidecar_data/` under `~/.gemini/antigravity-cli/` (or `$ANTIGRAVITY_APP_DATA_DIR`), whereas `agy_projects.rs`, `uninstall --purge`, `doctor`, and UI copy currently assume `~/.gemini/antigravity/` and Desktop App only.

### Design Decision: Non-Invasive `agyc` First (Option B)

| Criterion | **Option B: `agyc` Launcher (Chosen)** | Option A: `.bashrc` / `.zshrc` `agy()` Wrapper (Deferred) | Option C: `PATH` Shim Overriding `agy` (Rejected) |
| --- | --- | --- | --- |
| Modifies `.bashrc` / `.zshrc`? | **No — zero dotfile edits** | Yes (marker block in interactive RC) | Requires modifying `PATH` order |
| User command | `agyc`, `agyc --hub`, `agyc -p "..."` | `agy`, `agy --hub` | `agy` |
| Install artifact | `~/.local/bin/agyc` (Unix symlink) / `<LOCALAPPDATA>\agy-companion\bin\agyc.exe` (Windows NTFS hardlink) | Shell RC snippet | `~/.local/bin/agy` shim |
| Stock `agy` untouched? | **Yes** (`agy` always stays stock) | Needs `command agy` escape hatch | Fragile (`~/.local/bin/agy` collision) |
| Cross-shell compatibility | **100%** (single Rust binary; zero Bash 3.2 / Zsh / Fish / PowerShell quirks) | Must maintain POSIX + Fish + PowerShell scripts | Fragile across shells |
| Charter `C4` posture | Strictest — zero unsolicited shell-config edits | Opt-in interactive RC edits | Highest intrusion |

> Option A (an opt-in `agy()` shell wrapper) remains a clean future follow-up if users ever want bare `agy` interception without typing the extra `c`.

---

## 2. End-State User Experience (Ending Results)

### Before vs. After

| Workflow | Today | With This Proposal (`agyc`) |
| --- | --- | --- |
| Install | `npx -y agy-companion@latest install` (Desktop App only) | Same command; also creates safe `~/.local/bin/agyc` symlink on Unix / `<LOCALAPPDATA>\agy-companion\bin\agyc.exe` NTFS hardlink on Windows (**touches zero `.bashrc`/`.zshrc`/PowerShell profiles**) |
| Run CLI TUI in Hybrid Mode | Manually export 4+ env vars + keep Desktop App open | **`agyc`** |
| Run Web UI (`--hub`) in Hybrid Mode | Manually export 4+ env vars + keep Desktop App open | **`agyc --hub`** (or `agyc --hub --hub-port 8080`) |
| Single prompt / Agent View | Manual env setup | **`agyc -p "explain main.rs"`**, **`agyc agentview`** |
| List models / start shared server | Manual env setup | **`agyc models`**, **`agyc server start`** |
| First-run Day-0 experience (0 providers) | Silent fallback or confusing model error | Non-blocking one-line stderr hint (`[agyc] No providers configured yet — run 'agy-companion ui'...`); `stdout` stays clean for `agyc -p` |
| Open Companion Dashboard (no Desktop App / public `--hub`) | Not possible without Desktop App | **`agy-companion ui`** (or `--port <P> --no-open` with `ssh -L` guidance over SSH) |
| Quit Desktop App (`Cmd+Q`) while `agyc` runs | `:24141` exits in ~1–2s, breaking `agyc` | `:24141` **stays alive** until the last registered `agyc` exits |
| Stock `agy` | Untouched | **Still untouched** (instant escape hatch) |
| Uninstall | Removes plugin & `~/.local/bin/agy-companion` | Also removes owned `agyc` symlink / `agyc.exe` hardlink (`--purge` cleans `antigravity-cli/sidecar_data/`) |

### Concrete Terminal Walkthrough

```bash
# 1. Install once (creates ~/.local/bin/agyc on Unix or agyc.exe NTFS hardlink on Windows; zero RC edits)
npx -y agy-companion@latest install

# 2. Daily CLI / --hub usage (auto-starts or reuses :24141; registers PID; execs real agy)
agyc
agyc --hub --hub-port 4400
agyc -p "summarize git status"

# 3. Open the Companion Monitor / Usage / Settings dashboard without Desktop App
agy-companion ui
# -> http://127.0.0.1:<port>/?code=<one-time-code>
# Or on a remote host over SSH:
agy-companion ui --port 43120 --no-open

# 4. Run stock agy directly whenever desired
agy
```

---

## 3. System Architecture Overview

```mermaid
flowchart TB
    subgraph Shared["Single Shared Companion Runtime (Per User)"]
        Cfg["Config & Auth: ~/.config/agy-companion/{config.json, auth/*.json}"]
        Db["Usage & Quotas: ~/.local/share/agy-companion/usage/{usage,codex,ollama,or}.db"]
        Proxy["Shared Proxy: 127.0.0.1:24141 (WatchRegistry + 0600 proxy.pid control_token)"]
    end

    Desktop["Desktop App Sidecar (desktop_sidecar): serve --adopt-running"]
    Cli["agyc / agy-companion launch --cli: execs agy / agy --hub"]
    HubSidecar["Native agy --hub Sidecar (hub_sidecar): when host supports sidecars"]
    Ui["Standalone Web UI: agy-companion ui (127.0.0.1:0, ?code= + HttpOnly cookie)"]
    Upstreams["Upstreams: CloudCode + AI Studio / Codex / Ollama / OpenRouter / OpenCode Go / Local Ollama"]

    Desktop -->|"POST /_internal/watch-pid (desktop)"| Proxy
    Cli -->|"POST /_internal/watch-pid (cli / cli_hub)"| Proxy
    HubSidecar -->|"POST /_internal/watch-pid (cli_hub)"| Proxy
    Desktop -->|"v1internal + v1beta"| Proxy
    Cli -->|"v1internal + v1beta"| Proxy
    Ui -->|"GET /api/stats?scope=active + usage.db"| Proxy
    Proxy --> Upstreams
    Proxy --> Db
    Proxy --> Cfg
```

- **One proxy (`127.0.0.1:24141`)** serves Desktop App, `agyc` TUI, `agyc --hub`, and `agy-companion ui` concurrently.
- **One `proxy.pid` / `proxy.log` / Codex OAuth manager** eliminates multi-proxy collisions and refresh-token races.
- **Separate UI listener (`127.0.0.1:0` or `--port <P>`)** in `agy-companion ui` keeps `:24141` strictly proxy-only and survives proxy restarts.

---

## 4. End-to-End Request & Lifecycle Sequence (`agyc` / `agyc --hub`)

```mermaid
sequenceDiagram
    actor User
    participant Agyc as "agyc (PID P)"
    participant Proxy as "agy-companion proxy (:24141)"
    participant PidFile as "proxy.pid (0600)"
    participant Agy as "agy / agy --hub (same PID P via exec)"
    participant Cloud as "Upstream CloudCode"
    participant Prov as "Upstream Provider (e.g. OpenCode Go)"
    participant Desk as "Desktop App"

    User->>Agyc: Run "agyc" or "agyc --hub"
    Agyc->>Agyc: argv[0] dispatch -> classify_agy_args()
    alt Skip (help, version, plugin, mcp, login, logout, etc.)
        Agyc->>Agy: exec agy (no proxy, clean env)
    else WarmOnly (models, server start|restart) or Watch (TUI, --hub, -p, server run)
        Agyc->>Proxy: GET /health (250ms probe)
        opt Proxy unreachable (cold start)
            Agyc->>Proxy: Spawn detached bootstrap (--idle-shutdown-secs 1800)
            Proxy->>PidFile: Write 0600 { pid, version, control_token }
            Agyc->>Proxy: Poll GET /health until Ready
        end
        opt Mode == Watch
            Agyc->>PidFile: Read control_token (0600, symlink-rejected)
            Agyc->>Proxy: POST /_internal/watch-pid { pid: P, kind: cli|cli_hub } (X-Proxy-Control-Token)
            Proxy-->>Agyc: 200 OK (WatchRegistry stores (P, start_token), ever_watched = true)
        end
        Agyc->>Agyc: Set CLOUD_CODE_URL, GOOGLE_GEMINI_BASE_URL, conditional GEMINI_API_KEY, JETSKI_MCP_ENV_RESTORE_*
        Agyc->>Agyc: If 0 providers configured: emit 1-line Day-0 stderr hint
        Agyc->>Agy: Unix execve(agy) (preserves PID P, start_token, foreground TTY)
    end

    Agy->>Proxy: POST /v1internal:loadCodeAssist & /v1internal:fetchAvailableModels
    Proxy->>Cloud: Forward metadata request
    Cloud-->>Proxy: Native Google models
    Proxy-->>Agy: Native models + injected companion models (gemini-api://<slug>)

    User->>Agy: Send prompt (e.g. DeepSeek V4.1 Flash)
    Agy->>Proxy: POST /v1beta/models/<slug>:streamGenerateContent
    Proxy->>Prov: Translate & forward request
    Prov-->>Proxy: SSE response + usageMetadata
    Proxy-->>Agy: Normalized Gemini SSE stream
    Proxy->>Proxy: Record metadata-only usage row in usage.db (zero prompt retention, C1)

    Desk--xProxy: Desktop App Cmd+Q (its watched PID exits)
    Note over Proxy: WatchRegistry prunes Desktop PID; PID P still alive -> STAY ALIVE

    User->>Agy: Exit agy / Ctrl+C on agy --hub (PID P exits)
    Note over Proxy: 500ms tick prunes PID P; registry empty & in_flight_requests == 0
    Proxy--xProxy: Clean shutdown (~1s)
```

> On **Windows**, `agyc.exe` / `agy-companion launch --cli` spawns `agy.exe` / `agy.cmd` as a child process (instead of Unix `exec`), registers the child PID with `GetProcessTimes` `start_token`, forwards stdio, and returns the child exit code.

---

## 5. Detailed Design by Subsystem

### 5.1 Non-Invasive `agyc` Launcher (`launch --cli` + `argv[0]` Dispatch)

- **`argv[0]` dispatch:** When invoked via basename `"agyc"` or `"agyc.exe"`, `main.rs` routes directly to the `launch --cli` path before Clap parses Companion-specific flags and before Tokio/TLS initialization, forwarding all arguments verbatim to `agy`.
- **Canonical command:** `agy-companion launch --cli -- <args...>` provides the exact same behavior for scripts, CI, and non-symlinked environments (`packages/npm/agy-companion/bin/agy-companion.js` also forwards `agyc` invocations to `launch --cli -- ...`).
- **Zero-overhead `classify_agy_args()`** (runs before Tokio/TLS initialization, ~2–4ms):
  - **`Skip`** (never starts proxy, passes through cleanly): `help`, `changelog`, `install`, `update`, `login`, `logout`, `plugin`, `plugins`, `mcp`, `conversations`, `agent`, `agents`, `usage`, `mic-serve`, `server status|stop`, `remote-control status|stop`, and `--help`/`-h`/`--version`/`-v` outside value-taking flags (handling `-p`, `--prompt`, `-i`, `--prompt-interactive`, `--resume`, and `--flag=val`).
  - **`WarmOnly`** (starts/reuses `:24141` with `--idle-shutdown-secs 1800`, does **not** register a short-lived PID): `models`, `server start`, `server restart`.
  - **`Watch`** (ensures `:24141`, registers caller/child PID with `WatchClientKind`, sets Hybrid Mode env, runs `agy`): bare `agy`, `--hub`, `-c`, `-r`, `-p`, `-i`, `acp`, `agentview`, `remote-control start`, `server [run]`.
- **Env injection:** Sets `CLOUD_CODE_URL=http://127.0.0.1:<port>`, `GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:<port>`, conditional `GEMINI_API_KEY=agy-companion-local` (never overwriting a real key), `AGY_COMPANION_PARENT_HYBRID_ACTIVE=1`, and collision-safe `JETSKI_MCP_ENV_RESTORE_*`.
- **Day-0 zero-provider stderr hint:** Before launching `agy` in `WarmOnly` or `Watch` when zero providers are configured/enabled in `Config` + `AuthStore`, print one non-blocking line to `stderr` (keeping `stdout` clean for `agyc -p`):
  ```text
  [agyc] No providers configured yet — run `agy-companion ui` to connect Codex, OpenRouter, OpenCode Go, Ollama, or AI Studio.
  ```
- **Install / Uninstall safety (`S6` / `S8`):**
  - Unix `install` creates `~/.local/bin/agyc -> <stable_bin>` alongside `~/.local/bin/agy-companion`, never overwriting existing regular files or foreign symlinks, and prints a `PATH` hint if `~/.local/bin` is missing from `$PATH` (zero RC edits).
  - Windows `install` creates an NTFS hardlink `<LOCALAPPDATA>\agy-companion\bin\agyc.exe -> <stable_bin>` via `std::fs::hard_link` (falling back to copy only on cross-volume `EXDEV`, zero UAC).
  - `uninstall` verifies ownership of `agyc` / `agyc.exe` **before** removing `<stable_bin>` and cleans up the `agyc` artifact.
- **Windows discovery & PID reuse guard:** Resolves `agy.exe` / `agy.cmd` via `PATHEXT` and uses `HPROCESS::OpenProcess(PROCESS::QUERY_LIMITED_INFORMATION, false, pid)` + `GetProcessTimes()` + `GetExitCodeProcess()` (zero `unsafe` via `winsafe`) for PID-reuse-safe `start_token`.
- **Escape hatch:** Stock `agy` is never modified or shadowed.

### 5.2 Single Shared `:24141` Proxy & Multi-PID `WatchRegistry` (`S2` / `S6` / `S7`)

- **Authenticated control plane:**
  - On listener bind, `serve` generates a 256-bit CSPRNG `RedactedControlToken` (`Debug` prints `"[REDACTED]"`) and writes it atomically into `0600` `proxy.pid` (read with `SymlinkPolicy::Reject`).
  - `crates/companion-proxy/src/routes/watch.rs` exposes 3 loopback-only endpoints requiring `X-Proxy-Control-Token` (`companion_core::constant_time_eq` → `401`), `Content-Type: application/json` (`415` on `POST`), `4 KiB` body cap, `nosniff`, and `no-store`:
    - `POST /_internal/watch-pid`: validates `2 <= pid <= i32::MAX && pid != self_pid`, snapshots OS `(pid, start_token)` via `ProcessLivenessChecker` (`410` dead/zombie, `409` `start_token` mismatch), returns `503` when shutting down or handoff-frozen, enforces `MAX_WATCHED_PIDS = 128` (`429` after pruning dead entries), inserts `(pid, start_token, kind)`, and sets `ever_watched = true`.
    - `GET /_internal/watch-pids`: prunes dead entries and returns the active list for `doctor` and handoff snapshots.
    - `POST /_internal/prepare-handoff`: atomically **freezes** `WatchRegistry` against new registrations (returning `503 handoff_in_progress` to subsequent `POST /_internal/watch-pid`) and returns the live snapshot for `--replace-stale`.
- **Idle-timeout hygiene:** `/_internal/*` requests do **not** reset `idle_duration()`. `WatchRegistry` tracks `in_flight_registrations` so shutdown never races an active registration.
- **Atomic `--replace-stale` & cold-start races:**
  - New proxy acquires `proxy.<port>.lock`, calls `POST /_internal/prepare-handoff` on old proxy (carrying over all live PIDs + `last_catalog_refresh_at_ms`), signals `SIGTERM`, binds `:24141`, and writes the new `proxy.pid`.
  - Callers (`agyc` / `hook-env` / `adopt` / `launch`) retry `proxy.pid` read + `POST /_internal/watch-pid` across a bounded `2000ms` window (`50ms`/`100ms` intervals) on `None`/`Connect`/`401`/`503` before failing open.
  - On cold-start bind races, losing callers always verify `proxy.pid.pid == child.id()` or explicitly call `POST /_internal/watch-pid` after `WaitHealthyOutcome::Ready`.
- **Desktop + CLI mutual registration:** Desktop (`hook-env` under `ANTIGRAVITY_RESOLVING_ENVIRONMENT=1`, `adopt.rs`, and `launch.rs`) registers `kind: "desktop"` alongside `agyc` (`"cli"` / `"cli_hub"` / `"cli_server"`), so whichever starts first keeps `:24141` alive for all active surfaces.

| Proxy Mode | `WatchRegistry` Seed | `ever_watched` | All Watched PIDs Exit | Idle Timeout (`1800s`) |
| --- | --- | --- | --- | --- |
| `standalone` (`serve`) | Empty | `false` (shutdown disabled) | **Stays alive** | Disabled |
| `bootstrap` (Desktop / `agyc` / `agyc --hub`) | Desktop and/or CLI PIDs | `true` | Drains `in_flight_requests == 0` → **exits (~1s)** | Safety fallback |
| `bootstrap` (`agyc models` / `server start`) | Empty | `false` (until client registers) | Exits only if `ever_watched == true` | **Exits at `1800s`** if `false` |
| `--replace-stale` handoff | Transferred `prepare-handoff` set + `--watch-pid` | `true` (if non-empty) | Exits only when **last** transferred client exits | Safety fallback |

### 5.3 Dual-Mode UI (`hub_sidecar` + Standalone `agy-companion ui`)

#### `HostSurface` (Internal Behavioral Selector — Zero UI Badges)

Computed once at `sidecar_ui` / `ui_cmd` startup:
- `StandaloneBrowser`: launched via `agy-companion ui` (no `ANTIGRAVITY_SIDECAR_WEB_PORT`).
- `HubSidecar`: sidecar mode AND (`AGY_HOST_SURFACE=hub`, normalized `ANTIGRAVITY_APP_DATA_DIR` `file_name() == "antigravity-cli"`, or `find_host_ancestor()` finds exact `"agy"`).
- `DesktopSidecar`: sidecar mode default.

#### Native `agy --hub` Sidecar Readiness (`hub_sidecar`)

1. **`AdoptParentWatcher` (`parent_watch.rs`, `process/`):** Replace `find_antigravity_ancestor_pid()` with `find_host_ancestor()` matching exact `"antigravity"` (`Desktop`) or `"agy"` (`Hub`), falling back to `initial_ppid`.
2. **Cross-platform LS catalog refresh:** Allow `force_refresh_ls_catalog_if_ready` on `HostPlatform::Macos || HostSurface::HubSidecar` (removing duplicate `Macos`-only gates in `save_opencode_go_handler` and `ui/src/`).
3. **Graceful subscription RPC degradation:** Treat `LsError::Unimplemented` in `AntigravitySubscriptionCache` as `Ok(None)` so `--hub` LS builds without consumer quota RPCs omit the card cleanly.
4. **Desktop-only gating:** Keep `ReopenManager` and `reopen_with_companion` strictly `DesktopSidecar`-only; adapt banner/empty copy via `HostSurface` (e.g., `"Restart agy --hub"`, `"Waiting for agy --hub to connect"`), with zero host/OS badges in the UI.

#### Standalone Web UI (`agy-companion ui`, `standalone_browser`)

- **CLI:** `agy-companion ui [--port <P>] [--config <PATH>] [--no-open] [--no-start-proxy] [--detach] [--idle-shutdown-secs <N>]` (`--detach` defaults to `1800s` idle timeout). Auto-starts `:24141` if offline unless `--no-start-proxy`.
- **Remote / SSH guidance (`--port <P> --no-open`):** When `--no-open` is passed or an SSH session (`SSH_CONNECTION` / `SSH_CLIENT` / `SSH_TTY`) is detected, skip launching a browser and print `ssh -L <PORT>:127.0.0.1:<PORT> <user>@<host>` forwarding instructions alongside the one-time `http://127.0.0.1:<PORT>/?code=<CODE>` URL.
- **Isolated `127.0.0.1:<port>` listener (`S5` / `S7`):** Sends `frame-ancestors 'none'` and `X-Frame-Options: DENY`. Injects `<meta name="agyc-auth-mode" content="browser">` so static `file://` and Vite dev previews keep `"Preview mode"`.
- **Upgrade & Banner Adaptation:**
  - `UpgradePoller` suppresses `triggerAutoReloadOnce` in `standalone_browser` and displays `"Updated to vX.Y.Z — restart 'agy-companion ui' to load the new UI"` (avoiding an infinite `"Reload panel"` loop).
  - Priority 4 renders a calm `.banner.info` (`"Local proxy is ready — start agyc or agyc --hub..."`) without lighting the Settings amber dot when `byomConfigured && li?.enabled`.
  - On `--detach` idle exit, displays `"UI server stopped — re-run 'agy-companion ui' to reconnect."`

```mermaid
sequenceDiagram
    actor User
    participant Browser as "Browser Tab"
    participant UiSrv as "agy-companion ui (127.0.0.1:0)"
    participant Proxy as "Shared Proxy (:24141)"

    User->>UiSrv: Run "agy-companion ui"
    UiSrv->>Proxy: Ensure :24141 healthy (unless --no-start-proxy)
    UiSrv-->>User: Open / print http://127.0.0.1:<P>/?code=<128-bit>
    Browser->>UiSrv: GET /?code=<128-bit>
    UiSrv-->>Browser: index.html (<meta name="agyc-auth-mode" content="browser">, frame-ancestors 'none')
    Browser->>Browser: Strip ?code= via history.replaceState
    Browser->>UiSrv: POST /_api/exchange { code } (Host, Origin, Sec-Fetch-Site: same-origin)
    UiSrv-->>Browser: 200 { sidecar_token (256-bit) } + Set-Cookie: agyc_ui=<256-bit>; HttpOnly; SameSite=Strict; Path=/_api/refresh_token
    Note over Browser,UiSrv: Multi-tab / Cmd+R fallback: POST /_api/refresh_token (same Sec-Fetch-Site/Origin/Host checks)
    Browser->>UiSrv: POST /_api/get_settings (X-Sidecar-Token in memory)
    UiSrv->>Proxy: GET /api/stats?scope=active
    Proxy-->>UiSrv: StatsSnapshot + active_conversation_id
    UiSrv-->>Browser: Settings, Usage & Monitor data
```

- **Cross-port CSRF defense:** Both `/_api/exchange` and `/_api/refresh_token` strictly require `Sec-Fetch-Site: same-origin` (blocking cross-port `127.0.0.1` `same-site` cookie leakage), exact `Origin: http://127.0.0.1:<bound_port>`, and exact `Host: 127.0.0.1:<bound_port>`.

#### Unscoped Monitor Parity (`:24141/api/stats` + `usage.db`)

- Add `active_conversation_id: Option<String>` to `StatsSnapshot`: updated on **every** recorded proxy call (`Some(cid)` sets it; `None` clears it so `agyc -p` is not masked by a stale session).
- Single-pass `GET /api/stats?scope=active` avoids double `/api/stats` polling from `sidecar_ui`.
- When `ls_collector` is absent (`standalone_browser` or unscoped `hub_sidecar`):
  - If `active_conversation_id` is `Some(cid)`, resolve `session_usage` from `usage.db` (`query_session_usage`) and label it `"Latest session"`.
  - If `session === null || session.totals.requests === 0` while `(stats?.usage.requests ?? 0) > 0`, `monitor.ts` (backed by `monitor_fallback.ts`) renders `buildLiveCard` + `buildProxySessionFallbackCard(stats)` (`"Live proxy session"`) instead of `"No calls yet"`.

### 5.4 CLI Data Parity (`~/.gemini/antigravity-cli/`), `doctor`, `models`, & `uninstall --purge`

- **Multi-source `default_agy_summaries_dbs()`** (ordered, deduplicated, `C5` non-symlink validated):
  1. `$ANTIGRAVITY_APP_DATA_DIR/conversation_summaries.db` (absolute + non-symlink)
  2. `~/.gemini/antigravity-cli/conversation_summaries.db` (`inspect_gemini_subpath_chain`)
  3. `~/.gemini/antigravity/conversation_summaries.db`
- **Read-time attribution (`C1` strict `(conversation_id, project_id)` only):** `query_usage_summary_with_projects_and_summaries` (gated on `schema_version >= 2`) resolves missing `agy:<project_id>` via both `root_conversation_id` and `conversation_id`, backed by a `60s`-TTL cache in `CompanionUiServer` + async proxy-side backfill so 10s Usage polls never contend on external WAL DBs.
- **`doctor` (non-critical `critical: false` checks):** `env_cloud_code_url`, `cli_agy_binary` (warns on WSL `/mnt/c/.../agy.exe`), `cli_data_dir` (`C5`-safe), `agyc_launcher` (`~/.local/bin/agyc` or `<data_dir>\bin\agyc.exe`), `proxy_watch_clients` (`GET /_internal/watch-pids`), and `hybrid_mode_readiness`.
- **`models`:** Unchanged JSON schema; human output adds a top note pointing to `agyc` / `agyc --hub` Hybrid Mode.
- **`uninstall --purge`:** Also removes `~/.gemini/antigravity-cli/sidecar_data/agy-companion` (`inspect_gemini_subpath_chain` safe).

---

## 6. Charter (`C1`–`C5`) & Security Invariants (`S1`–`S9`) Compliance

| Rule | How This Proposal Complies |
| --- | --- |
| **`C1` / `S9`** Zero content retention | `active_conversation_id`, `WatchRegistry`, and `conversation_summaries.db` reads handle opaque IDs, PIDs, `start_token`, and numeric counters only — zero prompts, responses, or titles. |
| **`C2` / `S1`** Loopback-only | Both `:24141` and `agy-companion ui` (`127.0.0.1:0` / `127.0.0.1:<port>`) bind strictly to loopback. |
| **`C3` / `S2`** Secret isolation & `0600` | 256-bit `RedactedControlToken` lives solely in `0600` atomic `proxy.pid` (redacted in `Debug`/logs); `X-Sidecar-Token` stays in JS memory only; refresh cookie is `HttpOnly; SameSite=Strict`. |
| **`C4`** No unsolicited host-config mutation | Option B (`agyc`) touches **zero** `.bashrc` / `.zshrc` / PowerShell profiles / `settings.json` / `~/.gemini/config/config.json` files. Stock `agy` stays untouched. |
| **`C5` / `S6`** Fail-closed I/O | `proxy.pid`, `agyc` symlink / `agyc.exe` hardlink, `$ANTIGRAVITY_APP_DATA_DIR`, and `antigravity-cli/` paths validate via `fs_safe` / `inspect_gemini_subpath_chain` (allowing `~/.gemini` root symlink only). |
| **`S5` / `S7`** UI CSP & minimal HTTP | `agy-companion ui` preserves strict zero-`innerHTML` CSP, adds `frame-ancestors 'none'` + `X-Frame-Options: DENY` + `Sec-Fetch-Site: same-origin` / exact `Origin` & `Host`; `/_internal/*` allows `GET`/`POST` only with `4 KiB` body cap. |
| **`S8`** Safe launcher & child spawn | `agyc` scrubs sidecar/secret env before spawning proxy daemons and preserves real `GEMINI_API_KEY` / `GOOGLE_API_KEY`. |

---

## 7. Incremental 6-PR Stacked Implementation Plan (`PR 1 -> PR 2 -> PR 3a -> PR 3b -> PR 4 -> PR 5`)

| PR | Branch & Version | Scope | Core Crates / Files | Depends On |
| --- | --- | --- | --- | --- |
| **PR 1** | `feat/watch-registry-control-plane` (`1.1.1-dev.1`) | Multi-PID `WatchRegistry`, `0600` `proxy.pid` `RedactedControlToken`, `/_internal/{watch-pid,watch-pids,prepare-handoff}`, `probe_client` methods, Windows `GetProcessTimes` `start_token`, Desktop + CLI handoff, `daemon/` & `process/` splits | `companion-core` (`token.rs`), `companion-proxy` (`watch.rs`, `routes/watch.rs`, `middleware.rs`), `companion-providers` (`probe_client.rs`), `companion-cli` (`daemon/`, `process/`, `serve/{mod,adopt}.rs`, `hook_env.rs`, `launch.rs`, `install/proxy.rs`) | `origin/main` (`1.1.1-dev.0`) |
| **PR 2** | `feat/agyc-cli-launcher` (`1.1.1-dev.2`) | Non-invasive `agyc` launcher (`launch --cli` + `argv[0]` dispatch + `classify_agy_args()` + Unix `execve` / Windows `PATHEXT` child spawn + Day-0 zero-provider stderr hint), `~/.local/bin/agyc` Unix symlink + `<data_dir>\bin\agyc.exe` Windows NTFS hardlink in `install`/`uninstall`, npm shim forwarding | `companion-cli` (`main.rs`, `cli.rs`, `launch.rs`, `hook_env.rs`, `install/{mod,bundle,windows,uninstall}.rs`), `packages/npm/agy-companion/bin/agy-companion.js` | PR 1 |
| **PR 3a** | `feat/hub-sidecar-surface` (`1.1.1-dev.3`) | Native `agy --hub` Sidecar (`HostSurface`, `find_host_ancestor()`, cross-platform LS refresh, `Unimplemented` subscription omission, `DesktopSidecar`-only `ReopenManager`, surface-aware UI copy, zero host badges) | `companion-cli` (`process/`, `serve/{parent_watch,adopt}.rs`, `sidecar_ui/{mod,surface,caches}.rs`, `reopen/mod.rs`, `install/format.rs`), `companion-ui` (`types.rs`, `server.rs`), `ui/src/{types,decoders,dom,banners,monitor,state,advanced_settings,provider_card,transport}.ts` | PR 2 |
| **PR 3b** | `feat/standalone-ui` (`1.1.1-dev.4`) | Standalone Web UI (`agy-companion ui [--port <P>] [--no-open] [--no-start-proxy] [--detach] [--idle-shutdown-secs <N>]`, `ssh -L` guidance, `?code=` → `/_api/exchange` → `HttpOnly; SameSite=Strict` cookie + `Sec-Fetch-Site: same-origin` / exact `Origin` & `Host`, `UpgradePoller` standalone mode, calm Priority 4 banner, unscoped Monitor `scope=active` + `monitor_fallback.ts`) | `companion-core` (`protocol.rs`), `companion-proxy` (`stats/mod.rs`, `routes/internal.rs`), `companion-cli` (`cli.rs`, `main.rs`, `ui_cmd.rs`, `sidecar_ui/{mod,auth}.rs`), `ui/src/{transport,app,monitor,monitor_fallback,upgrade_poller,update_header,banners}.ts` | PR 3a |
| **PR 4** | `feat/cli-conv-db` (`1.1.1-dev.5`) | CLI Data Parity: `C1`-compliant `(conversation_id, project_id)` attribution via `default_agy_summaries_dbs()`, `backfill_agy_projects_from_summaries_dbs`, cached `root_conversation_id` + `conversation_id` attribution (`schema_version >= 2`) | `companion-core` (`usage/{agy_projects.rs, query/mod.rs, sqlite/maintenance.rs}`), `companion-proxy` (`session.rs`), `companion-cli` (`ls_collector/mod.rs`, `sidecar_ui/mod.rs`, `ui_cmd.rs`), `companion-ui` (`server.rs`, `types.rs`) | PR 3b |
| **PR 5** | `feat/cli-hub-polish-docs` (`1.1.1-dev.6`) | `doctor` (6 checks + WSL warning), `models` Hybrid Mode note, `uninstall --purge` `antigravity-cli/sidecar_data`, `SKILL.md`, & docs graduation | `companion-cli` (`doctor/*`, `models.rs`, `install/uninstall.rs`), `plugin/skills/companion/SKILL.md`, `docs/` | PR 4 |

Each PR will follow strict Red → Green → Refactor TDD in its single owning layer and pass `./scripts/agent_check.sh`.
