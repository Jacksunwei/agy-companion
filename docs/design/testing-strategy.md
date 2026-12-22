---
status: canonical
last_verified: 2026-12-22
---

# Antigravity Companion — Testing Strategy & CUJ Verification Guide

> **Status:** Canonical evergreen testing contract for `agy-companion`.  
> **Companion Skill:** [`.agents/skills/cuj-testing/SKILL.md`](../../.agents/skills/cuj-testing/SKILL.md) (authoritative runbook for the One-Home Rule, 6-point hermeticity contract, anti-slop patterns, UI `node --test` rules, and inner-loop commands).

---

## 1. Core Philosophy — The CUJ-First Testing Trophy

Tests guarantee **critical user journeys (CUJs)**, **public boundary contracts**, and **security invariants (`S1–S8`)** — never padding counts or mirroring private internals.

```text
               /\
              /  \      Layer 4: Lean Opaque-Box Binary E2E (e2e/)
             /CUJs\     Multi-process lifecycles + shell/npm/Python shims
            /------\    Zero repo-source/doc greps, zero agent_check recursion
           /        \
          /  UI State \ Layer 3: UI Behavioral & Contract Tests (ui/tests/, node --test)
         /  & Contracts\ Pure protocol/state/format logic + Rust<->TS golden JSON
        /----------------\
       /   Rust Domain &  \ Layer 2: Rust Unit & Boundary Integration (cargo test)
      /  Interface Surface \ S1-S4/S6-S7 primitives, proxy HTTP, CloudCode, Sidecar API, CLI
     /----------------------\
    /  scripts/agent_check.sh\ Layer 1: Static Hygiene, Secrets, Versions, SVG & S5 Gate
   /__________________________\ (Single source of truth for static checks; never run by tests)
```

### The 5 Iron Rules

1. **Single-Owner (One Home per Invariant):** Every invariant belongs in **one** authoritative layer; never re-test static manifests, `S5` scans, or `fs_safe` matrices downstream.
2. **Opaque-Box E2E Means Opaque-Box:** `e2e/` interacts only with the compiled `agy-companion` binary, HTTP wires, isolated XDG/`$HOME` state, mock upstreams, and shell/packaging shims — never reading `crates/`, `ui/src/`, `.agents/`, `README.md`, `AGENTS.md`, or `docs/`.
3. **Boundary-Heavy, Internal-Light:** Test public interfaces (HTTP routes, `/_api/*`, CLI subcommands/JSON, on-disk schemas, UI state) thoroughly; limit internal unit tests to non-trivial pure logic and security primitives.
4. **Table-Driven Over Copy-Paste:** Parameterize negative/boundary matrices into compact table-driven loops.
5. **Zero Hardcoded Test Counts in Docs:** Describe *what* each gate verifies and *how* to run it — never brittle test counts or bundle byte counts.

---

## 2. Single-Owner Layer Matrix

| Concern / Invariant | Authoritative Owning Layer | Target Runtime | Never Duplicate Here |
| --- | --- | --- | --- |
| Governance (no `GEMINI.md`, `.agents/` frontmatter, relative Markdown links), hygiene, `AIza...` secret scan, zero AI attribution | **Layer 1:** `scripts/check.py --profile repo` (`scripts/agent_check.sh`) | `< 1s` | `e2e/`, Rust tests |
| Shell syntax (`bash -n`), `-x` bits, `dev-install.sh`, 4-way version sync + PR bump, npm/Python syntax & script unit tests | **Layer 1:** `scripts/check.py --profile repo` (`scripts/agent_check.sh`) | `< 2s` | `e2e/` static readers |
| `ui/src/` & `ui/dist/index.html` S5 XSS/CSP scan + `< 512,000` B cap + **5 static hermeticity & S3/S4 guards** | **Layer 1:** `scripts/check.py --profile repo` (`scripts/agent_check.sh`) | `< 1s` | `companion-ui`, `e2e/` |
| Plugin manifests, Expat SVG logo allowlist (`scripts/check_plugin_logo.py`), `agy plugin validate --strict ./plugin` | **Layer 1:** `scripts/check.py` (`repo` + `os`) | `< 1s` | Multi-fork `e2e/` loops |
| Pure domain & security primitives (`fs_safe`, `auth`, `redaction`, `validation`, `models`, XDG/Windows paths, SQLite `usage.db`/`{codex,ollama}-quota.db`, `update_policy`, `integration`) | **Layer 2:** `cargo test -p companion-core` (`--lib`) | `< 1.5s` | `e2e/` loops, consumer crates |
| Upstream adapters (`GeminiAdapter<AiStudioDialect>` / `GeminiProvider`, `CodexProvider`, `OllamaProvider`, `OpenCodeGoProvider`, `LsClient`, `LoopbackProxyClient`) | **Layer 2:** `cargo test -p companion-providers` (`--lib`) | `< 1.5s` | `doctor/` copies, `e2e/` |
| Proxy HTTP wire (`S1`/`S3`/`S4`/`S7`), SSE tee, CloudCode `agyc:*` `thoughtSignature` sanitizer, CloudCode `auto`/LRU/`M334..=M399`/icons, `rss.rs`, hot-reload, idle shutdown, `POST /_bridge/v1/mcp` (`provider_status`, `find_models`), per-provider `in_flight` & `429` cooldowns | **Layer 2:** `cargo test -p companion-proxy` (`--lib`) | `< 1.5s` | `e2e/` header duplication |
| Sidecar UI API contracts (`/_api/*`, `deny_unknown_fields`, concurrency locks, Rust↔TS golden JSON fixtures) | **Layer 2:** `cargo test -p companion-ui` (`--lib`) | `< 1.5s` | `e2e/` redaction matrices |
| CLI subcommands (`install`/`uninstall`, `integration`, `hook-env`, `serve`, `mcp`, `launch`, `doctor`, `models`), `sidecar_ui` (`/_ro/v1/ls-snapshot`), `mcp/` forwarder & RO SQLite fallback, `update_manager`, symlink wiring, Windows parity | **Layer 2:** `cargo test -p companion-cli` (`--lib` & `cli_integration`) + Windows CI | `< 1.5s` lib / `< 2.5s` int | `e2e/` `.rs` greps |
| UI wire parsing, banners, Day-0/N landing, `enabled_models`, `snapshotEpoch`, backoff, Monitor/Usage/Settings, quota threshold colors, footer, WCAG contrast | **Layer 3:** `npm --prefix ui test` (`ui/tests/*.test.ts`) | `< 1.0s` | `e2e/` regexes on `ui/src/` |
| Multi-process CUJ lifecycles (CUJ 0–6, Codex, Ollama, LS telemetry, MCP bridge + fallback, upgrade), binary `S1–S7` canaries, `env.sh`, shims, Chrome CDP smoke (`--suite ui-smoke`) | **Layer 4:** `e2e/` (`--suite all\|cuj\|boundary\|shims\|ui-smoke`) | `< 12.0s` (`--workers 4`) | Static lints, pure-fn fuzzing |
| Opt-in pre-release live upstream wire verification (5 providers, 7 adapters, `P0–P5a`, Rings 1–3a `CreateConversation` smoke, `C1`/`C4` audit) | **Opt-In Release Gate:** `python3 -B e2e/live_gate.py` | `15s – 140s` *(maintainer-decided)* | Offline CI (`agent_check.sh`, `run_e2e.py`) |

### Non-Negotiable Security Red Lines (`S1–S8`)

- **Symlink-Ancestor Wiring Rule (`S2`/`S6`):** Exhaustive symlink/FIFO/TOCTOU tests live **once** in `companion-core::fs_safe`. Every file-writing or deleting entry point must delegate to `fs_safe` and retain a compact behavioral wiring test asserting **post-conditions** (victim sentinel untouched, fail-closed error/status):

| Entry Point | Wiring Risk Caught | Minimum Behavioral Test |
| --- | --- | --- |
| `install` (`companion-cli`) | Staging through symlinked plugins root, `bin`, or data dir | 1 table-driven test → refuses traversal, victim untouched |
| `uninstall` & `--purge` (`companion-cli`) | `remove_dir_all` following symlinked plugins root, dev-symlink, or config/data dir | 1 table-driven test (`--dry-run` + real) → victim preserved |
| `integration` (`companion-core`) | Mutating symlinked RC without `--follow-rc-symlink`, or symlinked `.local`/`.local/share` | 1 table-driven test → `manual_required`, target untouched |
| `serve` (`daemon`, `config`, `auth`, `hot_reload`) | Symlinked `config.json`, `auth/{gemini,codex,ollama,openrouter,opencode-go}.json`, `proxy.pid`, `proxy.log`, or hot-reload swap | 1 combined test → refused; hot-reload retains prior state |
| `usage.db` & quota DBs (`companion-core`) | Symlink/FIFO `usage_dir`, DBs, or `-wal`/`-shm`/`-journal` | Compact SQLite guard tests (`0600` + fail-closed) |
| `sidecar_ui` (`ui_resource`, `tools`) | Blocking on FIFO `AGY_COMPANION_UI_HTML`, or following RC symlink | 2 tests (FIFO rejection; `follow_rc_symlink = false`) |
| `doctor` (`companion-cli`) | Reporting symlinked `config.json` as healthy | 1 test verifying fail-closed error status |

- **SVG Logo Red Line (`S5`/`S8`):** `plugin/assets/logo.svg` allows static SVG geometry/gradients/filters only (`0 <use>`, `0 href`/`xlink:href`, `0 style`, `0 transform`), enforced in `[repo 7/7]` via Expat allowlist (`scripts/check_plugin_logo.py`) and verified by `scripts/test_check_plugin_logo.py`.

---

## 3. Canonical CUJ 0–6 & Public Boundary Interfaces

### A. Product CUJs

| CUJ | User Goal | Primary Boundary Path | Must Verify at Boundary |
| --- | --- | --- | --- |
| **CUJ 0 — Install, Upgrade & Uninstall** | One-command install, safe upgrade, clean uninstall | `install` / `uninstall [--purge]` → `plugin/` + `bin/` + `env.sh` + RC + `update-state.json` / `upgrade.lock` | `24141..=24150` port probe, version-skew handoff, dev-symlink guard, plugin removed before proxy stop, preserve vs `--purge`, `~/.gemini/config/config.json` untouched |
| **CUJ 1 — Day-0 & Dock Auto-Start** | Launch from Dock, configure provider, load models | `env.sh` → `hook-env --ensure-running` → `serve --adopt-running` → `get_settings`/`save_settings` → `/v1internal:fetchAvailableModels` | Day-0 untouched native catalog, placeholder key quarantined, `None → Some(true)` auto-enable, `0600` credential save + hot-reload, `JETSKI_MCP_ENV_RESTORE_*`, `hook-env` exit `0` |
| **CUJ 2 — Models & Multi-Provider** | Toggle Gemini/Codex/Ollama models with caching & thinking | `save_settings` → `/v1internal:fetchAvailableModels` + `/v1beta/models*` + `models --json` | `enabled_models` filter (`[]` pause), `M334..=M399` slots + `iconDetails`, S4 canonical Gemini dialect, Codex/Ollama 1-hop translation, proactive `agyc:aistudio:v1:` thought isolation, `400` hint |
| **CUJ 3 — Live Session Monitor & Health** | Track cache hits, prompt size, main vs whole-tree cost, RAM | SSE tee + `ls_collector` → `/api/stats`, `/health` → `get_settings` → **Monitor** & footer | Streaming/unary `usageMetadata` → `SessionUsage`, `proxy_rss_bytes`, `/health` skew, Day-N Monitor landing, backoff + `snapshotEpoch` + write lockout, `doctor --json` |
| **CUJ 4 — Multi-Day Usage & Costs** | Inspect spend/tokens over `Today` / `7d` / `30d` | `SqliteUsageSink` (`usage.db` `v4`) + `agy_projects.rs` → `get_usage` → **Usage** | Durable WAL writes, zero prompt/response text stored, local-time day/hour/model/provider/project rollups, `$` vs `Tokens`, symlink/FIFO rejection |
| **CUJ 5 — Multi-Backend & Quotas** | Configure AI Studio, Codex, and Ollama Cloud with live quotas | `auth/{gemini,codex,ollama,openrouter,opencode-go}.json` + `ProviderAdapter` + `{codex,ollama}-quota.db` → `.provider-stack` | Config round-trip & `deny_unknown_fields`, auth/error contract, SSRF URL checks (`https://` remote, loopback `http://`, no redirects), quota threshold colors |
| **CUJ 6 — Opt-Out, Recovery & Updates** | Toggle proxy hook, handle symlinked dotfiles, plan override, update | `set_launcher_integration` / `integration` / `save_settings` / `check_update` / `start_upgrade` | `Some(false)` opt-out persisted, symlinked RC `manual_required` untouched, CloudCode `auto`/`personal`/`org` + metadata-only fallback, banner priority, upgrade convergence |

### B. The 6 Public Boundary Interfaces

| # | Interface | Contract Surface | Authoritative Layer + E2E Canary |
| --- | --- | --- | --- |
| 1 | **Proxy HTTP Wire** | `/health`, `/api/stats`, `/_bridge/v1/mcp`, `/v1beta/models*`, `/v1internal:fetchAvailableModels`, `/v1internal:*` (`S1`/`S3`/`S4`/`S7`) | `companion-proxy` tests + 1-per-invariant E2E canaries |
| 2 | **Sidecar Web UI API** | `GET /` (`AGY_COMPANION_UI_HTML`), `GET /_ro/v1/ls-snapshot` (`ro_token`), `X-Sidecar-Token` `POST /_api/{get_settings,get_usage,save_settings,test_connection,set_launcher_integration,start_codex_login,cancel_codex_login,complete_codex_login,disconnect_codex,get_opencode_go,save_opencode_go,test_opencode_go,get_update_status,check_update,start_upgrade}` | `companion-ui` + `sidecar_ui` tests + token/CSP/method E2E |
| 3 | **CLI Subcommands** | `install`, `uninstall`, `integration`, `hook-env`, `serve`, `mcp`, `launch`, `doctor`, `models`, `--version` | `companion-cli` integration + daemon/MCP/install/upgrade E2E |
| 4 | **Persistence & Host** | `config.json`, `0700`/`0600` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json`, `usage.db` (`v4`), `{codex,ollama,openrouter}-quota.db`, `update-state.json`, `upgrade.lock`, `bridge-ro.json`, `sidecar-ro-<pid>.json`, `mcp-<pid>.pid`, `env.sh`, RC markers, `proxy.pid`, `integration.lock` | `companion-core` tests + real `sh`/`zsh` `env.sh` E2E |
| 5 | **Embedded UI** | S5 CSP/XSS/bundle gate + `ui/tests/*.test.ts` (`ui/tests/fixtures/*.json` Rust↔TS parity) + CDP smoke | `agent_check.sh` `[repo 6/7]` + `npm --prefix ui test` + `--suite ui-smoke` |
| 6 | **Plugin & Packaging** | `plugin/*`, `plugin/scripts/run-companion.sh`, `scripts/dev-install.sh`, `packages/{npm,python}/*` | `agent_check.sh` + runtime shim E2E |

---

## 4. Hermeticity, Static Guards & Latency SLOs

Every test layer MUST be 100% hermetic — never touching real `$HOME`, `~/.config/agy-companion`, `~/.local/share/agy-companion`, `~/.gemini/`, shell RC files, or port `24141`. See [`.agents/skills/cuj-testing/SKILL.md`](../../.agents/skills/cuj-testing/SKILL.md) for the **6-point hermeticity contract** and **Hostile Developer Shell** verification (`GEMINI_API_KEY=hostile-test-key GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:1 HTTPS_PROXY=http://127.0.0.1:1 ... cargo test --workspace`).

### Automated Static Guards (`scripts/check.py --profile repo`, `< 0.1s`)

**5 static guards** in `scripts/check.py` (`_run_static_hermeticity_guards`, run by `./scripts/agent_check.sh` and CI `repo-checks`) block regressions automatically:

| # | Automated Guard | Enforced Rule |
| --- | --- | --- |
| 1 | No direct `24141` bind or port literal in tests | Ban `bind(...24141)`, `port = 24141`, `:24141` in `crates/` tests (`_extract_cfg_test_spans`) and `e2e/`. |
| 2 | No `e2e/` white-box repo reads or gate recursion | Ban reading `crates/`, `ui/src/`, `.agents/`, `README.md`, `AGENTS.md`, `docs/`, or calling `agent_check.sh`/`scripts/check.py` in `e2e/`. |
| 3 | No `run_cli(` without non-`None` `env=` in `e2e/test_*.py` | AST check requiring explicit non-`None` `env=` on every `run_cli(...)`. |
| 4 | **S4:** `reqwest` zero-compression | Enforce `default-features = false` and zero `gzip`/`brotli`/`deflate`/`zstd` across `Cargo.toml` and `crates/*/Cargo.toml`. |
| 5 | **S3:** Zero `danger_accept_invalid_certs` | Ban `danger_accept_invalid_certs` across `crates/**/*.rs`. |

CLI `common::BIN` privacy (`const BIN` + `stale_proxy_pid_info` in `crates/companion-cli/tests/common/mod.rs`) and `CompanionUiServer` test isolation (`#[cfg(not(test))]` on `new`/`with_options`/`UiServerOptions::default()` + sealed `with_isolated_options(IsolatedUiOptionsProof, ...)` in `crates/companion-ui`) are enforced at Rust compile time rather than via source-regex allow-lists; raw `env!("CARGO_BIN_EXE_agy-companion")` outside `tests/common/mod.rs` remains prohibited by `cuj-testing` review convention (per [`.agents/rules/engineering-craft.md`](../../.agents/rules/engineering-craft.md)).

### Fast Test Execution & Latency SLOs

| Execution Scope | Command | Hard Warm SLO | Soft Per-Test Cap |
| --- | --- | ---: | ---: |
| **Single Rust Crate (`--lib`)** | `cargo test -p <crate> --lib` | **`< 1.5s`** | **`< 100ms`** *(pure)* / **`< 300ms`** *(HTTP)* |
| **CLI Integration** | `cargo test -p companion-cli --test cli_integration` | **`< 2.5s`** | **`< 1.0s`** *(1 idle-SSE `< 3.0s`)* |
| **UI Logic & Golden Contracts** | `npm --prefix ui test` (`node --test`) | **`< 1.0s`** | **`< 50ms`** |
| **Full Rust Workspace** | `cargo test --workspace` | **`< 6.0s`** | See crate caps |
| **Pre-Commit / Pre-PR Gate** | `./scripts/agent_check.sh` | **`< 12.0s`** | Static checks `< 2s` |
| **Opaque-Box E2E (Parallel)** | `python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v` | **`< 12.0s`** (`< 30.0s` serial) | **`< 3.0s`** *(1 idle-SSE `< 5.5s`)* |
| **Chrome CDP UI Smoke** | `python3 -B e2e/run_e2e.py --suite ui-smoke --repo-root . -v` | **`< 5.0s`** | **`< 3.0s`** |
