# Antigravity Companion

Bring your own **Google AI Studio**, **OpenAI Codex**, **Ollama Cloud**, **Local Ollama**, **OpenRouter**, **OpenCode Go**, **DeepSeek**, and **Custom OpenAI-compatible endpoints** into Google Antigravity (`agy`) and track live context occupancy, cache hit health, subscription quotas, and multi-day token/cost trends — across both built-in Antigravity models and your own providers — via a loopback-only Rust proxy sidecar and a full-width single-column 3-tab Sidecar Web UI (**Monitor** | **Usage** | **Settings**).

## Features (`v1.4.x`)

- **One-Command Install, Upgrade & Clean Uninstall:** Install the embedded 9-file plugin, native binary, Dock/Launcher integration, and background proxy via `npx -y agy-companion@latest install`, upgrade by re-running the same command or clicking **Update** in the panel header, and remove cleanly with `npx -y agy-companion@latest uninstall [--purge]`.
- **Multi-Provider Model Picker & Live Quotas (`Settings`):**
  Master → Detail layout organized into **Subscriptions** (**Antigravity**, **OpenAI Codex**, **OpenCode Go**, unified **Ollama**) and **Pay-as-you-go** (**Google AI Studio**, **OpenRouter**, promoted **DeepSeek**), plus **Custom Endpoints**, with inline Level-1 quota micro-bars and full-panel Detail views:
  - **Antigravity Subscription Quotas:** Displays your active Antigravity plan tier and 5-hour / weekly quota limits when signed in.
  - **Google AI Studio (`auth/gemini.json`):** Write-only API key (**Save** / **Test** / **Clear**) and **`Enabled models`** chips — default ON: **`4 Neon`**, **`Helium`**; optional OFF: **`4 Carbon`**, **`4 Hydrogen`**, **`4 Argon`**, **`3.8 Flash`**.
  - **OpenAI Codex (`auth/codex.json`):** One-click **`Sign in with ChatGPT ↗`** OAuth (with inline callback fallback), live **5-hour / Weekly** quota bars (`codex-quota.db`), and **`Enabled models`** — default ON: **`6.3 Astra`**, **`6.2 Sol`**; optional OFF: **`6.1 Terra`**, **`6 Luna`**.
  - **Ollama Cloud (`auth/ollama.json`):** Write-only API key (**Save** / **Test** / **Clear**), live **Included allowance** & **Credit balance** card (`ollama-quota.db`), and 12 curated **`Enabled models`** — default ON: **`DeepSeek V4.1 Flash`**, **`Gemma 4 31B`**, **`GLM-5.3`**, **`Kimi K3.1 Pro`**; plus 8 optional models (`DeepSeek V4 Pro`, `GLM-5.3 Flash`, `GPT-OSS 120B`, `Hy4`, `MiMo V2.6 Pro`, `MiniMax M3.1 Flash`, `Mistral Large 4`, `Muse Spark`).
  - **OpenRouter (`auth/openrouter.json`):** Write-only API key (**Save** / **Test** / **Clear**), live **Spend & credit limit** tiles (`openrouter-quota.db`), **Zero Data Retention (ZDR)** enforcement toggle, 8 curated frontier **`Enabled models`** (6 default ON + 2 optional), and live inline search across OpenRouter's coding-ready catalog (`Vision`, `ZDR`, `:free`) with per-1M pricing.
  - **OpenCode Go (`auth/opencode-go.json`):** Write-only API key (**Save** / **Test** / **Replace** / **Clear**), live **5-hour / Weekly / Monthly** usage-limit tiles, and **`Enabled models`** chips for every chat model in the live OpenCode Go catalog — default ON: **`Kimi K3.1 Pro`**, **`DeepSeek V4.1 Flash`**. Models with several reasoning levels get a thinking-effort submenu in the picker.
  - **Ollama Local (keyless):** Toggle **Settings → Ollama Local** on to connect a local Ollama daemon (`http://127.0.0.1:11434`, no API key required) or a remote `https://` Ollama host independently alongside Ollama Cloud. Installed chat models are discovered live via `/api/tags` + `/api/show` (excluding embedding-only models), expose thinking controls and an optional `num_ctx` context override, appear in the picker with an `(Ollama Local)` suffix, and track tokens at `$0.00`.
  - **Custom OpenAI-Compatible Endpoints & DeepSeek (`auth/custom-<id>.json`):** Add any `/chat/completions` API, relay, or keyless loopback gateway (`http://127.0.0.1` / `http://localhost`, remote endpoints require `https://`) in **Settings → Custom Endpoints**, or pick the promoted **DeepSeek** row under **Pay-as-you-go** with multi-turn `reasoning_content` support and live account balance (`Total`, `Topped up`, `Granted` on official `deepseek.com` endpoints). Discovers model metadata & reasoning effort levels via `GET /models`, supports manual model IDs with optional display names, sends configurable `Session ID header` (`x-session-id` default), hot-reloads live, bypasses system proxies on loopback, and tracks tokens per endpoint without guessing list prices.
  - **Non-destructive 0-model pause & Day-0 behavior:** Unchecking all models on a provider pauses injection with a one-click **`Restore defaults`** button. Until a provider is configured, Antigravity's native model picker stays untouched while **Monitor** and **Usage** still track built-in Antigravity models passively.
  - **Collapsed `Advanced`:** Holds **`Antigravity plan`** (`Auto` / `Personal` / `Organization` — automatically distinguishing Personal vs. Organization accounts), **`Auto-check for updates`**, and Unix-only **`Local proxy`** (`Disable proxy` / `Re-enable proxy`).
- **Two-Scope Live Session Monitoring (`Monitor`):**
  - **Provider usage limits card:** Compact 5-hour, weekly, and monthly quota windows (plus OpenRouter credit cap and spend) for your enabled providers directly on **Monitor**, kept in sync with **Settings**.
  - **Main session card:** Provider badge, active model, sub-agent indicator (`Sub-agent of <root>`), live latest-prompt context/cache bar, call health dot strip, 3 metric tiles (`Session cache`, `Input`, `Output`), and main-thread estimated list price.
  - **Overall usage card:** Whole-tree rollup (`main + sub-agents`) ranked by estimated cost and model.
- **Multi-Day Historical Analytics (`Usage` / `Usage & Costs`):** Backed by local WAL-mode SQLite (`usage.db`) with **`Today`** | **`7 days`** | **`30 days`** filters, **`$`** | **`Tokens`** toggle, hero total + estimated cache savings, stacked daily/hourly chart with sparse 1D/30D value labels, and **`Provider`** | **`Project`** | **`Model`** breakdowns.
- **Full-Width Aux Panel, Header Updates & Pinned Footer:** Renders a responsive full-width single-column layout (`sidecar://agy-companion/proxy/`) with visibility-aware automatic background sync, a header version pill (**Check for updates**, **`What's New`**, one-click **`Update`**), and a pinned footer (**`Live`** health popover + `XX MB RAM` readout).
- **First-Run Local Proxy Hook & Loopback Proxy (`127.0.0.1`):** On macOS/Linux, `serve --auto-enable-launcher` configures an owned `0600` zero-`eval` `env.sh` + 1-line login-shell hook (`~/.zlogin`, `~/.profile` / existing Bash login profile, or `fish/conf.d/agy-companion.fish`) serialized via `integration.lock`, isolating MCP servers and integrated terminals while respecting symlinked dotfiles and explicit opt-outs. On Windows, `install` writes direct-`.exe` manifests and creates a Start Menu shortcut (`Antigravity (Companion).lnk`).
- **Bundled Agent Skills & Read-Only MCP Quota Status (`agy-companion mcp`):** Exposes a single read-only MCP tool (`provider_status` under `agy-companion_mcp`) for live provider readiness, quota windows, credit balances, reset times, and rate-limit cooldowns from the local proxy. Includes `/companion` (`skills/companion/SKILL.md`) plus slash-command-only `/lead-worker` (`skills/lead-worker/SKILL.md`) paired with `/worker` (`skills/worker/SKILL.md`) for cross-session Frontier Lead + fast/cheap Worker collaboration with structured task/evidence handoffs and independent read-only review.

## Installation & Quick Setup

### 1. Install or Upgrade (macOS, Linux & Windows)

```bash
# Recommended one-command install (Node >= 18)
npx -y agy-companion@latest install

# Or install globally via npm
npm i -g agy-companion && agy-companion install

# Or via Python / uvx
uvx --refresh agy-companion install
```

- **Upgrade:** Re-run `npx -y agy-companion@latest install` or click **`Update`** in the Sidecar Web UI header.
- **Uninstall (preserves `config.json`, `auth/`, and usage/quota DBs):** `npx -y agy-companion@latest uninstall` (or `agy-companion uninstall`).
- **Full purge (also removes `config.json`, `auth/`, `usage/`, `proxy.log`, and `sidecar_data/agy-companion`):** `npx -y agy-companion@latest uninstall --purge`. Never touches `~/.gemini/config/config.json`.
- **Manual / local plugin install:** `agy plugin install ./plugin && agy plugin list` (or `./scripts/dev-install.sh` from a source checkout).

After installing or re-enabling the local proxy hook, reopen Antigravity completely:
- **macOS:** Quit (`⌘Q`) and reopen Antigravity (closing a window alone is not enough).
- **Linux:** Quit and reopen Antigravity from your desktop launcher.
- **Windows:** Close Antigravity and launch **Antigravity (Companion)** from the Start Menu.

### 2. Configure Providers in the Panel

Open Antigravity Companion via **Plugins → Antigravity Companion**, the left sidebar **Plugins** view, or by asking your agent to open it. Use **Settings** to paste your **Google AI Studio**, **Ollama Cloud**, **OpenRouter**, or **OpenCode Go** API key, click **Sign in with ChatGPT ↗** for **OpenAI Codex**, toggle **Ollama Local** on for a local Ollama daemon (no API key required), and toggle **`Enabled models`** chips (changes hot-reload immediately).

### 3. Connect Antigravity CLI (`agy`)

Generate ready-to-paste `customModelsConfig` JSON (Gemini + authenticated Ollama Cloud, Local Ollama, and OpenCode Go models) for `~/.gemini/antigravity-cli/settings.json`:

```bash
agy-companion models --json
```

Alternatively, route `agy` CLI, IDE extensions, or SDKs through the local proxy with:

```bash
export GOOGLE_GEMINI_BASE_URL="http://127.0.0.1:24141"
```

When `modelProvider` is `"gemini"`, `agy` CLI requires `GEMINI_API_KEY` to be non-empty in your shell environment; if an API key is already saved in **Settings**, the proxy authenticates upstream with your saved key.

## Configuration & Data Paths

| Purpose | Precedence / Path | Notes |
| --- | --- | --- |
| **Config & `auth/`** | `--config <path>` → `AGY_COMPANION_CONFIG` → `$XDG_CONFIG_HOME/agy-companion/config.json` → Platform default | Non-secret `config.json` (`0600`) + sibling `0700`/`0600` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json`; keyless Ollama Local settings live in `config.json` |
| **Usage & quota DBs** | `config.usage_dir` → `$XDG_DATA_HOME/agy-companion/usage` → Platform default | WAL-mode SQLite (`0600`): `usage.db`, `codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db` (metadata/quotas only; zero prompts or secrets) |
| **Daemon, hook & update state** | `$XDG_DATA_HOME/agy-companion/` (default `~/.local/share/agy-companion/` or `%LOCALAPPDATA%\agy-companion\`) | `env.sh`, `integration.lock`, `proxy.pid`, rotating `5 MiB` `proxy.log`, `update-state.json`, `upgrade.lock`, `bin/` |
| **Sidecar logs** | `~/.gemini/antigravity/sidecar_data/agy-companion/proxy/logs/` | Managed by Antigravity App for the `proxy` sidecar |

**Platform Defaults:**

| Platform | Default Config & `auth/` Directory | Default Data & Usage Directory |
| --- | --- | --- |
| **macOS & Linux** | `~/.config/agy-companion/` (`config.json`, `auth/*.json`) | `~/.local/share/agy-companion/` (`usage/usage.db`, `codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db`) |
| **Windows** | `%APPDATA%\agy-companion\` *(fallback: `%USERPROFILE%\.config\agy-companion\`)* | `%LOCALAPPDATA%\agy-companion\` *(fallback: `%USERPROFILE%\.local\share\agy-companion\`)* |

Per the XDG Base Directory Specification, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` are applied only when set, non-empty, and absolute; symlinks, FIFOs, NUL bytes, and `..` traversal are rejected fail-closed.

## Sidecar & MCP Binary Resolution (`plugin/scripts/run-companion.sh`)

On macOS/Linux, Antigravity's sidecar and MCP launcher (`plugin/scripts/run-companion.sh`) resolves the native binary in 5 strict steps, keeps `stdout` pure for `mcp` stdio framing, and scrubs injected proxy environment variables before `exec`ing `serve` or `mcp`:

1. **`AGY_COMPANION_BIN` override:** Uses the explicit executable file path if set (fails fast if invalid or self-referential).
2. **Linked dev checkout:** If `./plugin` is symlinked into a local build tree, selects the newer of `target/debug/agy-companion` and `target/release/agy-companion`.
3. **Version-matched installed/cached binary (before `$PATH`):** Checks `${XDG_DATA_HOME:-~/.local/share}/agy-companion/bin/agy-companion`, then `${ANTIGRAVITY_EXECUTABLE_DATA_DIR}/bin/agy-companion`, matching `plugin.json` via `.version`.
4. **Installed binary on `$PATH`:** Falls back to `agy-companion` on `$PATH` (with a self-exec guard).
5. **Verified GitHub Releases download:** Downloads the target archive from GitHub Releases over HTTPS (`--tlsv1.2`), verifies SHA-256 against `checksums.txt`, and atomically installs into the cache `bin/` directory.

## CLI Reference

| Command | Description |
| --- | --- |
| `agy-companion install [--config <CONFIG>] [--plugins-dir <DIR>] [--no-launcher-hook] [--no-start-proxy] [--force] [--channel <npx\|uvx\|direct\|local>] [--json]` | Install embedded 9-file plugin, stable binary, Dock/Launcher hook (or Windows `.lnk`), and local proxy |
| `agy-companion uninstall [--config <CONFIG>] [--plugins-dir <DIR>] [--purge] [--dry-run] [--json]` | Strip shell hooks, remove plugin & binary, stop verified proxy/MCP processes, preserve config/usage unless `--purge` |
| `agy-companion integration enable\|disable\|status [--shell <zsh\|bash\|fish>] [--rc-file <PATH>] [--binary <PATH>] [--follow-rc-symlink] [--config <CONFIG>] [--json]` | Manage macOS/Linux login-shell Dock/Launcher integration under `integration.lock` |
| `agy-companion hook-env --ensure-running --print-port [--port <PORT>] [--config <CONFIG>] [--plugins-dir <DIR>]` | Fail-open login-shell helper ensuring daemon health and printing only the validated `u16` port |
| `agy-companion serve [--port <PORT>] [--config <CONFIG>] [--adopt-running] [--auto-enable-launcher] [--idle-shutdown-secs <SECS>] [--watch-pid <PID>] [--replace-stale]` | Run loopback proxy (`127.0.0.1:<port>`) or Sidecar Web UI standby (`--adopt-running`) |
| `agy-companion mcp [--config <CONFIG>]` | Run read-only stdio MCP server (`provider_status`) backed by the local proxy REST bridge |
| `agy-companion launch [--port <PORT>] [--config <CONFIG>] [--app <PATH>] [--print-env]` | Ensure proxy is running and launch Antigravity App in Hybrid Mode |
| `agy-companion doctor [--config <CONFIG>] [--port <PORT>] [--json]` | Check config/auth permissions, config schema, proxy `/health`, version/protocol skew, and env vars |
| `agy-companion models [--json] [--port <PORT>] [--config <CONFIG>]` | Print `customModelsConfig` JSON for `~/.gemini/antigravity-cli/settings.json` |
| `agy-companion --version` | Print the installed binary version |

## Troubleshooting

1. **Run diagnostics:** `agy-companion doctor` (or `agy-companion doctor --json`) verifies config/auth permissions, config validity, proxy `/health`, and version/protocol match.
2. **Check shell integration:** `agy-companion integration status`. On symlinked or read-only dotfiles (Nix, Home Manager, Stow), `integration` returns `state: "manual_required"` with a 1-line snippet (or opt in via `agy-companion integration enable --follow-rc-symlink`).
3. **Fix config & auth permissions (macOS/Linux):**
   ```bash
   chmod 600 ~/.config/agy-companion/config.json
   chmod 700 ~/.config/agy-companion/auth && chmod 600 ~/.config/agy-companion/auth/*.json
   ```
4. **Non-Gemini-3.8+/4+ `400` in an agent subshell:** Run `unset GOOGLE_GEMINI_BASE_URL` in that command to reach the Gemini API directly.
5. **Inspect proxy health & logs:** Probe `curl -s http://127.0.0.1:24141/health` and inspect `~/.local/share/agy-companion/proxy.log` or `~/.gemini/antigravity/sidecar_data/agy-companion/proxy/logs/`.
6. **Port changes & upgrades:** Changes to API keys (`auth/*.json`), `default_model`, and `enabled_models` hot-reload automatically. After changing `proxy.port` or re-enabling the proxy hook, quit and reopen Antigravity completely.

## Security & Privacy

- Proxy binds strictly to loopback (`127.0.0.1` / `localhost`); remote upstreams require `https://` (plaintext `http://` is allowed only for loopback, including Local Ollama).
- Credentials are stored strictly outside `config.json` in `0700`/`0600` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json` (Windows user-profile ACLs), never returned in plaintext by the Sidecar Web UI or MCP tools, and never written to logs or SQLite databases.
- Read-only MCP discovery/snapshot tokens live in `0600` runtime files, are strictly isolated from write tokens, and expose zero write/settings endpoints or prompt text (`C1`).
- Release binaries downloaded by `plugin/scripts/run-companion.sh` are verified against SHA-256 checksums before execution.
