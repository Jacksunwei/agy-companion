# `e2e/` — Opaque-Box Intent-Named Parallel E2E Suite

Pure Python 3 standard-library opaque-box E2E suite for `agy-companion`. Exercises the compiled `agy-companion` binary, runtime packaging/launcher shims, and compiled `ui/dist/index.html` without reading repo source/docs or invoking `scripts/agent_check.sh`.

- **Zero external dependencies:** Uses only Python 3 stdlib (`unittest`, `concurrent.futures.ProcessPoolExecutor`, `http.server`, `http.client`, `sqlite3`, `subprocess`, `socket`, `threading`, `tempfile`, etc.). Always run with `python3 -B` so no `__pycache__` or `.pyc` files are created.
- **Strict hermeticity:** Every test runs inside an `IsolatedEnv` (`HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `TMPDIR`, plus Windows profile vars), uses allowlist-scrubbed child envs with explicit `env=` on every `run_cli(...)` call, allocates ephemeral loopback ports outside the default companion port range, and tears down spawned processes/daemons via `ExitStack`, `reap_pidfile_daemon`, and `atexit` guards.

## Layout

| File | Role |
| --- | --- |
| `run_e2e.py` | Parallel intent-named CLI runner (`--suite`, `--workers`, `--binary`, `--repo-root`, `--filter`, `--list`, `--json`, `-x/--fail-fast`, `--timeout`, `-v/--verbose`, `--self-test`, deprecated `--tier` alias) |
| `harness.py` | `E2ETestCase`, `IsolatedEnv`, `CompanionProcess`, `SidecarUiClient`, `MockConnectProxy`, `reap_pidfile_daemon`, `run_cli`, `http_raw_request`, `http_stream_request`, `poll_usage_events`, `poll_stats`, `find_free_port` |
| `mock_gemini.py` | Ephemeral loopback HTTP/1.1 `MockGeminiServer` (request capture, chunked SSE, raw bytes, fault queues, TCP RST) & `MockHealthServer` |
| `mock_ls.py` | Ephemeral loopback HTTP/1.1 `MockLsServer` implementing dual-CSRF validation, unary RPCs (`GetCascadeModelConfigData`, `GetCascadeTrajectorySteps`, `GetAllCascadeTrajectories`), and Connect `JetboxSubscribeToSummaries` streaming |
| `cdp_smoke.py` | Pure-stdlib headless Chrome CDP harness (RFC 6455 WebSocket, WCAG 2.1 contrast math, hermetic `ChromeBrowser`, loopback mock Sidecar Web UI host) |
| `test_cuj_core.py` | `--suite cuj` — Core binary CUJs (proxy routing, SSE pass-through, Sidecar Web UI lifecycle, SQLite usage, daemon adoption, install/uninstall, CloudCode catalog) |
| `test_cuj_ux_v2.py` | `--suite cuj` — UX v2 cross-process CUJs (Day-0 passive built-in usage tee + S4 gzip skip + `proxy_rss_bytes`, `enabled_models` hot-reload & `[]` pause, concurrent `--auto-enable-launcher` lock, opt-out parity & symlink fail-closed, semantic `account_plan`, per-session Monitor isolation) |
| `test_cuj_ls_telemetry.py` | `--suite cuj` — Per-window Antigravity LS telemetry CUJs (multi-frame initial snapshot, Vertex + BYOM `responseId` deduplication, subagent rollup, `CHECKPOINT` fold, `SIDE_QUESTION` immunity, `RevertToStep` reset, restart/takeover Monitor survival) |
| `test_cuj_codex.py` | `--suite cuj` — OpenAI Codex provider CUJs (PKCE OAuth loopback callback + `0600` `auth/codex.json`, `/_api/test_connection`, hot-reload `M351..=M364` slots, `/v1beta/models` Responses SSE translation, `/_api/disconnect_codex`) |
| `test_cuj_ollama.py` | `--suite cuj` — Ollama Cloud provider CUJs (`auth/ollama.json`, `/api/balance` + `429 Retry-After` `ollama-quota.db` cooldown, NDJSON streaming/unary translation, parallel tool `CallIdCorrelator`, Tier 2 `Ollama -> Gemini` thought-signature retry, `M365..=M392` slots) |
| `test_cuj_upgrade.py` | `--suite cuj` — Update lifecycle CUJs (`install --channel npx\|uvx` persistence, `doctor --json` offline `update_status`, Sidecar `/_api/check_update` & `/_api/get_update_status` against loopback mock npm/PyPI registries) |
| `test_boundary_security.py` | `--suite boundary` — Opaque-box S1–S7 security & error boundary canaries |
| `test_shims_packaging.py` | `--suite shims` — Runtime launcher/dev-install/npm/Python packaging shims |
| `test_ui_smoke.py` | `--suite ui-smoke` — Multi-viewport Dark/Light overflow, WCAG AA contrast, health-only `Live` footer popover, and RAM telemetry against compiled `ui/dist/index.html` |
| `test_self.py` | `--self-test` — Dev-only harness safety guardrails (`IsolatedEnv`, `PidfileReaper`) |
| `__init__.py` | Package marker |
| `README.md` | This guide |

## Quick Usage

Always invoke with `python3 -B`:

```bash
# Build the binary once
cargo build -p companion-cli

# Run default opaque-box suite (cuj + boundary + shims) in parallel or serial
python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v
python3 -B e2e/run_e2e.py --suite all --workers 1 --binary target/debug/agy-companion --repo-root . -v

# Run a single intent suite
python3 -B e2e/run_e2e.py --suite cuj --binary target/debug/agy-companion --repo-root . -v
python3 -B e2e/run_e2e.py --suite boundary --binary target/debug/agy-companion --repo-root . -v
python3 -B e2e/run_e2e.py --suite shims --binary target/debug/agy-companion --repo-root . -v

# List tests, filter by substring, fail fast, or emit JSON
python3 -B e2e/run_e2e.py --suite all --list
python3 -B e2e/run_e2e.py --suite cuj --filter test_cuj_ux_ --binary target/debug/agy-companion -x -v
python3 -B e2e/run_e2e.py --suite all --binary target/debug/agy-companion --json

# Backwards-compatible --tier alias (1/3/4 -> cuj, 2 -> boundary, all -> all)
python3 -B e2e/run_e2e.py --tier all --binary target/debug/agy-companion --repo-root . -v

# Dev-only harness self-test guardrails (no Rust binary needed)
python3 -B e2e/run_e2e.py --self-test -v
```

## Headless Chrome CDP UI Smoke (`--suite ui-smoke`)

`--suite ui-smoke` renders compiled `ui/dist/index.html` directly inside an isolated loopback mock Sidecar Web UI host (no compiled Rust binary required) and is excluded from `--suite all`:

```bash
python3 -B e2e/run_e2e.py --suite ui-smoke --repo-root . -v
```

Environment controls:
- `AGY_E2E_CHROME_BIN`: Authoritative Chrome/Chromium executable override. When set to a non-executable or empty path (e.g. `AGY_E2E_CHROME_BIN=/nonexistent`), discovery does **not** fall through to system Chrome and tests cleanly skip (exit `0`).
- `CHROME_BIN`: Secondary executable hint used when `AGY_E2E_CHROME_BIN` is unset.
- `AGY_E2E_REQUIRE_CHROME=1`: Fail instead of skipping when no Chrome binary is available.

## Opt-In Live Release Gate (`live_gate.py`)

`e2e/live_gate.py` (backed by `e2e/live/`) is an opt-in, cost-aware live E2E runner executed locally by the maintainer before releases when backend/proxy/provider paths changed (never discovered by `run_e2e.py --suite all` or run in offline CI):

```bash
python3 -B e2e/live_gate.py --tier lean --binary target/debug/agy-companion
python3 -B e2e/live_gate.py --tier standard --binary target/debug/agy-companion
python3 -B e2e/live_gate.py --tier full --with-agy-cli --with-ui-live-smoke --with-desktop-smoke --binary target/debug/agy-companion
```

- Covers all 5 providers and 7 upstream adapters in an isolated sandbox (`>= 15m` Codex OAuth TTL check, scrubbed `refresh_token`, and loopback `AGY_COMPANION_CODEX_OAUTH_ISSUER` trap).
- Enforces Charter `C1`/`S9`/`S2` (metadata-only `scorecard.json` + `summary.md`, zero prompt/secret retention) and `C4` (unchanged host config SHA-256).

## Binary Resolution & Exit Codes

Binary lookup precedence (skipped for `--self-test` and `--suite ui-smoke`):
1. `--binary <path>`
2. `AGY_COMPANION_E2E_BIN` environment variable
3. `<repo-root>/target/debug/agy-companion`

Exit codes:
- `0`: All selected tests passed or cleanly skipped (or `--list` succeeded).
- `1`: One or more tests failed or errored.
- `2`: Invalid CLI arguments, zero filter matches, or missing/non-executable binary.
