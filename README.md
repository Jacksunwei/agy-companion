<p align="center">
  <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/plugin/assets/logo.svg" width="88" height="88" alt="Antigravity Companion logo" />
</p>

<h1 align="center">Antigravity Companion</h1>

<p align="center">
  <strong>A lightweight, local Rust plugin that makes Google Antigravity (<code>agy</code>) go further — more models, longer quota runway, and live visibility from day one.</strong><br />
  Use your existing <strong>ChatGPT</strong> (OpenAI Codex) plan, <strong>Ollama Cloud</strong>, <strong>Local Ollama</strong>, <strong>OpenRouter</strong>, <strong>OpenCode Go</strong>, and <strong>Gemini API</strong> right inside Antigravity's native model picker alongside built-in models, stretch frontier quota with <code>/lead-worker</code> and live MCP quota checks (<code>provider_status</code>), and track context fill, prompt-cache hits, limits, and cost in real time.
</p>

<p align="center">
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/stargazers"><img src="https://img.shields.io/github/stars/Jacksunwei/agy-companion.svg" alt="GitHub stars" /></a>
  <a href="https://www.npmjs.com/package/agy-companion"><img src="https://img.shields.io/npm/v/agy-companion.svg" alt="npm version" /></a>
  <a href="https://pypi.org/project/agy-companion/"><img src="https://img.shields.io/pypi/v/agy-companion.svg" alt="PyPI version" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024%20%7C%20forbid%28unsafe__code%29-orange.svg" alt="Rust 2024 forbid(unsafe_code)" /></a>
  <img src="https://img.shields.io/badge/binary-one%20static%20native%20executable-orange.svg" alt="One static native executable" />
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg" alt="Platforms: macOS, Linux, Windows" />
  <a href="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush"><img src="https://github.com/Jacksunwei/agy-companion/actions/workflows/ci.yml/badge.svg?branch=main&amp;event=push" alt="CI status on main" /></a>
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md"><img src="https://img.shields.io/badge/PRs-welcome-brightgreen.svg" alt="PRs Welcome" /></a>
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="https://github.com/Jacksunwei/agy-companion/blob/main/README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="#why-antigravity-companion">Why</a> ·
  <a href="#what-works-today">Providers</a> ·
  <a href="#install">Install</a> ·
  <a href="#usage">Usage</a> ·
  <a href="#privacy--security">Security</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="#contributing">Contributing</a>
</p>

<p align="center">
  <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/cbd78c3233375ed4df5ef4547b96543a86e3a0dc/demo.webp" width="840" alt="Animated walkthrough of Antigravity Companion v1.0.0: 10-second install, connecting Gemini API, ChatGPT Codex, Ollama Cloud, Local Ollama, OpenCode Go, and OpenRouter with ZDR, switching models in Antigravity's native picker, and watching live context, limits, prompt-cache, and cost tracking" />
</p>

<table>
  <tbody>
    <tr valign="middle">
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-1-chatgpt.webp" width="580" alt="Animated demo: signing in with ChatGPT (OpenAI Codex) via browser OAuth, reloading Antigravity with Command+R, and unlocking Codex models in the native model picker" />
      </td>
      <td width="34%">
        <h3>Sign in with ChatGPT (OpenAI Codex)</h3>
        <p>One-click browser OAuth sign-in, live 5h/weekly usage limits, <code>⌘R</code> reload, and Codex models (<code>GPT-6.3 Astra</code>, <code>GPT-6.2 Sol</code>) right inside Antigravity's native picker.</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>Connect OpenCode Go</h3>
        <p>Paste your OpenCode Go API key to pull the live catalog (<code>DeepSeek V4.1 Flash</code>, <code>Kimi K3.1 Pro</code>, and more), monitor 5h/weekly/monthly limits, and unlock models after <code>⌘R</code>.</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-2-opencode-go.webp" width="580" alt="Animated demo: connecting an OpenCode Go API key in Settings, verifying 5h/weekly/monthly usage limits, reloading Antigravity with Command+R, and unlocking OpenCode Go models in the native model picker" />
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-3-ollama.webp" width="580" alt="Animated demo: connecting an Ollama Cloud API key in Settings, viewing balance and 4 default enabled models, reloading Antigravity with Command+R, and unlocking all 4 Ollama Cloud models in the native model picker" />
      </td>
      <td width="34%">
        <h3>Connect Ollama Cloud</h3>
        <p>Paste your Ollama API key to check included allowance &amp; top-up balance, enable 4 curated models out of the box (<code>DeepSeek V4.1 Flash</code>, <code>Gemma 4 31B</code>, <code>GLM-5.3</code>, <code>Kimi K3.1 Pro</code>), and unlock them in the picker.</p>
      </td>
    </tr>
  </tbody>
</table>

<table>
  <tbody>
    <tr valign="middle">
      <td width="34%">
        <h3>Delegate with <code>/lead-worker</code></h3>
        <p>One <code>/lead-worker</code> prompt checks live provider quotas via <code>provider_status</code>, assigns UI and backend work to cost-effective models, and spawns two persistent Worker sessions in the sidebar.</p>
      </td>
      <td width="66%">
        <img src="https://gist.githubusercontent.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb/raw/c00aa482e9cf5ab7ce9bcdf1034ecc6f3fd95637/demo-4-lead-worker.webp" width="580" alt="Animated demo: running the /lead-worker skill to check live provider quotas, assign UI and backend tasks to cost-effective models, and spawn two persistent Worker sessions in the sidebar" />
      </td>
    </tr>
  </tbody>
</table>

---

## Why Antigravity Companion?

- **One model picker for every subscription** — Your **ChatGPT** plan, **Ollama Cloud** account, local **Ollama** models, **OpenRouter** key, **OpenCode Go** subscription, and **Gemini API** key appear in Antigravity's native model picker, right beside the built-in Antigravity models. Switch between them mid-project instead of leaving your editor. *(Microsoft Copilot and other OpenAI-compatible endpoints are next.)*
- **Tiny and fast by construction** — One static Rust executable, with the entire side-panel UI compiled into the binary. Nothing else to install — no Node, Python, or Electron at runtime. It starts with Antigravity and answers on loopback.
- **Cache-preserving Gemini & direct adapters** — Gemini API requests use deterministic canonical normalization and isolated thought signatures (with a zero-copy streaming fast-path when no signature is attached), so implicit prompt caching keeps working across turns and cache discounts still apply. Connected third-party models are translated in one hop and metered for input, cached, and output tokens.
- **Live context, cache, and spend** — A native **Monitor | Usage | Settings** panel shows context-window fill, prompt-cache savings, per-model breakdowns, and daily/monthly cost. It records traffic for built-in Antigravity models even before you connect an account.
- **No middleman** — Requests go straight from your machine to the provider you configured, through a local plugin sidecar that binds `127.0.0.1` only. Credentials stay in local owner-only files.
- **Save frontier quota with `/lead-worker` & live MCP quota status** — Use the bundled [`lead-worker`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/skills/lead-worker/SKILL.md) skill (paired with [`worker`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/skills/worker/SKILL.md)) and read-only MCP server (`agy-companion_mcp` exposing `provider_status`) so Lead sessions check live readiness, quota windows, credit balances, reset times, and cooldowns before delegating coding and test loops to fast, low-cost Workers.

---

## How it works

Antigravity speaks the Gemini API. Antigravity Companion runs as a local Antigravity plugin sidecar on loopback: Gemini API traffic runs through a deterministic canonical Gemini dialect with isolated thought signatures and a zero-copy streaming fast-path (preserving implicit prompt caching), while OpenAI Codex, Ollama Cloud, Local Ollama, OpenRouter, and OpenCode Go turns are translated in one hop. The same stream feeds the side panel, which is how model picker entries, token usage, prompt-cache hits, and cost stay in sync. One Rust process, one loopback port, no cloud service in the middle.

---

## What Works Today

| Provider | How You Connect | Models You Unlock | Status |
| --- | --- | --- | --- |
| **Built-in Antigravity Models** | Automatic (zero setup) | All your existing Antigravity models + live **Monitor** & **Usage** tracking | **Ready** |
| **ChatGPT (OpenAI Codex)** | One-click ChatGPT sign-in | `GPT-6.3 Astra`, `GPT-6.2 Sol`, `GPT-6.1 Terra`, `GPT-6 Luna` (`Low`–`XHigh` reasoning) | **Ready** |
| **Ollama Cloud** | Paste your Ollama API key | 12 curated models with context windows and list prices; most expose thinking-effort levels | **Ready** |
| **OpenRouter** | Paste your OpenRouter API key | 8 curated frontier models + live coding-ready search (`Vision`, `ZDR`, `:free`) with live pricing and optional **Zero Data Retention (ZDR)** enforcement | **Ready** |
| **OpenCode Go** | Paste your OpenCode Go API key | Every chat model your subscription serves (live catalog: DeepSeek, GLM, Kimi, Qwen, Grok, and more) over Chat Completions, Responses, and the Anthropic Messages API (with prompt caching and cache-write tracking), thinking-effort levels where offered, plus 5-hour / weekly / monthly usage limits | **Ready** |
| **Gemini API** | Paste your API key | `Gemini 4 Carbon`, `Gemini 4 Neon`, `Gemini Helium`, `Gemini 4 Hydrogen`, `Gemini 4 Argon`, `Gemini 3.8 Flash` | **Ready** |
| **Local Ollama** | Local daemon (`http://127.0.0.1:11434`, no API key) | Any chat model pulled in your local Ollama daemon (live discovery, thinking controls, optional `num_ctx`, `$0.00` cost) | **Ready** |
| **Microsoft Copilot** | Subscription | Copilot models directly inside Antigravity | **Coming Soon** — Contributors Welcome |
| **OpenAI-Compatible Endpoints** | Base URL + API key | vLLM, LM Studio, OpenAI API | **Coming Soon** — Contributors Welcome |

The curated Ollama Cloud catalog is **DeepSeek V4 Pro**, **DeepSeek V4.1 Flash**, **Gemma 4 31B**, **GLM-5.3**, **GLM-5.3 Flash**, **GPT-OSS 120B**, **Hy4**, **Kimi K3.1 Pro**, **MiMo V2.6 Pro**, **MiniMax M3.1 Flash**, **Mistral Large 4**, and **Muse Spark Open** — four enabled by default. In the picker each appears with an `(Ollama)` suffix. Each entry carries its publisher, context window, the thinking-effort levels that model actually supports (for example `low`/`medium`/`high`/`max`, or an on/off thinking toggle), and a list-price rate card in its tooltip so you can see cost per 1M tokens before you pick it.

OpenCode Go models are listed straight from OpenCode's public model catalog and refreshed every few hours, so new models show up without a companion update. They appear with an `(OpenCode Go)` suffix; **Kimi K3.1 Pro** and **DeepSeek V4.1 Flash** are enabled by default, and you can switch on any other model in **Settings**. OpenCode Go models are served over OpenAI Chat Completions, OpenAI Responses, and the Anthropic Messages API alike — including Messages-only models such as **Claude Haiku 5.5**, **Qwen4 Max**, and **MiniMax-M3** — with prompt caching on supported models and cache-write tokens tracked in Monitor and Usage & Costs, so cached turns are priced accurately instead of being folded into the plain input rate.

Local Ollama models are discovered live from your local Ollama daemon at `http://127.0.0.1:11434` (no API key required) or a remote `https://` Ollama host. They appear with an `(Ollama Local)` suffix in the picker — including thinking controls, structured JSON output support, and an optional `num_ctx` context override — and track tokens in Monitor and Usage & Costs at `$0.00`, independently alongside Ollama Cloud.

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
- **Diagnostics:** `agy-companion doctor`

See [`docs/design/dock-launcher-and-install.md`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/design/dock-launcher-and-install.md) and [`plugin/README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/plugin/README.md) for lifecycle details and troubleshooting.

</details>

---

## Usage

1. **Open Antigravity** from your Dock, Spotlight, or launcher *(if it's already running, quit completely first — `Cmd+Q` on macOS — and reopen it; on Windows, launch **Antigravity (Companion)** from the Start Menu)*.
2. **Open the panel** — click the **page button** to open the page menu, then **Plugins → Antigravity Companion** (or open **Plugins** in the left sidebar for the full-page view). You can also just ask Antigravity: *"Open the Antigravity Companion settings panel"*.

   <p align="center">
     <img src="https://raw.githubusercontent.com/Jacksunwei/agy-companion/main/docs/assets/open-panel.png" width="420" alt="Antigravity page menu → Plugins → Antigravity Companion" />
     <br />
     <sub><strong>Open it from the page menu → Plugins → Antigravity Companion</strong></sub>
   </p>

3. **Connect your subscriptions** (or watch live **Monitor** & **Usage** stats for your built-in models right away):
   - **ChatGPT (OpenAI Codex):** Click **Sign in with ChatGPT** and pick the `GPT-6.x` models you want in your model picker. **Settings → OpenAI Codex** shows your remaining 5-hour and weekly usage and when each limit resets, when reported by Codex.
   - **Ollama Cloud:** Paste your [Ollama API key](https://ollama.com/settings/keys), click **Save**, then **Test** to confirm the connection. Toggle the curated models you want in your picker. The same card shows how much of your included usage allowance is left and when it resets, plus a purchased-credit balance only when your account has one.
   - **OpenRouter:** Paste your [OpenRouter API key](https://openrouter.ai/keys), click **Save**, then **Test**. Toggle curated frontier models or search OpenRouter's live catalog (`Coding-ready`, `Vision`, `ZDR`, `:free`) with live `$/1M` pricing, and optionally turn on **Zero Data Retention (ZDR)** to enforce zero-retention routing.
   - **OpenCode Go:** Paste your [OpenCode Go API key](https://opencode.ai/console/go), click **Save**, then **Test**. Toggle any model from the live OpenCode Go catalog (`Kimi K3.1 Pro` and `DeepSeek V4.1 Flash` are on by default) and monitor your 5-hour, weekly, and monthly usage limits in the card.
   - **Gemini API:** Paste your [Gemini API key](https://aistudio.google.com/api-keys) and click **Save** — your enabled Gemini models appear right alongside Antigravity's built-in models.
   - **Ollama Local:** Start Ollama locally (`ollama serve`), toggle **Settings → Ollama Local** on (no API key needed; defaults to `http://127.0.0.1:11434`, or point to a remote `https://` Ollama server), optionally set a context-window override (`num_ctx`), and enable any discovered local model to appear with an `(Ollama Local)` suffix.
4. **Pick a model and work** — open the model picker and choose any enabled plugin model, or switch back to a built-in Antigravity model mid-conversation. For large multi-step tasks, run `/lead-worker` to delegate implementation and test loops from a frontier Lead session to a fast Worker session while keeping independent audit control.

---

## Privacy & Security

Antigravity Companion runs strictly locally — the plugin sidecar binds `127.0.0.1` only and re-checks its bound address before serving. Provider API keys are stored outside your main config in owner-only files, local usage tracking records token counts, model and provider attribution, latency, and identifiers for correlating requests — never prompt or response text — and there is no companion cloud service between you and the provider. See [`SECURITY.md`](https://github.com/Jacksunwei/agy-companion/blob/main/SECURITY.md) for vulnerability reporting and security details.

> **Local Ollama privacy boundary:** When you chat with an `(Ollama Local)` model, every prompt, code snippet, tool call/output, and model completion stays strictly on `127.0.0.1` (`Antigravity → agy-companion → Local Ollama`) with zero content retention in Companion. Note that in Antigravity Desktop, Companion injects model-picker entries by merging into Google's model-catalog response (`/v1internal:fetchAvailableModels`, metadata only) and passes other host-initiated `/v1internal` calls through; Antigravity itself may also make direct non-proxied network calls (authentication, telemetry, or built-in helper calls). If you need strict air-gapped isolation, pair `agy` CLI (`agy-companion models --json` + `GOOGLE_GEMINI_BASE_URL`) with OS-level network isolation.

---

## FAQ

### How do I bring my own model or third-party AI subscription into Google Antigravity?

Antigravity Companion connects external **third-party AI subscriptions and API keys** directly inside Google Antigravity's native model picker, right next to your built-in Antigravity models. It is separate from Google's built-in Google AI Pro / Ultra plans and does not replace them — you choose per turn whether to run a built-in model or an external provider. Install it in about 10 seconds with `npx -y agy-companion@latest install` (or `uvx --refresh agy-companion install`), then reopen Antigravity.

### Can I use my ChatGPT Plus or Pro (OpenAI Codex) subscription in Google Antigravity?

Yes. Open **Plugins → Antigravity Companion → Settings**, click **Sign in with ChatGPT** to complete the local OAuth PKCE flow (`127.0.0.1`), and toggle the `GPT-6.x` Codex models (`GPT-6.3 Astra`, `GPT-6.2 Sol`, `GPT-6.1 Terra`, `GPT-6 Luna`) with `Low`–`XHigh` reasoning effort. The OpenAI Codex card also displays your remaining 5-hour and weekly quotas and reset times when reported.

### How do I use OpenRouter (including Zero Data Retention / ZDR) in Google Antigravity?

Create a key at [`openrouter.ai/keys`](https://openrouter.ai/keys), paste it into **Settings → OpenRouter**, and click **Save** then **Test**. You can enable curated frontier models or search OpenRouter's live catalog (`Coding-ready`, `All`, `Vision`, `ZDR`, `:free`) with live `$/1M` pricing and key spend/limit status. Turning on **Zero Data Retention (ZDR)** sends strict ZDR routing (`provider: { zdr: true, data_collection: "deny" }`) and fails closed (`404`) if no eligible ZDR endpoint is available.

### How do I connect Ollama Cloud or OpenCode Go in Google Antigravity?

- **Ollama Cloud:** Paste an API key from [`ollama.com/settings/keys`](https://ollama.com/settings/keys), click **Save** and **Test**, and enable any of the 12 curated `(Ollama)` models (including `DeepSeek V4.1 Flash`, `Gemma 4 31B`, `GLM-5.3`, and `Kimi K3.1 Pro`) with thinking-effort controls, rate tooltips, and included allowance / credit balance tracking.
- **Ollama Local:** Toggle **Settings → Ollama Local** on with your local Ollama daemon running at `http://127.0.0.1:11434` (or a remote `https://` Ollama endpoint) — no API key required. Companion discovers installed chat models live via `/api/tags` + `/api/show`, filters out embedding-only models, surfaces thinking controls and optional `num_ctx` overrides, and tracks local usage at `$0.00` independently alongside Ollama Cloud.
- **OpenCode Go:** Paste your API key from [`opencode.ai/console/go`](https://opencode.ai/console/go), click **Save** and **Test**, and pick models from the live catalog (refreshed every 6 hours). OpenCode Go routes across OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages APIs with prompt caching, `cache_write_tokens` accounting, and 5-hour / weekly / monthly usage limits.

### How does Antigravity Companion track token usage, prompt-cache hits, and costs?

Tracking works automatically from day one — including for **built-in Antigravity models** before you connect any external account. The **Monitor** tab shows live context-window fill, prompt-cache hit rates, call health dots, `Main session` list-price estimates, and `Overall usage` across sub-agent trees. The **Usage** tab aggregates local SQLite (`usage.db`) history over `Today`, `7 days`, and `30 days` with `$` / `Tokens` toggles, estimated cache savings, and `Provider` / `Project` / `Model` breakdowns.

### Does Antigravity Companion read or store my prompts or send traffic through a third-party cloud?

No. The Rust sidecar binds `127.0.0.1` loopback only and routes requests directly from your machine to the provider you configured — there is no companion cloud relay. Credentials live in owner-only (`0700`/`0600`) files under `auth/` outside Antigravity's `config.json`, and under Project Charter rule `C1`, Antigravity Companion never logs, caches, or persists prompts, responses, thinking text, or tool payloads.

---

## Contributing

Contributions are welcome — especially new provider adapters (generic OpenAI-compatible endpoints, Microsoft Copilot), UX improvements, and platform polish. OpenRouter (built on our reusable `ChatCompletionAdapter`) and Ollama Cloud / Local are good references for what a new provider needs. See [`CONTRIBUTING.md`](https://github.com/Jacksunwei/agy-companion/blob/main/CONTRIBUTING.md) for setup, architecture, and development guidelines, or open a [Provider Adapter proposal](https://github.com/Jacksunwei/agy-companion/issues/new?template=provider_adapter.yml).

---

<p align="center">
  <strong>Finding Antigravity Companion useful?</strong><br />
  <a href="https://github.com/Jacksunwei/agy-companion"><strong>★ Star the repo</strong></a> to follow future changes and releases.<br /><br />
  <a href="https://github.com/Jacksunwei/agy-companion/stargazers"><img src="https://img.shields.io/github/stars/Jacksunwei/agy-companion.svg?style=social" alt="Star Jacksunwei/agy-companion on GitHub" /></a>
</p>

---

## License

Licensed under the [Apache License 2.0](https://github.com/Jacksunwei/agy-companion/blob/main/LICENSE).
