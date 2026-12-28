---
name: companion
description: Open Antigravity Companion (Monitor, Usage, Settings) in Desktop, agy --hub, or standalone browser UI (`agy-companion ui`), run `agyc` / `agyc --hub`, configure providers and quotas, generate `customModelsConfig` with `models`, and diagnose setup with `doctor`.
---

# Antigravity Companion (`agy-companion`)

Use this skill when the user wants to open the Antigravity Companion panel (**Monitor**, **Usage**, and **Settings**), install or uninstall the plugin, configure **Google AI Studio**, **OpenAI Codex**, **Ollama Cloud**, **Local Ollama**, **OpenRouter**, or **OpenCode Go** providers, inspect live context/cache or multi-day usage and quotas, generate `customModelsConfig` for `agy` CLI, or troubleshoot setup with `agy-companion doctor`.

- **Cross-session Lead–Worker collaboration:** Use `/lead-worker` (`plugin/skills/lead-worker/SKILL.md`, paired with `/worker` at `plugin/skills/worker/SKILL.md`) to pair a frontier Lead session with a cheaper/faster Worker session to save frontier quota and tokens with structured task/evidence handoffs and independent read-only review.

## 1. Open Antigravity Companion (3-Tab Sidecar Web UI)

Open the bundled Sidecar Web UI in Antigravity's auxiliary pane with `[Antigravity Companion](sidecar://agy-companion/proxy/)` (or from **Plugins → Antigravity Companion**). It renders a full-width, single-column 3-tab interface that automatically lands on **Monitor** once Antigravity telemetry or any provider is active, and on **Settings** on Day-0 before setup.

- **Monitor** — live active-session dashboard with two-scope SQLite-backed tracking:
  - **Provider usage limits:** Compact 5-hour, weekly, and monthly quota windows (plus OpenRouter credit cap and spend) for enabled providers directly on Monitor, kept in sync with Settings.
  - **Main session card:** Provider badge, active model, sub-agent label (`Sub-agent of <root>`) when focused on a child thread, live latest-prompt context/cache bar, call health dot strip (cache hits vs. cold prompts/breaks), 3 metric tiles (`Session cache`, `Input`, `Output`), and main-thread estimated list price.
  - **Overall usage card:** Whole-tree rollup (`main + sub-agents`) broken down by model.
  - **Day-0 built-in tracking:** Built-in Antigravity models are tracked passively from Day-0 with zero external API keys required (idle states never nag for a key).
- **Usage** (**Usage & Costs**) — historical local SQLite analytics (`usage.db`):
  - Filter by **`Today`** | **`7 days`** | **`30 days`** and toggle **`$`** | **`Tokens`**.
  - Displays hero total + estimated cache savings, stacked daily/hourly chart with sparse 1D/30D value labels, and **`Provider`** | **`Project`** | **`Model`** breakdowns.
- **Settings** — subscription quotas, multi-provider model configuration, and advanced controls:
  - **Antigravity subscription quota card:** Displays your active plan tier and 5-hour / weekly quota limits when signed in to Antigravity.
  - **Google AI Studio (`auth/gemini.json`):** Paste a write-only key (**`Get API key ↗`** at `https://aistudio.google.com/api-keys`), **Save**, **Test**, or **Clear**, and toggle **`Enabled models`** chips:
    - Default ON: **`4 Neon`** (`gemini-4-neon`), **`Helium`** (`gemini-helium`).
    - Optional OFF: **`4 Carbon`** (`gemini-4-carbon`), **`4 Hydrogen`** (`gemini-4-hydrogen`), **`4 Argon`** (`gemini-4-argon`), **`3.8 Flash`** (`gemini-3.8-flash`).
  - **OpenAI Codex (`auth/codex.json`):** One-click **`Sign in with ChatGPT ↗`** OAuth (with inline callback fallback), **Test**, **Sign out**, live **5-hour / Weekly** quota bars, and **`Enabled models`**:
    - Default ON: **`6.3 Astra`** (`gpt-6.3-astra`), **`6.2 Sol`** (`gpt-6.2-sol`).
    - Optional OFF: **`6.1 Terra`** (`gpt-6.1-terra`), **`6 Luna`** (`gpt-6-luna`).
  - **Ollama Cloud (`auth/ollama.json`):** Write-only API key (**Save** / **Test** / **Clear**), live **Included allowance** & **Credit balance** cards, and 12 curated **`Enabled models`**:
    - Default ON: **`DeepSeek V4.1 Flash`** (`deepseek-v4.1-flash`), **`Gemma 4 31B`** (`gemma4:31b`), **`GLM-5.3`** (`glm-5.3`), **`Kimi K3.1 Pro`** (`kimi-k3.1-pro`).
    - Optional OFF: `DeepSeek V4 Pro`, `GLM-5.3 Flash`, `GPT-OSS 120B`, `Hy4`, `MiMo V2.6 Pro`, `MiniMax M3.1 Flash`, `Mistral Large 4`, `Muse Spark`.
  - **OpenRouter (`auth/openrouter.json`):** Write-only API key (**Save** / **Test** / **Clear**), live **Spend & credit limit** tiles, **Zero Data Retention (ZDR)** toggle, 8 curated frontier models (6 default ON incl. **`DeepSeek V4.1 Flash`** as canonical `deepseek-v4.1-flash` + 2 optional), and live inline search across coding-ready, `Vision`, `ZDR`, and `:free` models.
  - **OpenCode Go (`auth/opencode-go.json`):** Write-only API key (**Save** / **Test** / **Replace** / **Clear**), live **5-hour / Weekly / Monthly** usage-limit tiles, and **`Enabled models`** chips for every chat model in the live OpenCode Go catalog (`GET https://opencode.ai/inference/go/v1/models`, refreshed every 6 hours):
    - Default ON: **`Kimi K3.1 Pro`** (`kimi-k3.1-pro`), **`DeepSeek V4.1 Flash`** (`deepseek-v4.1-flash`).
    - Picker routing slugs are namespaced per provider (`ollama--`, `olocal--`, `or--`, `ocgo--`) so `deepseek-v4.1-flash` never collides across providers; at request time the proxy resolves `"deepseek-v4.1-flash"` to each provider's latest checkpoint (`deepseek-v4.1-flash:1214` on Ollama, `deepseek/deepseek-v4.1-flash-1214` on OpenRouter, `deepseek-v4.1-flash` on OpenCode Go) and records the concrete upstream version in `usage.db` while displaying suffix-free `DeepSeek V4.1 Flash` in the panel.
  - **Ollama Local (keyless):** Toggle **Settings → Ollama Local** on to connect a local Ollama daemon (`http://127.0.0.1:11434`, no API key) or a remote `https://` Ollama host independently alongside Ollama Cloud. Discovers installed chat models live via `/api/tags` + `/api/show` (excluding embedding-only models), exposes thinking controls, structured JSON output, and an optional `num_ctx` context override, and attributes tokens at `$0.00`.
  - **0-models pause:** Unchecking every model on any provider pauses injection non-destructively with a one-click **`Restore defaults`** button.
  - **Advanced** *(collapsed by default)*:
    - **`Antigravity plan`**: `Auto` (automatic Personal vs. Organization detection) / `Personal` / `Organization`.
    - **`Auto-check for updates`**: Live toggle for background update checks.
    - **`Local proxy`** *(Unix only; hidden on Windows)*: Status badge and **`Disable proxy`** / **`Re-enable proxy`** control.
- **Pinned Header & Footer:**
  - Header version pill opens **`What's New`** and **Check for updates** (with a contextual **`Update`** pill when a newer release is ready).
  - Footer shows the **`Live`** status pill (opening a **Proxy health** popover with address, plan, version, memory, and diagnostics) alongside a quiet `XX MB RAM` readout.
- **Never ask for plaintext API keys in chat** when the panel is open. Direct the user to paste keys in **Settings** (or export `GEMINI_API_KEY` for CLI workflows).

## 2. Install, Proxy Hook & `agy` CLI

- **Install or upgrade (macOS, Linux & Windows):**
  ```bash
  npx -y agy-companion@latest install
  ```
  Alternatives: `npm i -g agy-companion && agy-companion install` or `uvx --refresh agy-companion install`.
- **Uninstall:**
  ```bash
  npx -y agy-companion@latest uninstall [--purge]
  ```
  Default keeps `config.json`, `auth/`, and usage/quota databases; `--purge` removes all companion data without ever touching `~/.gemini/config/config.json`.
- **First-run local proxy hook & reopening Antigravity:**
  - On macOS/Linux, the sidecar auto-enables the login-shell hook once on first run (`~/.zlogin`, `~/.profile` / existing Bash login profile, or `fish/conf.d/agy-companion.fish`) while isolating MCP servers and integrated terminals. Explicit opt-outs (`Disable proxy`, `install --no-launcher-hook`, `integration disable`) are always respected.
  - On Windows, `install` writes direct-`.exe` manifests and creates the Start Menu shortcut **`Antigravity (Companion)`**.
  - After installing or re-enabling the proxy hook, quit and reopen Antigravity completely (**macOS:** `⌘Q` and reopen; **Linux:** quit and reopen; **Windows:** close and launch **Antigravity (Companion)** from the Start Menu), or run `agy-companion launch` directly.
- **Antigravity CLI (`agy`) & `agy --hub` Hybrid Mode:**
  - **Recommended (`agyc`):** `install` creates `~/.local/bin/agyc` (Unix symlink) or `<LOCALAPPDATA>\agy-companion\bin\agyc.exe` (Windows NTFS hardlink) without modifying `.bashrc`, `.zshrc`, or PowerShell profiles. Run `agyc`, `agyc --hub`, or `agyc -p "..."` (or `agy-companion launch --cli -- ...`) to auto-start/reuse the shared `:24141` proxy, register the CLI PID in `WatchRegistry`, inject `CLOUD_CODE_URL` + `GOOGLE_GEMINI_BASE_URL`, and exec `agy`. Stock `agy` stays untouched.
  - **Standalone dashboard (`agy-companion ui`):** Opens the full **Monitor | Usage | Settings** UI in a local browser tab over isolated `127.0.0.1` auth (`?code=` exchanged into an `HttpOnly; SameSite=Strict` cookie); pass `--port <P> --no-open` (or run over SSH) for `ssh -L` forwarding guidance, or `--detach` for background idle shutdown.
  - **Manual settings (`models`):** Run `agy-companion models --json` (optionally `--port <PORT>` or `--config <CONFIG>`) to print ready-to-paste `customModelsConfig` JSON for `~/.gemini/antigravity-cli/settings.json` (Gemini + Ollama Cloud, Local Ollama, OpenRouter, and OpenCode Go models). When `modelProvider` is `"gemini"`, `agy` CLI requires `GEMINI_API_KEY` to be non-empty in the shell environment; if an API key is already saved in **Settings**, the proxy authenticates upstream with your saved key.

## 3. Essential CLI Commands & Troubleshooting

| Command | Purpose |
| --- | --- |
| `npx -y agy-companion@latest install` | Install or upgrade plugin bundle, native binary, `agyc` launcher, proxy hook, and daemon |
| `npx -y agy-companion@latest uninstall [--purge]` | Remove hooks, plugin, `agyc` launcher, binary, and daemon (`--purge` also deletes config, `auth/`, DBs, and `sidecar_data/`) |
| `agyc [args...]` / `agyc --hub` | Launch `agy` CLI or `agy --hub` in Hybrid Mode sharing the `:24141` proxy |
| `agy-companion ui [--port P] [--no-open] [--detach]` | Open the standalone browser dashboard (`ssh -L` guidance printed when `--no-open` or SSH) |
| `agy-companion doctor [--json]` | Validate config permissions, schema, proxy `/health`, CLI/Hybrid Mode readiness, and active watch clients |
| `agy-companion models --json` | Print `customModelsConfig` JSON for `~/.gemini/antigravity-cli/settings.json` |
| `agy-companion integration status` | Inspect macOS/Linux login-shell hook state (`enable` / `disable` / `status`) |
| `agy-companion launch [--cli -- ...]` | Ensure local proxy is healthy and launch Antigravity App or `agy` CLI in Hybrid Mode |

- **Config & data locations:**
  - **Config & `auth/`:** `~/.config/agy-companion/` on macOS/Linux (`$XDG_CONFIG_HOME/agy-companion/`) or `%APPDATA%\agy-companion\` on Windows (`config.json` + `0700`/`0600` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json`; keyless Ollama Local settings live in `config.json`).
  - **Usage, quotas & daemon state:** `~/.local/share/agy-companion/` on macOS/Linux (`$XDG_DATA_HOME/agy-companion/`) or `%LOCALAPPDATA%\agy-companion\` on Windows (`usage/usage.db`, `usage/codex-quota.db`, `usage/ollama-quota.db`, `usage/openrouter-quota.db`, `proxy.log`, `proxy.pid`, `env.sh`).
- **Quick troubleshooting:**
  1. Run `agy-companion doctor` and `agy-companion integration status`.
  2. On symlinked/read-only dotfiles (Nix, Home Manager, Stow), `integration` returns `state: "manual_required"` with a 1-line snippet (or opt in with `agy-companion integration enable --follow-rc-symlink`).
  3. On Unix permission warnings, run `chmod 600 ~/.config/agy-companion/config.json` and `chmod 700 ~/.config/agy-companion/auth && chmod 600 ~/.config/agy-companion/auth/*.json`.
  4. If a non-Gemini-3.8+/4+ tool call inside an agent subshell returns `400`, run `unset GOOGLE_GEMINI_BASE_URL` in that command to reach the Gemini API directly.
