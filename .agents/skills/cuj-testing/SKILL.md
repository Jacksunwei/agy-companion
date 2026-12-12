---
name: cuj-testing
description: Design, write, review, or prune automated tests in agy-companion using the CUJ-first Testing Trophy, Single-Owner layer rules, and 6-point hermeticity contract. Not for local deploys or live agy CLI runs (use local-dev).
---

# CUJ-First Testing & Anti-Slop Skill (`agy-companion`)

Use this skill whenever designing, writing, reviewing, or pruning tests. For the full CUJ 0–6 matrix and testing contract, read [`docs/design/testing-strategy.md`](../../../docs/design/testing-strategy.md).

## 1. Core Stance: The One-Home Rule

Every invariant or user behavior belongs in **exactly one** authoritative layer:
- **Test public boundaries and CUJs thoroughly** (HTTP routes, `/_api/*`, CLI exit/JSON/side effects, on-disk schemas, UI state, cross-process binary lifecycles).
- **Keep internal unit tests focused** on non-trivial pure logic and security primitives (`fs_safe`, URL/SSRF validation, SSE tee, CloudCode routing, SQLite rollups, redaction, `UpdateScheduler`).

## 2. Layer Ownership Decision Tree

Place every test in its **single** owning row below and stay within its warm SLO:

| Layer | Owns (PUT HERE) | Never Put Here | Hard Warm SLO |
| --- | --- | --- | --- |
| **1. `scripts/check.py` / `scripts/agent_check.sh`** | Governance, `.agents/` & `docs/` validation, `AIza...` secret scan, zero AI attribution, `bash -n`, 4-way version sync + packaging/README URL checks, `py_compile`, `ui/src/` & `ui/dist/` S5 scan, 5 static hermeticity & S3/S4 guards, script unit tests, plugin JSON + Expat SVG allowlist + `agy plugin validate` | Never invoke `agent_check.sh` or `scripts/check.py` from tests; keep `--verify-ui-build` and `--with-e2e` opt-in | **`< 12.0s` warm** *(static `< 2s`)* |
| **2. Rust `--lib`** (`crates/*/src/`) | Pure domain & security primitives (`fs_safe`, `auth`, `redaction`, `validation`, `models`, XDG/Windows paths, SQLite WAL `0600` & range rollups, SSE parser, CloudCode routing, `LoopbackProxyClient`, Sidecar API handler semantics & golden JSON parity) | `OnceLock` pointer identity, `Arc::ptr_eq`, `clap` derive mirrors, duplicate `ui/src/` S5 greps, `1s+` unit sleeps | **`< 1.5s` / crate** (`< 100ms` pure / `< 300ms` HTTP; workspace **`< 6.0s`**) |
| **3. Rust `--test`** (`crates/companion-cli/tests/cli_integration.rs` + submodules) | CLI subcommand contracts (`install`/`uninstall`, `integration`, `hook-env`, `serve`, `doctor`, `models`, `launch`), compact behavioral Minimum Symlink Wiring Matrix (post-conditions, not prose) | Copy-pasted symlink permutations already covered by `fs_safe`; raw `env!("CARGO_BIN_EXE_agy-companion")` outside `tests/common/mod.rs` (review convention; `common::BIN` is module-private) | **`< 2.5s`** (`< 1.0s` / test; 1 idle-SSE `< 3.0s`) |
| **4. UI Tests** (`ui/tests/*.test.ts`, `node --test`) | Modular `ui/src/` behavioral tests via direct `mountApp()` imports (`ui/src/app.ts`, zero `?case=` ESM reloads), `ui/tsconfig.tests.json` + `ui/tests/node.d.ts` typecheck, shared `ui/tests/helpers/fixtures.ts` & focused `*_view.test.ts` (`< 1,500` LOC), `fake_dom.ts` capture/`focus`/`hidden`/`disabled`/`open` semantics, Rust↔TS golden JSON parity (`ui/tests/fixtures/*.json`), banner queue, `snapshotEpoch` & write lockout, quota thresholds & focus-safe polling, Light/Dark WCAG contrast | Never place tests inside `ui/src/` (Gate 6b scans `ui/src/` for S5 sinks and Vite bundles it) or use `registerHooks` CSS stubs | **`< 1.5s`** (`< 50ms` / test) |
| **5. Opaque-Box E2E** (`e2e/`) | Real multi-process binary CUJs (CUJ 0–6), 1-per-invariant binary `S1–S7` canaries, real `sh`/`zsh` `env.sh`, `run-companion.sh`, `dev-install.sh`, npm & Python runtime shims, and stateful `MockSidecarHostServer` + Chrome CDP UI smoke (`--suite ui-smoke`) | Zero `self.repo_root` reads of `crates/`, `ui/src/`, `.agents/`, `README.md`, `AGENTS.md`, or `docs/`; zero `agent_check.sh` calls; zero port-`24141` binds/probes | **`< 12.0s`** (`--workers 4`) / **`< 30.0s`** serial (`< 3.0s` / test; 1 idle-SSE `< 5.5s`) |

## 3. Strict Hermeticity (6-Point Contract)

Tests MUST NEVER read, depend on, or mutate real developer state (`~/.config/agy-companion`, `~/.local/share/agy-companion`, `~/.gemini/`, shell RC files, port `24141`, or exported host env vars):

1. **Isolated Temp Roots & Explicit DI:** Use `TempDir` / `IsolatedEnv` and explicit DI (`isolated_ui_server(...)`, `DoctorEnv`, `ProxyStateOptions`). `CompanionUiServer::new`/`with_options` and `UiServerOptions::default()` are gated `#[cfg(not(test))]` in `companion-ui` (compile-time enforced via sealed `with_isolated_options`).
2. **Allowlist-Only Child Envs (`env_clear()`):** Spawn CLI/E2E subprocesses via `isolated_cli_command` / `isolated_tokio_cli_command` in `crates/companion-cli/tests/common/mod.rs` or `IsolatedEnv.build_env()`. `common::BIN` is module-private at compile time; raw `env!("CARGO_BIN_EXE_agy-companion")` outside `tests/common/mod.rs` and `run_cli(...)` without explicit non-`None` `env=` remain prohibited.
3. **Zero Hardcoded `24141..=24150` Ports:** Bind `127.0.0.1:0` in-process and auto-allocate ephemeral ports (excluding `24140..=24160`) for subprocesses and `make_config_dict()`.
4. **Zero Process-Wide Env Mutation:** Rust `#![forbid(unsafe_code)]` forbids `set_var`; in Python never mutate `os.environ` — pass `env=` dicts and parallelize via `ProcessPoolExecutor`.
5. **Guaranteed RAII Teardown:** Guard every child/daemon before asserting (`ChildGuard` / `KillOnDrop` in Rust; `CompanionProcess` / `SidecarUiClient` / `ChromeBrowser` / `ExitStack` in Python).
6. **Hostile Developer Shell Check & 5 Static Guards:** `scripts/agent_check.sh` Gate 6c enforces all 5 static hermeticity & S3/S4 guards automatically. Before merging test-infra PRs, verify suites pass while a live listener holds `127.0.0.1:24141` (synthetic short fake key only — never a 39-char `AIza...` string):
   ```bash
   GEMINI_API_KEY=hostile-test-key GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:1 \
   AGY_COMPANION_CONFIG=/nonexistent/hostile.json AGY_COMPANION_UI_HTML=/nonexistent/hostile.html \
   HTTP_PROXY=http://127.0.0.1:1 HTTPS_PROXY=http://127.0.0.1:1 RUST_LOG=trace \
   cargo test --workspace
   ```

## 4. Six Anti-Slop Red Flags (`Bad → Good`)

1. **Recursive gate calls:** *Bad:* calling `./scripts/agent_check.sh` inside `e2e/`. *Good:* run it once as Layer 1.
2. **White-box source/doc grepping in `e2e/`:** *Bad:* regexing `ui/src/` or reading `crates/*.rs` in `e2e/`. *Good:* behavioral TS tests in `ui/tests/*.test.ts` and Windows CI for `cfg(windows)`.
3. **Quota padding & subprocess loops for pure functions:** *Bad:* filler tests or spawning binaries 13× for `mask_api_key` boundaries. *Good:* one table-driven unit test (`< 1ms`) + 1 E2E redaction assertion.
4. **Symlink copy-paste & verbatim prose assertions:** *Bad:* duplicating `fs_safe` permutations across consumers or matching exact stderr text. *Good:* matrix once in `fs_safe`; 1–2 table-driven wiring tests checking victim sentinel integrity and structured error/warning state.
5. **Implementation-detail, slow sleeps, or single-thread flaky async tests:** *Bad:* `std::ptr::eq`, `Arc::ptr_eq`, `Duration::from_secs(1)` unit sleeps, or single-threaded `#[tokio::test]` with `axum::serve` and `200ms` timeout. *Good:* assert observable behavior; inject `#[cfg(test)] Duration::from_millis(150)`; use `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` + `tokio::task::yield_now().await` + `probe_timeout >= 1000ms`.
6. **Hardcoded test counts in docs:** *Bad:* literal test/byte counts in `AGENTS.md` or design docs. *Good:* document *what* is verified, SLOs, and commands.

## 5. Adding Tests for New Interfaces

- **Rust Test Placement:** Keep inline `#[cfg(test)] mod tests { ... }` only for small (`< ~150` LOC) localized pure-logic tests. Once a module's unit tests exceed `~150–200` LOC, extract sibling `tests.rs` or `tests/mod.rs` submodule directories (`foo/{mod.rs, tests/mod.rs}` via `#[cfg(test)] mod tests;`, zero `#[path = ...]`) to preserve private access and fast single-binary `--lib` compilation without bloating production files. Keep top-level `tests/` strictly for consolidated black-box integration harnesses (one entry file + submodules, matching `tests/cli_integration.rs`).
- **Config / Proxy / CLI:** Table-driven Rust unit/proxy tests for state transitions + 1 concurrency test for `0600` lock serialization.
- **SQLite / Telemetry:** In-memory/tempdir Rust tests for empty DB, UTC day boundaries, cache-savings math, and malformed/zero-token rows.
- **Sidecar API ↔ UI Wire:** Update golden fixtures in `ui/tests/fixtures/*.json`, assert `serde_json::to_value` parity in `crates/companion-ui/src/tests/`, and parse them in `ui/tests/protocol.test.ts`.
- **UI Logic:** Keep pure logic in `ui/src/{types,catalogs,decoder_primitives,decoders,usage_decoders,state,pricing,dom}.ts` (`import type` / `verbatimModuleSyntax`, `erasableSyntaxOnly` — no TS `enum` or parameter properties for Node 24 native TS stripping). Validate both `tsconfig.json` and `tsconfig.tests.json` via `npm --prefix ui run typecheck`, test `mountApp()` directly from `ui/src/app.ts` in `ui/tests/*_view.test.ts` (`< 1,500` LOC) sharing `ui/tests/helpers/fixtures.ts`, and keep `ui/tests/` strictly outside `ui/src/`.
- **SVG / Security:** Keep the fail-closed Expat allowlist in `scripts/check_plugin_logo.py` verified by `scripts/test_check_plugin_logo.py` (`< 0.05s`).

## 6. Fast Inner-Loop Commands by Scope

| Changed Path | Fastest Targeted Verification | Warm SLO |
| --- | --- | ---: |
| `crates/companion-core/` | `cargo test -p companion-core --all-features` | `< 1.5s` |
| `crates/companion-providers/` | `cargo test -p companion-providers` | `< 1.5s` |
| `crates/companion-proxy/` | `cargo test -p companion-proxy` | `< 1.5s` |
| `crates/companion-ui/` | `cargo test -p companion-ui` | `< 1.5s` |
| `crates/companion-cli/` | `cargo test -p companion-cli` | `< 1.5s` lib / `< 2.5s` int |
| `ui/` | `npm --prefix ui test && npm --prefix ui run typecheck && npm --prefix ui run build` | `< 1.0s` tests |
| `plugin/` | `python3 -B scripts/check_plugin_logo.py . && python3 -B scripts/test_check_plugin_logo.py -v && agy plugin validate --strict ./plugin` | `< 1.0s` |
| `scripts/` (versioning / release) | `python3 -B scripts/test_version_bump.py -v && python3 -B scripts/test_release_packaging.py -v && python3 -B scripts/test_npm_publish.py -v` | `< 1.0s` |
| Cross-process E2E | `cargo build -p companion-cli && python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v` | `< 12.0s` parallel |
| Chrome CDP UI smoke | `python3 -B e2e/run_e2e.py --suite ui-smoke --repo-root . -v` | `< 5.0s` |
| E2E harness guardrails | `python3 -B e2e/run_e2e.py --self-test -v` *(only when modifying `e2e/harness.py`)* | `< 3.0s` |
| **Mandatory Pre-PR Gate** | `./scripts/agent_check.sh` | `< 12.0s` |

## 7. Eight-Point Pre-PR Test Review Checklist

1. **One Home:** Every new test sits in its single owning layer (zero overlap with `agent_check.sh` or lower layers).
2. **Opaque-Box E2E:** Zero `e2e/` reads of `crates/`, `ui/src/`, `.agents/`, `README.md`, `AGENTS.md`, or `docs/`, and zero `agent_check.sh` calls.
3. **Behavioral, Not Fragile:** Assertions verify public outputs, wire contracts, or victim integrity rather than private names, pointers, or warning prose.
4. **S5 & Secret Hygiene:** All UI tests live in `ui/tests/` (outside `ui/src/`); example keys are synthetic (never 39-char `AIza...`).
5. **Determinism:** Tokio `axum::serve` tests use `multi_thread` + `yield_now()` + `probe_timeout >= 1000ms`.
6. **Zero Count Drift:** No hardcoded test counts or bundle byte literals in docs.
7. **Strict Hermeticity:** Isolated temp roots, `env_clear()` helpers, zero `24141..=24150` binds/probes, RAII teardown, and Hostile Developer Shell passes.
8. **Speed SLO Compliance:** Meets warm SLOs and per-test caps; no `1s+` unit sleeps; no `--self-test` in `agent_check.sh`; parallel-safe under `ProcessPoolExecutor`.
