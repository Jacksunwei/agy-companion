---
name: local-dev
description: Build/deploy locally via scripts/dev-install.sh (dev-debug enabled), live-reload UI with AGY_COMPANION_UI_HTML, capture PR screenshots via scripts/pr_screenshots.py, take over stale proxy PIDs, inspect logs/captures, and run live agy CLI tests.
---

# Local Antigravity App Development & Testing Runbook

Use this skill when building and deploying `agy-companion` locally into Antigravity App, iterating on the embedded Sidecar Web UI, capturing UI PR Before/After screenshots, replacing a stale proxy PID, inspecting logs, or running isolated live `agy` CLI tests.

## 1. Prerequisites & Local Build

- Toolchains: Rust (`cargo`, `rustc`, `clippy`, `rustfmt`), Node.js (`node`, `npm`), Python 3 (`python3`), and `agy` CLI.
- Workspace `[profile.dev]` uses `debug = "line-tables-only"` for workspace crates and `debug = false` for external dependencies to keep `target/debug/` smaller and link times faster while preserving `file:line` panic/test backtraces. When inspecting local variables in `lldb`, override per command with `CARGO_PROFILE_DEV_DEBUG=2 cargo build -p companion-cli`.
- `ui/.npmrc` pins `registry=https://registry.npmjs.org/`. Rebuild `ui/` before `cargo build` whenever baking UI changes into `companion-ui`'s embedded `ui/dist/index.html`:

```bash
cd ui && npm ci && npm run typecheck && npm run build && cd ..
cargo build -p companion-cli
# Optional release build: cargo build --release -p companion-cli
```

## 2. Build & Deploy Locally into Antigravity App

`scripts/dev_install.py` (invoked via `./scripts/dev-install.sh` on macOS/Linux or `.\scripts\dev-install.ps1` on Windows) builds UI + Rust binary and deploys real files via `agy-companion install` (no repo symlinks, migrates legacy symlinks, and restarts the running proxy when binary bytes change):

```bash
./scripts/dev-install.sh              # build UI + debug binary with dev-debug enabled and install (macOS/Linux)
.\scripts\dev-install.ps1             # build UI + debug binary with dev-debug enabled and install (Windows PowerShell)
python -B scripts/dev_install.py      # direct cross-platform invocation
./scripts/dev-install.sh --release    # build clean release UI + binary (all dev-debug code excluded)
./scripts/dev-install.sh --no-build   # deploy existing compiled binary
./scripts/dev-install.sh --dry-run    # preview commands without touching disk
./scripts/dev-install.sh --uninstall  # delegate to `agy-companion uninstall` (--purge supported)
```

Binary resolution order in [`plugin/scripts/run-companion.sh`](../../../plugin/scripts/run-companion.sh): `AGY_COMPANION_BIN` override → symlinked dev checkout `target/{debug,release}` → version-matched XDG/executable data `bin/` → `$PATH` → HTTPS + SHA-256 verified GitHub Releases download.

> **Same-version rebuild note:** On macOS/Linux, `./scripts/dev-install.sh` (or `cargo build`) automatically restarts `:24141` when binary bytes change and triggers the standby Sidecar (`serve --adopt-running`) to self-`exec` in-place on its 2s poll via binary fingerprint `(dev, ino, len, mtime)` + fail-closed `--version` probe — preserving PID and re-binding the Sidecar Web UI without bumping the version or quitting Antigravity (`Cmd+Q`). On Windows, an already-open Sidecar keeps its in-memory HTML until Antigravity is restarted — or export `AGY_COMPANION_UI_HTML` below for instant UI-only reloads on any OS.

## 3. Aux Panel Surface, Live UI Iteration & PR Screenshots

- Native Sidecar Web UI (`sidecar://agy-companion/proxy/`, configured in `plugin/sidecars/proxy/sidecar.json`) checks `AGY_COMPANION_UI_HTML` on **every** `GET /` request (`<= 10 MiB` regular UTF-8 file, no `..`/NUL). For instant zero-Rust-rebuild iteration:

```bash
export AGY_COMPANION_UI_HTML="$(pwd)/ui/dist/index.html"
npm --prefix ui run build
```

Close and reopen the **Antigravity Companion** aux pane to load the rebuilt bundle.

### Capturing & Posting Before / After UI PR Screenshots

UI PRs require a standalone PR comment with **embedded Before / After screenshots** that **visually highlight changed UI region(s)**, rendered strictly from synthetic fixtures (`ui/tests/fixtures/*.json`) and hosted in an unlisted GitHub Gist:

```bash
TMP_SHOTS="$(mktemp -d)"
python3 -B scripts/pr_screenshots.py capture \
  --out-dir "${TMP_SHOTS}" \
  --tabs usage \
  --themes dark,light \
  --highlight 'usage:.prop-bar' \
  --highlight 'usage:.legend-row'

python3 -B scripts/pr_screenshots.py upload \
  --manifest "${TMP_SHOTS}/manifest.json" \
  --title "PR #<N>: Before / After UI comparison" \
  --post-pr <N>
rm -rf "${TMP_SHOTS}"
```

- Scope selectors with `monitor:`, `usage:`, or `settings:` (selectors only present in After are skipped in Before).
- For custom interactive states (open popovers, upgrade/error states), wrap `UiCdpSession.capture_screenshot()` (`e2e/cdp_smoke.py`) with `pr_screenshots.highlighted_elements(session, selectors)` and upload via `--pair "Label::${TMP_SHOTS}/before.png::${TMP_SHOTS}/after.png"`. Use `--dry-run` to preview locally.

## 4. Reloading Config & Replacing a Stale Proxy Sidecar PID

- Credentials (`auth/{gemini,codex,ollama,openrouter,opencode-go}.json`) and `config.json` (`base_url`, `default_model`, `enabled_models`, `check_for_updates`) hot-reload via mtime without restarting the proxy.
- Binary, baked UI, or `listen_port` changes require restarting the proxy sidecar. Execute takeover directly rather than handing users `kill` commands:

```bash
curl -s http://127.0.0.1:24141/health
lsof -nP -iTCP:24141 -sTCP:LISTEN
kill <STALE_PID> && sleep 1
curl -s http://127.0.0.1:24141/health
```

## 5. Logs, CloudCode Routing Diagnostics & Standalone Proxy

- **Proxy log (primary trace for CloudCode routing):** `tail -n 100 ~/.local/share/agy-companion/proxy.log`
- **Opt-in LLM debug cache (`dev-debug` builds only):** Toggle via the bottom-bar `Debug` switch (or `enabled: true` in `~/.config/agy-companion/debug.json`, `0600`). Captures write full redacted inbound/upstream/client payloads per turn to `~/.local/share/agy-companion/debug/<conversation_id>/<YYYY-MM-DD_HH-MM-SS.mmm>_p<pid>_<provider>_<model>.json` (`0700`/`0600`, 24h mtime TTL). See [`docs/design/dev-debug-mode.md`](../../../docs/design/dev-debug-mode.md).
- **Antigravity App sidecar logs:** `ls -la ~/.gemini/antigravity/sidecar_data/agy-companion/proxy/logs/`
- **Foreground standalone proxy** (`hyper`/`h2`/`reqwest` capped at `INFO` to protect tokens):
  ```bash
  cargo run -p companion-cli -- serve
  RUST_LOG=companion_proxy=debug,companion_providers=debug cargo run -p companion-cli -- serve
  ```
- **Probe endpoints:** `curl -s http://127.0.0.1:24141/health` and `curl -s http://127.0.0.1:24141/api/stats`

## 6. Live E2E Testing with `agy` CLI & XDG Isolation

Use isolated temp `XDG_CONFIG_HOME` / `XDG_DATA_HOME` dirs and an ephemeral port so personal config and `usage.db` stay untouched. When `GEMINI_API_KEY` is exported in the shell, run `agy -p` verification directly (never echo/log/commit the key):

```bash
TMP_DEV="$(mktemp -d)"
export XDG_CONFIG_HOME="${TMP_DEV}/config" XDG_DATA_HOME="${TMP_DEV}/data"
./target/debug/agy-companion serve --port 14141 &
PROXY_PID=$!

./target/debug/agy-companion doctor --port 14141 --json
./target/debug/agy-companion models --json --port 14141
GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:14141" agy -p "Reply with OK"
curl -s http://127.0.0.1:14141/api/stats
sqlite3 "${XDG_DATA_HOME}/agy-companion/usage/usage.db" "SELECT timestamp_utc, model, input_tokens, output_tokens, cached_tokens FROM usage_events ORDER BY id DESC LIMIT 5;"

kill "${PROXY_PID}" && rm -rf "${TMP_DEV}"
```

## 7. Safety & Secret Hygiene

Follow [`.agents/rules/workflow.md`](../../rules/workflow.md) for zero-secret/PII rules and never auto-mutating `~/.gemini/config/config.json` or `~/.gemini/antigravity-cli/settings.json`.
