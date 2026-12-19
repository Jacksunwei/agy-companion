---
status: canonical
last_verified: 2026-12-19
---

# Agent Providers & Sub-Agent Slash Commands (`/codex`, `/claude`, `/grok-build`)

> **Status:** Canonical
> **Scope:** Peer **Agent providers** settings (**Codex CLI**, **Claude Code**, **Grok Build**), Antigravity slash-command skills, companion-hosted `agy-companion mcp` stdio server, session continuity, Windows/Unix packaging & purge, and Monitor-tab extension seams.

---

## 1. Architecture Overview

`agy-companion` separates **Model providers** (single-hop Gemini API proxy adapters in `companion-proxy`) from **Agent providers** (external coding-agent harnesses with their own native auth, tool loops, sandboxes, and compaction). Users keep **Google Antigravity** (App or `agy` CLI) as their primary driver session and delegate focused tasks via `/codex`, `/claude`, or `/grok-build`.

```text
Antigravity Main Session (App / CLI)
  │  User invokes: /codex <task>  |  /claude <task>  |  /grok-build <task>
  ▼
Plugin Skill (`plugin/skills/{codex,claude,grok-build}/SKILL.md`)
  │  Instructs driver to call eager MCP tool `mcp_agy-companion_agent_delegate`
  ▼
MCP Server (`agy-companion mcp` over stdio via `plugin/mcp_config.json`)
  │  1. Reloads config.json + auth/grok-build.json fresh on every call
  │  2. Validates provider enabled, cwd (canonical real dir, not plugins dir)
  │  3. Acquires per-session flight lock + reads/writes `agent-sessions.json`
  │  4. Streams MCP `notifications/progress` (ephemeral, never persisted)
  ├──► Codex CLI     ──► `codex exec --json` / `codex exec resume --json` (stdin `-`)
  ├──► Claude Code   ──► `claude -p --output-format stream-json --verbose ...` (stdin)
  └──► Grok Build    ──► Node >= 22.13 runner invoking `@cursor/sdk` (`local: { cwd }`)
```

---

## 2. Charter & Security Alignment (`C1`–`C5`, `S1`–`S9`)

| Rule | Enforced Boundary |
| :--- | :--- |
| **`C1` / `S9` (Zero Content Retention)** | Sub-agent prompts, delegated tasks, assistant replies, tool transcripts, and `notifications/progress` snippets are **never** written to `config.json`, `usage.db`, `agent-sessions.json`, `proxy.log`, `AgentProvidersStatus`, `DoctorReport`, or `tracing` logs. `<runtime_data_dir>/agent-sessions.json` (`0600`) stores only opaque bindings: `(agent, session_key) -> { external_session_id, cwd, updated_at_ms, last_model, last_mode }`. External harnesses manage their own transcripts (`~/.codex/sessions/`, `~/.claude/projects/`, and `@cursor/sdk`'s default state root). |
| **`C2` / `S1` (Loopback-Only)** | `agy-companion mcp` communicates exclusively over **stdio** (zero new network listener). Settings probe/test/login/setup routes (`/_api/test_agent_provider`, `/_api/login_agent_provider`, `/_api/setup_grok_build_runtime`) live on the existing loopback `SidecarUiServer` gated by `X-Sidecar-Token` and `application/json`. |
| **`C3` / `S2` (Secret Isolation)** | Grok Build `grok_...` keys reside in `0700`/`0600` `auth/grok-build.json` (`xai-...` keys are rejected with guidance to `grok.com/dashboard/api-keys`). Codex CLI and Claude Code reuse their own native CLI auth read-only. Spawned child processes inherit scrubbed proxy/internal envs (`CLOUD_CODE_URL`, `GOOGLE_GEMINI_BASE_URL`, placeholder `GEMINI_API_KEY`, `AGY_COMPANION_*`, `ANTIGRAVITY_*`). |
| **`C4` (No Host-Config Mutation)** | Never edits `~/.gemini/config/config.json`, `~/.codex/*`, `~/.claude/*`, or `~/.gemini/config/skills/`. All plugin assets live strictly inside `agy-companion`'s own plugin directory. |
| **`C5` / `S5` / `S6` / `S8` (Fail-Closed)** | Zero `unsafe` across all Rust crates; `fs_safe` symlink/FIFO/`..` validation on `cwd`, `auth/grok-build.json`, `agent-sessions.json`, and `agent-runtimes/`; bounded `4 MiB` JSONL line and `64 KiB` stderr buffers; zero-`unsafe` process-group (`killpg` via `/bin/kill`) / `taskkill /T /F` cancellation cleanup and Windows `CREATE_NO_WINDOW`. |

---

## 3. User Journey & Session Continuity

1. **Discovery & Configuration (Settings → `Agent providers`):**
   - Renders three peer `.prov-card` entries (`Codex CLI`, `Claude Code`, `Grok Build`) below `Model providers` and above `Advanced`.
   - Zero-config status probes detect local binaries (`codex`, `claude`, `node >= 22.13` + `@cursor/sdk`) and existing local auth without mutating external CLI configs.
   - Each card exposes an enable switch, default mode (`plan` / `agent`), optional default model/effort, and **Test**; CLI cards (`Codex CLI`, `Claude Code`) also show a one-click **Sign in** button when installed but unauthenticated (`POST /_api/login_agent_provider` runs `codex login` / `claude auth login` with scrubbed proxy env and re-probes on exit, rejecting concurrent sign-in with `409 Conflict`). **Grok Build** provides a write-only `grok_...` API key form (`createApiKeySection`) and one-click **Install runtime** (`npm install --no-audit --no-fund @cursor/sdk` into `<runtime_data_dir>/agent-runtimes/grok-build`).
2. **Slash Command Delegation (`/codex`, `/claude`, `/grok-build`):**
   - Every skill lives statically under `plugin/skills/<name>/SKILL.md` (`< 16 KiB`) and invokes `mcp_agy-companion_agent_delegate` (server `"agent"` + tool `"delegate"`, 32 chars `<= 64`-char Antigravity plugin limit).
   - If the requested provider is disabled in Companion Settings, `delegate` fails closed with an actionable pointer to **Settings → Agent providers**.
3. **Conversation & Workspace Session Continuity:**
   - When `conversation_id` is passed (instructed in all 3 `SKILL.md` files from `<user_information>`), `session_key` is `conv-<sha256_prefix_12>` derived from `conversation_id + "\0" + canonical_cwd` (or `conv-<hash>-<session_id>` when combined with an explicit `session_id`). If no `conversation_id` is provided, it falls back to `workspace-<sha256_prefix_12>` derived from canonical `cwd`.
   - Bindings are stored in `0600` `<runtime_data_dir>/agent-sessions.json` under advisory `.agent-sessions.lock`. Concurrent calls sharing the same `(agent, session_key)` fail closed with an explicit reason stating whether the collision is on the current conversation or the shared workspace session, so Antigravity can relay the exact cause back to the user.
   - Follow-up invocations automatically resume (`codex exec resume`, `claude -p --resume`, `Agent.resume`). Pass `new_session: true` to start fresh or an explicit `session_id` for isolated parallel threads.

---

## 4. Harness & Protocol Contracts

### 4.1 CLI & Runtime Harness Matrix

| Harness | Discovery & Auth Probe | `plan` Mode (Read-Only) | `agent` Mode (Edits / Commands) | Prompt & Secret Passing |
| :--- | :--- | :--- | :--- | :--- |
| **Codex CLI** (`codex`) | `codex --version` + `codex login status` + read-only JWT claim hints from `~/.codex/auth.json` | `codex exec --json -C <cwd> -s read-only -c approval_policy="never" [--skip-git-repo-check] -` | `codex exec --json -C <cwd> --approve-for-me [--skip-git-repo-check] -` (`--approve-for-me` implies `workspace-write` and cannot be combined with `-s workspace-write`; `resume`: `-c sandbox_mode="workspace-write" -c approval_policy="on-request"`) | Prompt written to piped stdin (`-`) and closed; never argv. |
| **Claude Code** (`claude`) | `claude --version` + `claude auth status --json` | `claude -p --output-format stream-json --verbose --permission-prompts none --permission-mode plan [--resume <id>]` | `claude -p --output-format stream-json --verbose --permission-prompts none --permission-mode auto [--resume <id>]` (never `bypassPermissions`) | Prompt written to piped stdin and closed; `current_dir(cwd)`. |
| **Grok Build** (`grok-build`) | `node --version` (`>= 22.13`), `@cursor/sdk` (`AGY_COMPANION_GROK_SDK_DIR`, `<data_dir>/agent-runtimes/grok-build`, or `~/.local/share/grok-build-agent`), `Cursor.me({ apiKey })` | Embedded `runner.mjs` (`Agent.create` / `Agent.resume` with `mode: "plan"`, `local: { cwd }`) | Embedded `runner.mjs` (`mode: "agent"`, `local: { cwd }`) | Single JSON header (`apiKey`, `prompt`, `cwd`) written to piped stdin and closed; zero argv/env secrets. |

### 4.2 `agy-companion mcp` Stdio Server

- **CLI entrypoint:** `agy-companion mcp [--config <PATH>]` (`tracing` logs strictly to `stderr`; `stdout` emits newline-delimited JSON-RPC 2.0 only).
- **Tools:**
  - `delegate` (eager): `agent`, `prompt`, `cwd`, optional `conversation_id`, `mode`, `model`, `reasoning_effort`, `session_id`, `new_session`.
  - `agents_status` (lazy, read-only): returns enabled flags, defaults, and `AgentHarnessRuntimeStatus` per provider (zero secrets).
- **Timeout & cancellation:** Default `timeoutSeconds: 1800` (`plugin/mcp_config.json`). `notifications/cancelled` or MCP stdin EOF cancels active runs and tears down child process trees cleanly.

### 4.3 Plugin Bundle, Windows Patching, `doctor` & `uninstall`

- **Plugin files (`10` embedded entries):** `plugin/mcp_config.json` invokes `bash ["scripts/run-companion.sh", "mcp"]` on Unix and is patched in `install/windows.rs` + `install/windows_plugin.rs` to `"<stable_bin.exe>" ["mcp"]` on Windows (mirroring `sidecars/proxy/sidecar.json`).
- **Diagnostics (`agy-companion doctor`):** Validates `auth/grok-build.json` (`0600`, non-symlink, schema, `xai-` rejection) in `auth_permissions` / `auth_grok_build`, and reports non-critical `agent_providers` CLI/runtime readiness.
- **Purge (`agy-companion uninstall --purge`):** Safely removes `agent-sessions.json`, `.agent-sessions.lock`, and `agent-runtimes/` across both `runtime_data_dir` and `data_dir` while honoring `--dry-run` and `SafeDir` checks.

---

## 5. Deferred Monitor-Tab Extension Seam

Monitor-tab sub-agent usage cards and `usage.db` schema migrations are intentionally deferred. To avoid future runner or MCP refactors, every harness runner returns:

```rust
pub struct AgentRunOutcome {
    pub text: String,
    pub external_session_id: String,
    pub model: Option<String>,
    pub duration_ms: u64,
    pub usage: Option<AgentUsageMetrics>,
}
```

`AgentUsageMetrics` holds strictly numeric fields (`input_tokens`, `cached_tokens`, `cache_write_tokens`, `output_tokens`, `reasoning_tokens`, `cost_usd`) with zero prompt or response text, ready for future `source = "subagent"` ingestion in [Usage Accounting](usage-accounting.md).
