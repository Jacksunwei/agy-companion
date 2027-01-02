<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/plugin/assets/logo.svg" width="88" height="88" alt="Antigravity Companion logo" />
</p>

<h1 align="center">Antigravity Companion</h1>

<p align="center">
  <strong>A lightweight, local Rust plugin that makes Google Antigravity (<code>agy</code>) go further — more models, longer quota runway, and live visibility from day one.</strong><br />
  Use your existing <strong>ChatGPT</strong> (OpenAI Codex) plan, <strong>Ollama Cloud</strong>, <strong>Local Ollama</strong>, <strong>OpenRouter</strong>, <strong>OpenCode Go</strong>, <strong>Gemini API</strong>, and <strong>Custom OpenAI-Compatible Endpoints</strong> (including a built-in <strong>DeepSeek</strong> preset) right inside Antigravity's native model picker alongside built-in models, stretch frontier quota with <code>/lead-worker</code> and live MCP quota checks (<code>provider_status</code>), and track context fill, prompt-cache hits, limits, and cost in real time.
</p>

<p align="center">
  <a href="https://x.com/jacksunwei"><img src="https://img.shields.io/badge/connect-%40jacksunwei-000000?logo=x&amp;logoColor=white" alt="Connect with @jacksunwei on X" /></a>
  <a href="https://www.npmjs.com/package/agy-companion"><img src="https://img.shields.io/npm/v/agy-companion.svg" alt="npm version" /></a>
  <a href="https://pypi.org/project/agy-companion/"><img src="https://img.shields.io/pypi/v/agy-companion.svg" alt="PyPI version" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush"><img src="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml/badge.svg?branch=main&amp;event=push" alt="CI status on main" /></a>
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="Platforms: macOS, Linux, Windows" />
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="#built-for-antigravity-safe-to-use">Safe to Use</a> ·
  <a href="#install">Install</a> ·
  <a href="#usage">Usage</a> ·
  <a href="#what-works-today">Features</a> ·
  <a href="#privacy--security">Security</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="#contributing">Contributing</a>
</p>

<p align="center">
  <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo.webp" width="840" alt="Animated walkthrough of Antigravity Companion: 10-second install, redesigned Subscriptions &amp; Pay-as-you-go Settings with Level-1 quotas, connecting ChatGPT Codex, OpenCode Go, Ollama Cloud &amp; Local, OpenRouter with ZDR, Gemini API, and DeepSeek &amp; Custom OpenAI-Compatible Endpoints, switching models in Antigravity's native picker, and tracking live context, cache hits, limits, and cost" />
</p>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>Sign in with ChatGPT</h3>
        <ul>
          <li>One-click browser OAuth</li>
          <li>Codex models in the native picker</li>
          <li>Live rate-limit tracking</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-1-chatgpt.webp" width="580" alt="Animated demo: opening OpenAI Codex under Subscriptions in Settings, signing in with ChatGPT via browser OAuth, viewing live Level-1 5h/weekly limits, reloading Antigravity with Command+R, and unlocking Codex models in the native model picker" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Connect OpenCode Go</h3>
        <ul>
          <li>Paste API key to connect</li>
          <li>Live synced model catalog</li>
          <li>5h / weekly / monthly limits</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-2-opencode-go.webp" width="580" alt="Animated demo: opening OpenCode Go under Subscriptions in Settings, pasting an API key, viewing live 5h/weekly/monthly limits in both detail and Level-1 overview, and unlocking OpenCode Go models in the native model picker" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Connect Ollama Cloud</h3>
        <ul>
          <li>Paste API key to connect</li>
          <li>4 curated models + Local toggle</li>
          <li>Live plan &amp; top-up balance</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-3-ollama.webp" width="580" alt="Animated demo: opening Ollama under Subscriptions in Settings, connecting an Ollama Cloud API key alongside the unified Local Ollama toggle, viewing balance and 4 default enabled models, and unlocking Ollama models in the native model picker" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Connect DeepSeek &amp; Custom Endpoints</h3>
        <ul>
          <li>One-click DeepSeek preset</li>
          <li>Live balance &amp; <code>/models</code> discovery</li>
          <li>Any OpenAI-compatible relay or local server</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/17006e7ea7dfc7493c296f6f28f152e29b4f087f/demo-10-deepseek-custom.webp" width="580" alt="Animated demo: opening the built-in DeepSeek preset under Pay-as-you-go in Settings, pasting an API key, viewing live balance and discovered models on Level 1, reloading Antigravity with Command+R, and unlocking DeepSeek Reasoner in the native model picker" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Delegate with <code>/lead-worker</code></h3>
        <ul>
          <li>Check live quotas before delegating</li>
          <li>Assign tasks to cost-effective models</li>
          <li>Spawn parallel Worker sessions</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-4-lead-worker.webp" width="580" alt="Animated demo: running the /lead-worker skill to check live provider quotas, assign UI and backend tasks to cost-effective models, and spawn two persistent Worker sessions in the sidebar" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Track nominal cost in Usage</h3>
        <ul>
          <li>7d / 30d nominal cost</li>
          <li>Prompt-cache cost savings</li>
          <li>Provider / Project / Model breakdown</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-5-usage.webp" width="580" alt="Animated demo: opening the Usage tab to inspect 7-day and 30-day nominal cost, cache savings, and Provider, Project, and Model breakdowns with highlighted cards" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Inspect token usage &amp; cache hits</h3>
        <ul>
          <li>7d / 30d total token volume</li>
          <li>Prompt-cache hit rate</li>
          <li>Per-model token breakdown</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/2e77a4b65c99e7dadefd3aba8fbe32808296b225/demo-6-tokens.webp" width="580" alt="Animated demo: switching to Token usage inside the Usage tab to inspect 7-day and 30-day token volume, 89% cache hits, and per-model token breakdown" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Use <code>agyc</code> in your terminal</h3>
        <ul>
          <li>Drop-in <code>agyc</code> wrapper for <code>agy</code></li>
          <li>Pick OpenCode Go models via <code>/model</code></li>
          <li>Zero shell RC edits</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/bdd541b8c8a2f65feb5b61cb7fca70627cb9a784/demo-7-agyc-cli.webp" width="580" alt="Animated demo: running agyc in the terminal, selecting DeepSeek V4.1 Flash (OpenCode Go) (High) with /model, and chatting over the shared local proxy with zero shell RC edits" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Launch Web UI with<br /><code>agyc --hub</code></h3>
        <ul>
          <li>Launch Antigravity Web UI in browser</li>
          <li>Native picker with OpenCode Go models</li>
          <li>Configure providers via<br /><code>agy-companion ui</code></li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/bdd541b8c8a2f65feb5b61cb7fca70627cb9a784/demo-8-agyc-hub.webp" width="580" alt="Animated demo: opening the agyc --hub browser Web UI, picking DeepSeek V4.1 Flash (OpenCode Go) High in the native model selector, and receiving a live response" />
      </td>
    </tr>
    <tr valign="middle">
      <td width="34%">
        <h3>Use <code>agyc</code> inside Orca</h3>
        <ul>
          <li>Set Antigravity Command to<br /><code>~/.local/bin/agyc</code></li>
          <li>Pick any model configured in<br /><code>agy-companion ui</code></li>
          <li>Shares local proxy across worktrees</li>
        </ul>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/a756cb729d3e23f81719d1c535ebce66645d325d/demo-9-orca-agyc.webp" width="580" alt="Animated demo: configuring Orca Settings -> Agents -> Antigravity to use ~/.local/bin/agyc, opening a fresh session, selecting DeepSeek V4.1 Flash (OpenCode Go), and streaming a live response" />
      </td>
    </tr>
  </tbody>
</table>

---

## Built for Antigravity, Safe to Use

- **Strictly validated Antigravity plugin** — Passes `agy plugin validate --strict` and integrates cleanly through Antigravity's plugin contract.
- **Brings subscriptions *in*, never extracts Antigravity *out*** — Routes your own accounts (ChatGPT, Ollama, OpenRouter, OpenCode Go, Gemini API, and custom OpenAI-compatible endpoints) into Antigravity's native picker. It **never** exposes, relays, or uses Google Antigravity's backend as an external model or API for other tools.
- **One-way by design** — Your accounts come in; Antigravity's models are never made available to other tools. See item 6 of [Antigravity's terms](https://antigravity.google/terms).

---

## Install

```bash
# One-command install (Node >= 18)
npx -y agy-companion@latest install

# Or install globally via npm
npm i -g agy-companion && agy-companion install

# Or via uv
uvx --refresh agy-companion install
```

> **Release channels:** Prebuilt binaries for macOS (`arm64`/`x64`), Linux (`x64`/`arm64`), and Windows (`x64`) are published via [GitHub Releases](https://github.com/Jacksunwei/agy-companion/releases), [npm](https://www.npmjs.com/package/agy-companion), and [PyPI](https://pypi.org/project/agy-companion/) on each `v*.*.*` tag (see [`docs/design/release-pipeline.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/release-pipeline.md)). To run from a local checkout instead, see [Build from Source](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md#build-from-source).

<details>
<summary>Upgrade, Uninstall, Full Purge &amp; Troubleshooting</summary>

- **Upgrade:** Antigravity Companion checks for updates hourly while running (including after laptop sleep/wake) and shows **Update Available** in the panel header for one-click upgrades on `npx`/`uvx` installs. Click **Check for updates** (or the version pill) to check anytime, toggle **Settings → Advanced → Auto-check for updates** to turn off hourly background checks while keeping manual checks available, or set `AGY_COMPANION_NO_UPDATE_CHECK=1` to disable all update checks. You can also upgrade from the terminal with `npx -y agy-companion@latest install` or `uvx --refresh agy-companion install`.
- **Uninstall (keeps your config and usage history):**
  ```bash
  npx -y agy-companion@latest uninstall
  # or, if already on $PATH:
  agy-companion uninstall
  ```
- **Full purge (also removes config, credentials, usage history, and logs):**
  ```bash
  npx -y agy-companion@latest uninstall --purge
  ```
- **One-shot launch (without shell hook):** `agy-companion launch`
- **Antigravity CLI & `agy --hub` (`agyc`):** Run `agyc`, `agyc --hub`, or `agyc -p "..."` (installed without touching `.bashrc`/`.zshrc`) to share the `:24141` proxy with Desktop App, or run `agy-companion ui` to open the standalone browser dashboard (`--no-open` / SSH prints `ssh -L` forwarding steps).
- **Diagnostics:** `agy-companion doctor`

See [`docs/design/dock-launcher-and-install.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/dock-launcher-and-install.md) and [`plugin/README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/README.md) for lifecycle details and troubleshooting.

</details>

---

## Usage

1. **Restart Antigravity** — Quit completely (`Cmd+Q` on macOS) and reopen it so the local plugin sidecar loads (on Windows, launch **Antigravity (Companion)** from the Start Menu). For terminal workflows, run `agyc` / `agyc --hub` directly and manage providers via `agy-companion ui`.
2. **Open the panel** — Click **Page menu → Plugins → Antigravity Companion** (or open **Plugins** in the left sidebar), or run `agy-companion ui` in a browser.
3. **Connect a provider** — Sign in with **ChatGPT**, paste an API key for **OpenCode Go**, **Ollama Cloud**, **OpenRouter**, or **Gemini API**, toggle **Ollama Local** (no key), or add any **Custom OpenAI-Compatible Endpoint** (such as the built-in **DeepSeek** preset, custom relays/gateways, or keyless local servers). Built-in Antigravity models are tracked automatically in **Monitor** & **Usage**.
4. **Reload & pick a model** — Press `⌘R` (`Ctrl+R` on Linux/Windows) to refresh the model picker, choose any enabled model, or run `/lead-worker` to delegate coding/test loops to parallel Worker sessions.

---

## What Works Today

| Feature / Provider | Setup | What You Get |
| --- | --- | --- |
| **Built-in Antigravity Models** | Automatic (zero setup) | Existing Antigravity models + live **Monitor** & **Usage** tracking |
| **ChatGPT (OpenAI Codex)** | One-click ChatGPT sign-in | `GPT-6.3 Astra`, `GPT-6.2 Sol`, `GPT-6.1 Terra`, `GPT-6 Luna` (`Low`–`XHigh`) + 5h / weekly limits |
| **OpenCode Go** | Paste API key | Live subscription catalog (DeepSeek, GLM, Kimi, Qwen, Claude Haiku, and more), prompt caching, 5h / weekly / monthly limits |
| **Ollama Cloud** | Paste API key | 12 curated models (4 enabled by default), thinking controls, list prices, included & top-up balance |
| **OpenRouter** | Paste API key | 8 curated frontier models + live coding search (`Vision`, `ZDR`, `:free`), live pricing, optional **ZDR** enforcement |
| **Gemini API** | Paste API key | `Gemini 4 Carbon`, `4 Neon`, `Helium`, `4 Hydrogen`, `4 Argon`, `3.8 Flash` with cache-preserving normalization |
| **Local Ollama** | Local daemon (no key) | Live discovery of local models, thinking controls, optional `num_ctx`, `$0.00` cost |
| **Custom OpenAI Endpoints** | Preset (**DeepSeek**) or base URL + optional key | Connect DeepSeek, relays/gateways (`/v1`, `/v3`, `/v4`, etc.), or keyless loopback servers via `/models` discovery or manual model IDs |
| **`/lead-worker` & `provider_status` MCP** | Bundled skill + MCP | Live quota / balance checks before dispatching parallel Worker sessions |

<details>
<summary>Model catalog &amp; protocol details</summary>

The curated Ollama Cloud catalog is **DeepSeek V4 Pro**, **DeepSeek V4.1 Flash**, **Gemma 4 31B**, **GLM-5.3**, **GLM-5.3 Flash**, **GPT-OSS 120B**, **Hy4**, **Kimi K3.1 Pro**, **MiMo V2.6 Pro**, **MiniMax M3.1 Flash**, **Mistral Large 4**, and **Muse Spark Open** — four enabled by default. In the picker each appears with an `(Ollama)` suffix. Each entry carries its publisher, context window, the thinking-effort levels that model actually supports (for example `low`/`medium`/`high`/`max`, or an on/off thinking toggle), and a list-price rate card in its tooltip so you can see cost per 1M tokens before you pick it.

OpenCode Go models are listed straight from OpenCode's public model catalog and refreshed every few hours, so new models show up without a companion update. They appear with an `(OpenCode Go)` suffix; **Kimi K3.1 Pro** and **DeepSeek V4.1 Flash** are enabled by default, and you can switch on any other model in **Settings**. OpenCode Go models are served over OpenAI Chat Completions, OpenAI Responses, and the Anthropic Messages API alike — including Messages-only models such as **Claude Haiku 5.5**, **Qwen4 Max**, and **MiniMax-M3** — with prompt caching on supported models and cache-write tokens tracked in Monitor and Usage & Costs, so cached turns are priced accurately instead of being folded into the plain input rate.

Local Ollama models are discovered live from your local Ollama daemon at `http://127.0.0.1:11434` (no API key required) or a remote `https://` Ollama host. They appear with an `(Ollama Local)` suffix in the picker — including thinking controls, structured JSON output support, and an optional `num_ctx` context override — and track tokens in Monitor and Usage & Costs at `$0.00`, independently alongside Ollama Cloud.

Custom OpenAI-compatible endpoints let you connect any `/chat/completions` provider or relay (using `https://` remotely, or keyless `http://` on `127.0.0.1`/`localhost` for vLLM, LM Studio, llama.cpp, or LiteLLM) alongside a one-click **DeepSeek** preset (`api.deepseek.com/v1` with multi-turn `reasoning_content` support for DeepSeek Reasoner tool calls). Base URLs automatically append `/v1` when no path is given while preserving custom versioned prefixes (`/api/v3`, `/api/paas/v4`, `/v1beta/openai`), discover chat models from `GET /models` with search filtering, and fall back smoothly to manual model IDs when `/models` is unavailable. Enabled models appear in the picker with your endpoint's name (`<model> (<Endpoint Name>)`) and track tokens per endpoint in Monitor and Usage & Costs.

</details>

---

## Privacy & Security

- **Local-only sidecar** — Binds `127.0.0.1` only with no cloud middleman; requests go straight to your configured providers.
- **Owner-only credentials** — API keys and tokens live in separate `0600` local files outside your main config.
- **Zero prompt/response retention** — Local usage logs record only token counts, model/provider attribution, and latency — never prompt or completion text. See [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md).

<details>
<summary>Local Ollama privacy boundary</summary>

When chatting with an `(Ollama Local)` model, every prompt, tool call, and completion stays on `127.0.0.1` (`Antigravity → agy-companion → Local Ollama`) with zero content retention in Companion. In Antigravity Desktop, Companion merges model-picker metadata into `/v1internal:fetchAvailableModels` and passes other host calls through; Antigravity itself may still make direct network calls (auth, telemetry, built-in helpers). For strict air-gapped isolation, pair `agy` CLI (`agy-companion models --json` + `GOOGLE_GEMINI_BASE_URL`) with OS-level network isolation.

</details>

---

## FAQ

### Does it replace my built-in Google Antigravity plan?

No. Your built-in Antigravity models stay untouched — you choose per turn whether to use a built-in model or one of your connected external subscriptions.

### Does usage tracking work for built-in models before I connect any external account?

Yes. **Monitor** tracks live context fill, prompt-cache hits, and sub-agent trees automatically from day one, and **Usage** stores local SQLite history across `Today`, `7 days`, and `30 days` with cache savings and per-model / project breakdowns.

### Why don't newly enabled models appear in the picker immediately?

Press `⌘R` (`Ctrl+R` on Linux/Windows) to reload Antigravity so it refreshes its cached model picker list.

---

## Contributing

Contributions are welcome — especially new provider adapters (preset templates for popular OpenAI-compatible providers, custom Anthropic Messages endpoints, Microsoft Copilot), UX improvements, and platform polish. OpenRouter and Custom Endpoints (built on our reusable `ChatCompletionAdapter`) and Ollama Cloud / Local are good references for what a new provider needs. See [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md) for setup, architecture, and development guidelines, or open a [Provider Adapter proposal](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml).

---

## Finding Antigravity Companion useful?

[**★ Star the repo**](https://github.com/Jacksunwei/agy-companion) to keep up with releases and help others discover it, and connect with me on X ([`@jacksunwei`](https://x.com/jacksunwei)) to share feedback, ideas, or Antigravity workflows.

---

## License

Licensed under the [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE).
