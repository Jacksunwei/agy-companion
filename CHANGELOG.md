# Changelog

All notable changes to Antigravity Companion are documented in this file.

## [Unreleased]

## [1.4.1] - 2027-01-01

### Added
- **Broader `/models` metadata discovery for Custom Endpoints** — Model discovery now parses `modalities.input` (including `image/*` MIME types), `reasoning_levels`, `supported_reasoning_levels`, `default_reasoning_effort` / `default_reasoning_level`, and `limit.context` / `limit.output` via a deterministic fallback chain, so gateways such as Magpie and models.dev/OpenCode routers automatically expose thinking-effort submenus and image attachments in Antigravity ([#445](https://github.com/Jacksunwei/agy-companion/issues/445), [#446](https://github.com/Jacksunwei/agy-companion/pull/446)).

### Fixed
- **Settings Detail header & banner spacing** — Top status banners (such as *Model list updated*) no longer collide with the sticky `< Settings` detail header bar across narrow, default, and wide panel widths ([#447](https://github.com/Jacksunwei/agy-companion/pull/447)).
- **Windows usage database resilience** — Handled transient Windows `DELETE_PENDING` file locks cleanly when rotating or cleaning up local sidecar usage databases ([#444](https://github.com/Jacksunwei/agy-companion/pull/444)).

## [1.4.0] - 2027-01-01

A redesigned **Master → Detail Settings** experience organized into **Subscriptions** and **Pay-as-you-go**, with first-class **DeepSeek** placement and live **DeepSeek account balance** tracking.

### Added
- **Live DeepSeek account balance in Settings** — Displays your real-time DeepSeek balance (`$12.50` / `¥110.00`) right on the Pay-as-you-go row with a `Topped up` / `Granted` hover tooltip and a 3-column **Balance** strip (`Total`, `Topped up`, `Granted`) in DeepSeek Detail, backed by resilient stale-while-revalidate caching strictly scoped to official `deepseek.com` endpoints.

### Changed
- **Redesigned Settings Master → Detail layout & Level-1 quotas** — Replaced the long stacked Settings card list with a compact Master → Detail view featuring inline `4px` quota micro-bars on quota-bearing rows (Antigravity, OpenAI Codex, Ollama Cloud, OpenRouter, OpenCode Go), unified **Ollama** (Cloud + Local), dual-theme inline SVG provider logos, and keyboard-friendly Detail views (`Escape` / `Alt+ArrowLeft`).
- **Subscriptions & Pay-as-you-go organization with first-class DeepSeek** — Grouped Settings cleanly into **Subscriptions** (Antigravity, OpenAI Codex, OpenCode Go, Ollama) and **Pay-as-you-go** (Google AI Studio, OpenRouter, and promoted **DeepSeek** with one-click preset setup and deduplication from Custom Endpoints).

## [1.3.0] - 2026-12-31

Bring **Custom OpenAI-Compatible Endpoints** and a built-in **DeepSeek** preset into Antigravity — connect any `/chat/completions` API, relay, or keyless localhost gateway alongside built-in providers with live model discovery, configurable session headers, and zero-restart hot-reload.

### Added
- **Custom OpenAI-Compatible Endpoints & DeepSeek preset** — Add any `/chat/completions` provider, relay/gateway, or keyless local loopback server (`http://127.0.0.1` / `http://localhost`, remote endpoints require `https://`) in **Settings → Custom Endpoints**, or pick the built-in **DeepSeek** preset with multi-turn `reasoning_content` support for DeepSeek Reasoner tool calls. Base URLs preserve custom versioned paths (`/v1`, `/api/v3`, `/api/paas/v4`, `/v1beta/openai`), discover and search models via `GET /models` (including context window, max output tokens, image support, and reported reasoning effort levels), fall back smoothly to manual model IDs with optional display names when `/models` is unavailable, send a configurable `Session ID header` (`x-session-id` by default, blank to disable) for gateway prompt-cache stickiness, store optional API keys in isolated `0600` `auth/custom-<id>.json` files, hot-reload live without restarting the proxy, bypass system proxies for loopback URLs, and attribute Monitor and Usage & Costs per endpoint without guessing unrelated list prices ([#415](https://github.com/Jacksunwei/agy-companion/issues/415), [#362](https://github.com/Jacksunwei/agy-companion/issues/362)).

### Improved
- **Consistent Monitor & Usage base-model grouping** — Monitor and Usage now strip trailing thinking-effort (`Off` / `On` / `Minimal` / `Low` / `Medium` / `High` / `XHigh` / `Max`) and provider suffixes consistently across all built-in and custom providers while preserving model variant tags like `(TEE)`, `(free)`, and `~v1`.
- **Docs & demos** — Added the Orca `agyc` configuration guide and animated demos for `agyc`, `agyc --hub`, and Orca.

## [1.2.2] - 2026-12-28

### Fixed
- **`npx -y agy-companion@latest` command dispatch** — Separated the npm `agyc` wrapper into its own entrypoint (`bin/agyc.js`) so `npx -y agy-companion@latest install` and `--version` always run `agy-companion` instead of forwarding to `agyc`.

## [1.2.1] - 2026-12-28

Full **Antigravity CLI (`agy`) and Web UI (`agy --hub`)** support — use all your Companion models, providers, and live usage tracking from the terminal or browser with zero shell config edits.

### Added
- **Full Antigravity CLI (`agy`) & `--hub` support via `agyc`** — `agy-companion install` now installs the `agyc` command without modifying your `.bashrc`/`.zshrc` (so stock `agy` stays untouched). Run `agyc`, `agyc --hub`, or `agyc -p "..."` to unlock all your connected providers right inside Antigravity CLI and Web UI, sharing one background proxy seamlessly with the Antigravity Desktop app and shutting down cleanly when your last session exits. Running `agyc --hub` also prints a clear startup status banner with a quick tip for opening the dashboard.
- **Standalone browser dashboard (`agy-companion ui`)** — Because `agy` CLI and `agy --hub` do not support plugin sidecars yet, `agyc` users need a dedicated UI to manage providers and models. Run `agy-companion ui` to open Settings, Monitor, and Usage in your local browser (or over SSH port forwarding with `--no-open --port <port>`), defaulting to dark mode and the Settings tab so you can add providers, toggle models, and watch live session usage right away.
- **CLI project spend tracking & diagnostics** — Usage & Costs now attributes spend from your `agyc` / `agy --hub` sessions to their projects automatically, `agy-companion doctor` checks your CLI and proxy setup (including WSL warnings), and `agy-companion uninstall --purge` cleans up CLI sidecar data cleanly.

### Changed
- **Cleaner `install` and `uninstall` terminal output** — Redesigned with crisp, scannable formatting, `~`-shortened paths, and automatic plain-text fallback when `NO_COLOR` or `TERM=dumb` is set (`--json` output is unchanged).

### Fixed
- **OpenCode Go request compatibility** — Removed unsupported sampling parameters that could cause upstream request rejections.

## [1.1.0] - 2026-12-27

### Added
- **Configurable ChatGPT Codex context compaction window** — Signed-in Codex users can now choose a context compaction window in Settings: `258k` (**Recommended**, matching official Codex's default threshold before extended-context `>272k` usage tiers), `500k` (**Medium**), or `784k` (**Max**), with custom `64k`–`784k` config overrides supported. Changes apply immediately via zero-restart proxy hot-reload and automatically refresh Antigravity's model catalog on macOS and Linux.

## [1.0.1] - 2026-12-27

### Fixed
- **OpenAI reasoning token double-counting in Monitor & Usage** — Chat Completions and Responses models (Codex, OpenRouter, and OpenCode Go) no longer double-count reasoning tokens on top of output tokens in live Monitor stats or Usage & Costs spend. An automatic one-time migration corrects historical local usage records on upgrade.

## [1.0.0] - 2026-12-26

First stable `1.0` release of Antigravity Companion — connecting six providers (**ChatGPT Codex**, **Ollama Cloud**, **Local Ollama**, **OpenRouter**, **OpenCode Go**, and **Google AI Studio / Gemini API**) with live **Monitor | Usage | Settings** sidecar tracking, `/lead-worker` delegation, and read-only MCP quota tooling.

### Added
- **Read-only MCP server (`agy-companion_mcp`) & `provider_status` tool** — Bundled a read-only stdio MCP server and stateless local bridge so Antigravity agents and `/lead-worker` / swarm sessions can inspect live provider availability, quota windows, balances, reset times, and cooldown status before delegating work.
- **Fast model-picker refresh on Linux (`Ctrl+R`)** — Enabled fast LS catalog refresh and `Ctrl+R` reload guidance on Linux so newly enabled or toggled models appear without a full Antigravity restart.
- **OpenCode Go usage limits on Monitor** — OpenCode Go quota windows now appear alongside Antigravity, Codex, Ollama Cloud, and OpenRouter in the Monitor usage limits card, kept in sync with Settings.

### Changed
- **Resilient quota caching & unified Monitor stale states** — Unified in-memory stale-while-revalidate quota caching and hardened SQLite cache locking across Antigravity, Codex, Ollama Cloud, OpenRouter, and OpenCode Go so usage limits stay visible with clear stale/refresh indicators during transient upstream errors.

### Fixed
- **Legacy Codex `gpt-6.2-astra` config migration** — Saved Codex configurations referencing `gpt-6.2-astra` now migrate automatically to `gpt-6.3-astra`.

## [0.5.7] - 2026-12-22

### Fixed
- **OpenCode Go thinking-effort variants & defaults** — OpenCode Go models now expose the full advertised `Off` / `On` / effort variants (including toggle controls on eligible Messages models), route `Off` to `none` and `On` toggles correctly, and resolve pricing, context windows, and display labels for `-off` / `-on` variants.
- **Ollama thinking-effort variants & defaults** — Ollama Cloud and Local Ollama now expose `Off` / `On` variants on supported models and honor each model's declared default thinking level (including `Off` for Gemma 4 31B, `On` for Hy4 and MiMo V2.6 Pro, and curated defaults for reasoning models), with pricing and display labels resolving `-off` / `-on` variants.
- **Aligned `Hy4` display name** — Renamed `Hunyuan 4` / `HY4` to `Hy4` across the Ollama Cloud and OpenCode Go catalogs.

## [0.5.6] - 2026-12-21

### Added
- **Gemini 4 Neon enabled by default for Google AI Studio** — New setups now enable **Gemini 4 Neon** alongside **Gemini Helium** by default (ordered Neon then Helium), while keeping `Gemini Helium` as the default model.

### Changed
- **Google AI Studio dialect & implicit prompt caching** — Gemini API requests now normalize deterministically with isolated thought signatures and a zero-copy streaming fast-path for non-signature responses, preserving prompt prefixes and implicit cache hits across turns without 400 retry loops. Switching back to built-in Antigravity models strips foreign companion signatures automatically.
- **Google AI Studio thinking effort routing & HTTP/2 keepalive** — Picker thinking-effort selections now forward cleanly with per-model `XHigh` clamping (`Gemini 4 Carbon`, `Gemini 4 Argon`, and Gemini 3 models clamp to `High`; `Gemini Helium`, `Gemini 4 Neon`, and `Gemini 4 Hydrogen` keep `XHigh`), alongside ALPN HTTP/2 with background keepalive probes.

## [0.5.5] - 2026-12-20

### Added
- **Multi-worker task IDs for `/lead-worker` & `/worker`** — A single Lead session can now drive multiple Worker sessions with distinct task ID prefixes (such as `W1-001` and `W2-001`), keeping task IDs unique across workers.
- **Lead takeover for `/lead-worker` & `/worker`** — Replacement Lead sessions can recover state from `HANDOFF.md` or transcript tails, catch missed Worker reports, and re-bind Worker replies to the new Lead cleanly.

### Changed
- **Faster Usage & Costs range switching** — Usage summaries now scan history in a single pass, and sibling date ranges refresh in place without clearing the current view, so switching between `1D`, `7D`, and `30D` stays responsive without dimming or stalls.

## [0.5.4] - 2026-12-19

### Added
- **Cross-session `/lead-worker` and companion `/worker` skills** — Bundled slash-command-only `lead-worker` and `worker` plugin skills for pairing a frontier Lead session with a fast, low-cost Worker session (such as `DeepSeek V4.1 Flash`), complete with structured task/evidence handoffs, zero-poll progress updates, independent read-only review, and Lead `HANDOFF.md` rotation.

## [0.5.3] - 2026-12-19

### Changed
- **Internal refactoring only** — This release reorganizes internal modules and tests to keep them focused and maintainable. No runtime or panel behavior changed.

## [0.5.2] - 2026-12-18

### Added
- **Gemini Helium default model** — Gemini Helium is now a curated Google AI Studio model alongside Gemini Hydrogen. Only `Helium` is enabled by default (`4 Carbon`, `4 Neon`, and `4 Hydrogen` remain available as optional models), so existing Hydrogen setups keep working while new users default to the newer model.

## [0.5.1] - 2026-12-17

### Added
- **Dev-debug CloudCode request capture** — Dev-debug builds now record every CloudCode request—including metadata requests—using the actual post-filter headers sent upstream, with metadata stored in compact hourly logs (bodies omitted) and bounded retention. Per-attempt upstream errors are preserved for easier diagnosis.

### Fixed
- **Official CloudCode header forwarding** — The local proxy now forwards all end-to-end client headers to Google's official CloudCode backend instead of relying on a fixed allowlist, while still stripping hop-by-hop, transport, cookie, and proxy-internal headers. Newer Antigravity client headers are forwarded automatically without manual allowlist updates, while custom CloudCode upstream targets retain the strict allowlist.

## [0.5.0] - 2026-12-16

### Added
- **Local Ollama provider (`Ollama Local`)** — Toggle **Settings → Ollama Local** on to use models served by a local Ollama daemon (`http://127.0.0.1:11434`, no API key required) or a remote `https://` Ollama host independently alongside Ollama Cloud. Installed chat models are discovered live via `/api/tags` + `/api/show` (excluding embedding-only models), expose thinking controls, structured JSON outputs, and an optional `num_ctx` context override, appear in Antigravity's model picker with an `(Ollama Local)` suffix, and track tokens in Monitor and Usage & Costs at `$0.00` (thanks [@KMarkert](https://github.com/KMarkert) in [#339](https://github.com/Jacksunwei/agy-companion/pull/339)!).

### Contributors
- Thanks to [@KMarkert](https://github.com/KMarkert) for contributing the local Ollama provider in [#339](https://github.com/Jacksunwei/agy-companion/pull/339)!

## [0.4.6] - 2026-12-16

### Added
- **Usage limits on the Monitor tab** — See 5-hour, weekly, and monthly quota windows (plus OpenRouter credit cap and spend) for your enabled providers directly on **Monitor**, ordered **Antigravity → Codex → Ollama → OpenRouter → OpenCode Go** in compact single-row cells and kept in sync with **Settings** (thanks [@delinx32](https://github.com/delinx32) in [#341](https://github.com/Jacksunwei/agy-companion/pull/341)!).

### Fixed
- **Personal Google AI Pro sign-in on Antigravity v2.40+** — Fixed the **Select plan** screen error (`Client is not eligible for Gemini Code Assist for individuals. Client does not support Google TOS.`) by forwarding Antigravity's `x-aicode-account-track` header through the local proxy (thanks [@delinx32](https://github.com/delinx32) in [#341](https://github.com/Jacksunwei/agy-companion/pull/341)!).

### Contributors
- Thanks to [@delinx32](https://github.com/delinx32) for fixing personal Google AI Pro sign-in and adding provider usage limits to the Monitor tab in [#341](https://github.com/Jacksunwei/agy-companion/pull/341)!

## [0.4.5] - 2026-12-14

### Changed
- **DeepSeek V4.1 Flash updated to 1214 on Ollama & OpenRouter** — Updated the curated DeepSeek V4.1 Flash entries on Ollama Cloud and OpenRouter to the `1214` release, unified the saved config alias across versions, and stripped redundant date suffixes from Antigravity's model picker labels.

### Added
- **Sparse value labels on 1-day and 30-day Usage & Costs charts** — Added compact dollar and token labels above sparse bars in the `1D` and `30D` chart views so totals are readable at a glance without hovering.

## [0.4.4] - 2026-12-14

### Added
- **OpenCode Go models served through the Anthropic Messages API** — `Claude Haiku 5.5`, `Qwen4 Max`, `Qwen3.8 Max`, `Qwen3.8 Flash`, `Qwen3.7 Plus`, and `MiniMax-M3` can now be enabled in **Settings** alongside the existing Chat Completions and Responses models. Supported models use prompt caching, and cache-write tokens are tracked separately in Monitor and Usage & Costs so cached turns are priced accurately (thanks [@andreystavitsky](https://github.com/andreystavitsky) in [#302](https://github.com/Jacksunwei/agy-companion/pull/302)!).
- **Provider-first Usage & Costs breakdown** — The Usage & Costs breakdown now defaults to **Provider**, followed by **Project** and **Model**, making multi-provider spend easier to compare at a glance.
- **Quick GitHub link in the status bar** — Open the Antigravity Companion GitHub repository directly from the Aux Panel status bar.

### Fixed
- **Local time for Usage & Costs windows and charts** — Usage windows (`1D`, `7D`, `30D`) and chart buckets now align to your local timezone instead of UTC.
- **Deep thinking & signature isolation across providers** — Preserved deep-thinking reasoning across multi-turn conversations and isolated Anthropic Messages thought signatures so switching providers or models mid-session stays clean.
- **Monitor request history & cache metrics** — Fixed an issue where non-planner steps could stall Monitor request history and cache hit-rate updates.
- **Symlinked `~/.gemini` install support** — `agy-companion install` and `uninstall` now work cleanly when `~/.gemini` is a symlinked directory.

### Contributors
- Thanks to [@andreystavitsky](https://github.com/andreystavitsky) for contributing OpenCode Go Anthropic Messages API support and prompt caching in [#302](https://github.com/Jacksunwei/agy-companion/pull/302)!

## [0.4.3] - 2026-12-13

### Fixed
- **OpenCode Go reasoning preserved across tool turns & brand icons** — Models that return reasoning details (such as `Iceman (Free)`) now keep that reasoning when tools are called repeatedly, tool requests are clamped to each model's supported modes on both Chat Completions and Responses APIs, reasoning models without an effort menu still show the **Thinking** badge, the built-in fallback catalog is brought up to date (including `Grok 4.7`, `GPT-6 Luna`, and `GPT-5.6 Luna`), and OpenCode Go models now display their vendor icons (`OpenAI`, `Meta` for `Muse Ember`, etc.) or the **OpenCode** fallback icon instead of Ollama's llama icon (thanks [@andreystavitsky](https://github.com/andreystavitsky) in [#294](https://github.com/Jacksunwei/agy-companion/pull/294)!).
- **Unified model routing & OpenCode Go usage alignment** — All five providers now route through unambiguous provider-scoped model URLs (fixing colon-tagged Ollama models like `gemma4:31b` while keeping legacy model IDs working seamlessly), and OpenCode Go usage now records bare model names so Monitor and Usage & Costs stay unified across historical and new sessions.
- **Curated vendor icons & Gemma routing** — Added vendor icons across curated models in Antigravity's model picker and fixed routing for Gemma models.

### Contributors
- Thanks to [@andreystavitsky](https://github.com/andreystavitsky) for improving OpenCode Go reasoning preservation, tool clamping, catalog alignment, and icons in [#294](https://github.com/Jacksunwei/agy-companion/pull/294)!

## [0.4.2] - 2026-12-12

### Fixed
- **Antigravity card status states** — The Antigravity card in **Settings** now shows clear loading and unavailable states while connecting to or disconnected from the Language Server instead of appearing blank.
- **Clean sidecar exit after logout** — Orphaned companion sidecars now exit cleanly after Antigravity logs out or closes, and transport errors log their underlying cause for easier diagnosis.
- **Settings focus & popover stability** — Background Settings refreshes no longer steal keyboard focus or dismiss open popovers.
- **Settings save & clear reliability** — Saving settings or testing a connection prevents overlapping writes and out-of-order refresh races, and clearing a saved API key also wipes any pending draft input.
- **OpenCode Go hydration & live pricing** — Initial OpenCode Go setup routes cleanly to **Monitor** once ready, repaints immediately when live pricing arrives, and cleanly cancels in-flight requests when switching tabs.
- **Windows:** Reopen with Companion now waits directly for Antigravity to exit, avoiding delays from starting PowerShell to check whether the app has closed.

## [0.4.1] - 2026-12-11

### Added
- **OpenAI GPT-6.3 Astra** — Added `GPT-6.3 Astra` (`gpt-6.3-astra`) to the default-enabled **OpenAI Codex** and **OpenRouter** catalogs (`1.05M` context, `Low`–`XHigh` reasoning effort, and list pricing in Monitor & Usage), replacing `GPT-6.2 Astra` as the flagship Astra tier while preserving historical usage labels and pricing for existing sessions.
- **Updated Codex client handshake** — Bumped the Codex client version header to `0.177.1` so `gpt-6.3-astra` works out of the box with ChatGPT Plus, Pro, Team, and Enterprise subscriptions.

## [0.4.0] - 2026-12-11

### Added
- **OpenCode Go subscription** — Paste your OpenCode Go API key in **Settings** to use its models in Antigravity's model picker, marked `(OpenCode Go)` (thanks [@andreystavitsky](https://github.com/andreystavitsky) in [#247](https://github.com/Jacksunwei/agy-companion/pull/247)!). The model list comes live from OpenCode's catalog and refreshes every few hours, sorted with popular flagship coding models first and free or training variants after, with `DeepSeek V4.1 Flash` and `Muse Spark 1.3` enabled by default. Models with several reasoning levels get a thinking-effort submenu, and OpenCode Go models use dedicated picker slots so enabling many of them never displaces Gemini, Codex, Ollama, or OpenRouter models.
- **OpenCode Go usage limits & pricing** — The OpenCode Go card shows 5-hour, weekly, and monthly usage as quota tiles refreshed when you open **Settings**, and Monitor and Usage & Costs now estimate USD spend for OpenCode Go models.
- **Unified model-chip tooltips** — OpenRouter and OpenCode Go model chips share one consistent hover card showing publisher, description, vision/thinking badges, context window, and per-1M-token rates.

### Fixed
- **MCP tools work with DeepSeek and other open models** — Some OpenCode Go and OpenRouter models sent MCP tool arguments as text, so MCP servers rejected the call (`expected "record", received string`). Companion now restores them to the shape the tool expects.
- **Cut-off OpenCode Go responses are reported** — A stream that ends before the model finishes is shown as an error instead of a silently truncated answer.

### Contributors
- Thanks to [@andreystavitsky](https://github.com/andreystavitsky) for contributing OpenCode Go provider support in [#247](https://github.com/Jacksunwei/agy-companion/pull/247)!

## [0.3.1] - 2026-12-10

### Added
- **Fast model-picker refresh on macOS (`⌘R`)** — Enabling or disabling models, changing providers, or signing in/out of ChatGPT in Settings now immediately warms Antigravity's model catalog in the background on macOS, so you can press `⌘R` (**View → Reload**) to see updated models in ~1 second without quitting (`⌘Q`) and reopening Antigravity.

## [0.3.0] - 2026-12-09

### Added
- **OpenRouter provider & live coding-ready catalog** — Connect an OpenRouter API key in Settings to use curated frontier models (`Claude Opus 5.5`, `Claude Sonnet 5.5`, `GPT-6.2 Astra`, `Gemini 4 Neon`, `Kimi K3.1 Pro`, `DeepSeek V4.1 Flash`, `GLM-5.4`, `Qwen4 Max`) or search and pin models across OpenRouter's live catalog with `Coding-ready`, `Vision`, `ZDR`, and `:free` filters, live per-1M-token pricing, and thinking-effort controls.
- **Zero Data Retention (ZDR) enforcement** — Toggle **Zero Data Retention (ZDR)** in the OpenRouter Settings card to route strictly to zero-retention endpoints and block non-ZDR or `:free` models, paired with live daily/monthly spend and key-limit tiles.
- **OpenRouter usage & cost tracking** — Monitor and Usage & Costs now display OpenRouter activity with live pricing, exact per-call USD costs, and BYOK spend support.
- **Simplified Chinese documentation** — Added [`README.zh-CN.md`](README.zh-CN.md) with a language switcher at the top of the README.

### Fixed
- **Tool results in model turns** — Preserve tool results sent inside model turns across chat-completions providers (thanks [@andreystavitsky](https://github.com/andreystavitsky) in [#246](https://github.com/Jacksunwei/agy-companion/pull/246)!).
- **Mandatory-reasoning models on OpenRouter** — Omit `reasoning.effort: "none"` on endpoints where reasoning cannot be disabled.

### Contributors
- Thanks to [@andreystavitsky](https://github.com/andreystavitsky) for their first contribution in [#246](https://github.com/Jacksunwei/agy-companion/pull/246)!

## [0.2.3] - 2026-12-08

### Added
- **Usage chart bar totals & hover breakdowns** — The Usage & Costs chart now shows compact totals above each bar in both cost and token views. Hovering or focusing a bar opens a breakdown popover with cache read, new input, and output amounts, call counts, cache hit rate, and estimated cache savings.
- **Inline Monitor cost breakdown** — The Monitor card now displays a color-keyed cache, new input, and output breakdown directly under the session cost bar, paired with a cleaner header layout and an info tooltip explaining estimated list-price costs.

### Fixed
- **Ollama reset time shown alongside credit balance** — Ollama Cloud included-usage bars now display the reset timestamp next to the remaining credit balance instead of hiding it.
- **Aligned Overall usage header total** — The total in the Overall usage card header now right-aligns with the per-model amounts below it.

## [0.2.2] - 2026-12-05

### Added
- **One-click Windows reopen with Companion** — If you open Antigravity from a taskbar pin or standard shortcut and Companion isn't connected, the banner explains why models aren't loaded and offers **Reopen with Companion**. Companion waits for you to quit Antigravity before relaunching it, and you can cancel while it waits.

### Fixed
- **More reliable Windows installs, upgrades, and uninstalls** — Companion handles cases where Windows keeps the plugin folder open while Antigravity is running.
- **Better recovery after sleep** — Companion drops stale connections when your Mac or Windows PC wakes and can retry brief connection failures before the request reaches the provider. Healthy long-running responses are no longer cut off by a total time limit.
- **Interrupted Codex streams can retry** — Antigravity now recognizes an interrupted response as a failure instead of treating partial output as a completed answer.
- **Off and On appear under one model** — Affected models in the picker now show their thinking options in a submenu instead of as separate rows when the upstream catalog omits grouping information.

## [0.2.1] - 2026-12-04

### Added
- **Provider icons in the model picker** — Codex, Ollama Cloud, and fallback Gemini models now carry their family icon in Antigravity's model picker, in both light and dark themes.

### Fixed
- **Usage ranges switch without a flash** — moving between the 1-day, 7-day, and 30-day views keeps the last known totals on screen while the new range loads.
- **Usage counted against the right model** — model IDs are reduced to their base model before being recorded, so tiered variants and Vertex resource prefixes no longer split or misattribute spend.
- **Restarts no longer collide** — launching the companion while an older instance is still shutting down now serializes per-port cleanup, and an existing process is only replaced after it is confirmed to be the companion.

## [0.2.0] - 2026-12-03

### Added
- **See what a conversation really cost** — Monitor now counts every call in a conversation, including the ones your sub-agents made, with no cap on models or sub-agents.
- **Latest cache hit rate next to the average** — the Monitor card shows how much of the most recent prompt came from cache alongside the average for the whole conversation, so a cache that has only just warmed up is visible straight away.
- **What changed in each release** — the version popover lists the highlights of each minor release, with a link to the full changelog.
- **Missing downloads repair themselves** — when an install skips the platform-specific package (a partial install, or a registry mirror that did not have it yet), the launcher fetches it once into a temporary directory and carries on. If that also fails, the error names the version and platform and gives copy-pasteable `npm install` commands.

### Changed
- **Two figures, each labelled** — the top card shows this thread (or the sub-agent you are looking at), and the card below carries the whole conversation's spend in its header, so the overall number is visible without scrolling to the bottom of a long model list.

### Fixed
- **Totals no longer shrink** — they used to reset when the companion restarted, drop as sub-agents were evicted, and stop counting after 32 sub-agents. They now survive a restart, include every sub-agent, and cannot fall while you are looking at them.
- **Work is counted against the right conversation** — work done inside a sub-agent is no longer attributed to the wrong session when its parent shows up late.
- **Fresh installs start on onboarding** — a new install shows the setup flow instead of an empty panel.
- **Quieter polling** — the panel no longer rebuilds when only timestamps change, so an idle panel stops re-rendering on every poll.
- **Releases wait until every download works** — publishing now waits until every platform package can be downloaded before the `latest` tag moves, so `npx agy-companion@latest` cannot land on a version whose files are still uploading.

## [0.1.8] - 2026-12-02

### Changed
- **Consistent product description** — The npm, PyPI, and Antigravity plugin listings now carry the same summary as the project README, so every channel describes the project the same way.
- **Documentation and packaging only** — This release updates the docs, screenshots, and package metadata. No runtime or panel behaviour changed.

### Fixed
- **Opening the panel** — The setup guide now shows the real menu path, the **page menu → Plugins → Antigravity Companion**, instead of the side-panel `+` button, with an illustration of the menu and the item to click.

## [0.1.7] - 2026-12-02

### Added
- **Ollama Cloud** — Connect an Ollama Cloud API key in Settings to use its curated code models in Antigravity's model picker. Requests route through the local proxy to `ollama.com`, and their token usage is attributed to Ollama in Monitor and Usage.
- **Ollama usage limits** — Settings shows how much of your Ollama Cloud included usage allowance is left and when it resets, plus a purchased-credit balance when your account has one.
- **Thinking effort variants** — Ollama Cloud models expose their published reasoning effort levels in the picker, preselecting a sensible default, and models that only support thinking on or off get a simple Off/On toggle instead.
- **Ollama list prices** — Model tooltips and Usage now show published per-1M-token list rates, including cached input, so Ollama cost estimates and cache savings show real dollar figures.
- **List price in every model tooltip** — The rate card now appears for every provider, not just Ollama Cloud, since a metered API-key plan pays the published rate for the same model too.

### Changed
- **Publisher attribution & alphabetical order** — Ollama model tooltips name the publisher behind each model, and the Ollama model list is sorted alphabetically in the picker.
- **Lower-cost long-context default** — Ollama Cloud enables `deepseek-v4.1-flash` by default, so a cheaper long-context coding model is available without visiting Settings.
- **Reused prompt cache across turns** — Ollama Cloud conversations keep a stable prompt prefix across turns, so cached input tokens keep getting reused and reported in Usage.

### Fixed
- **Model save confirmations** — Saving model settings no longer leaves the confirmation lingering on screen or shifting the panel layout.
- **Single usage-limit bar** — A provider that reports only one usage window, such as Ollama Cloud's included allowance, now fills the full card width instead of leaving half the tile empty.
- **Proxy startup races** — Concurrent proxy launches now serialize per port, so reclaiming a stale instance can no longer collide with a second startup.
- **Exhausted weekly quota** — When a weekly window is used up, the shorter 5-hour window now shows 0% marked as blocked by the weekly limit instead of a misleading 100%.
- **Mid-stream error reporting** — A provider error during a streaming response now reaches the client as a proper error frame instead of looking like a short, truncated answer.

## [0.1.6] - 2026-11-30

### Added
- **Antigravity subscription quota** — View your personal Antigravity subscription tier and rolling 5-hour/weekly model quota headroom in Settings, arranged in compact 2-column tiles with full reset details on hover.
- **Quota threshold colors** — Antigravity and Codex quota bars highlight low (`≤20%`) and critical (`≤5%`) remaining headroom in warning and danger colors so limits nearing exhaustion stand out at a glance.

### Changed
- **Refresh Codex quota on Test connection** — Running **Test connection** for ChatGPT (OpenAI Codex) now refreshes and displays up-to-date 5-hour and weekly usage limits immediately.

## [0.1.5] - 2026-11-29

### Added
- **Usage by project** — See token usage and estimated costs by Antigravity project. Git worktrees roll up into their parent project.
- **Codex quota** — See how much usage remains and when rate limits reset, including for existing ChatGPT sign-ins.

### Changed
- **Main session in Monitor** — The session card focuses on the main conversation. The Overall breakdown still includes sub-agent usage by model.

### Fixed
- **One-click updates** — Check the same install channel that will run the upgrade, and fetch fresh npm version information so cached metadata doesn't hide an available update.

## [0.1.4] - 2026-11-29

### Fixed
- **Reliable one-click upgrades after plugin directory replacement** — Pins a live working directory for spawned upgrade and daemon processes so one-click `npx`/`uvx` upgrades never fail with exit status 7 (`uv_cwd ENOENT`) after a prior install replaces the plugin folder, and surfaces a concise diagnostic error line if an upgrade fails.

## [0.1.3] - 2026-11-29

### Fixed
- **One-click upgrades across all install channels** — Clicking `Update Available` now runs the matching package installer directly for `npx`, `uvx`, `direct`, and `local` installs (falling back to `npx` or `uvx` for direct and local builds) and reliably locates Node on macOS setups using versioned Homebrew Node, `fnm`, or `nvm`.

## [0.1.2] - 2026-11-29

### Added
- **Sleep-resilient update checks & morphing header action** — Checks for updates hourly across OS sleep/wake cycles and multiple windows, replaces the static header badge with a morphing `Check for updates` / `Update Available` pill, adds an `Auto-check for updates` toggle under Settings → Advanced, and supports `direct` and `local` install channels.
- **Call-strip hover tooltips & newest-first overflow** — Shows per-call prompt token breakdowns on hover or keyboard focus and keeps the newest calls visible in narrow side panes.

### Changed
- **Consistent token breakdown order & palette** — Orders every token breakdown bar and legend as cached input, new input, and output, using purple for new input and reserving amber exclusively for cache breaks.
- **Cleaner footer status popover** — Simplifies status badges (including `Reopen needed`) and row labels (`Address`, `Plan`, `Version`, `Memory`) without redundant version text.

### Fixed
- **Cost-sorted Usage & Monitor breakdowns** — Sorts model and provider breakdowns by estimated USD cost descending (or total tokens in Tokens mode) and prevents unpriced models from distorting bar widths.
- **Built-in model attribution** — Attributes all built-in Antigravity models (including Vertex-routed Claude and OpenAI models) to the Antigravity backend and migrates legacy history automatically.
- **Panel reload, wake recovery & filter clickability** — Auto-dismisses converged post-upgrade prompts on panel reload, surfaces expired-session and disconnect states accurately after sleep/wake, and keeps Usage time-filter buttons clickable when popovers are closed.

## [0.1.1] - 2026-11-28

### Added
- **In-panel version badge & one-click upgrade** — Shows the running version in the panel header, checks for updates in the background, and lets you upgrade to newer releases directly from the panel.
- **Main vs. sub-agent context breakdown** — Distinguishes main-agent and sub-agent token usage in a two-tone Monitor context bar and explains per-model early compaction windows inline.

### Changed
- **Clearer provider labels & model rates** — AI Studio Gemini models now appear with the `(AI Studio)` label instead of `(Proxy)`, model badges display provider attribution, and listed model prices and context windows match current provider rates.

### Fixed
- **ChatGPT (OpenAI Codex) reasoning & tool calling** — Streamed reasoning summaries (including final-only summaries) as visible thoughts, preserved encrypted reasoning across turns, advertised full Codex context windows, and fixed multi-turn function responses.
- **AI Studio Gemini long-session reliability** — Applied derived 85% compaction windows, capped `maxOutputTokens` to the 64K streaming limit, and prevented compaction-window fallbacks on long sessions.
- **Monitor, Usage & sidecar polish** — Fixed GPT provider attribution and placeholder model names in Usage, kept the Monitor context-limit info icon aligned, removed asymmetric scrollbar spacing in the side panel, and prevented port conflicts when adopting an already-running proxy.

## [0.1.0] - 2026-11-27

Initial public release.

### Added
- **ChatGPT (OpenAI Codex)** — Sign in with your ChatGPT account to use `GPT-6.2 Astra`, `GPT-6.2 Sol`, `GPT-6.1 Terra`, and `GPT-6 Luna` in Antigravity's model picker.
- **Gemini API** — Connect your Gemini API key to use `Gemini 4 Carbon`, `Gemini 4 Neon`, `Gemini 4 Hydrogen`, `Gemini 4 Argon`, and `Gemini 3.8 Flash` alongside your built-in Antigravity models.
- **Monitor, Usage & Settings panel** — Native side panel showing live context window fill, prompt cache hit rate, session spend, and 7-day usage breakdowns, including automatic tracking for built-in Antigravity models with zero setup.
- **One-command install & uninstall** — Install via `npx -y agy-companion@latest install` or `uvx --refresh agy-companion install` on macOS, Linux, and Windows, with automatic upgrades and clean uninstall (`uninstall [--purge]`).

[Unreleased]: https://github.com/Jacksunwei/agy-companion/compare/v1.4.1...HEAD
[1.4.1]: https://github.com/Jacksunwei/agy-companion/compare/v1.4.0...v1.4.1
[1.4.0]: https://github.com/Jacksunwei/agy-companion/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/Jacksunwei/agy-companion/compare/v1.2.2...v1.3.0
[1.2.2]: https://github.com/Jacksunwei/agy-companion/compare/v1.2.1...v1.2.2
[1.2.1]: https://github.com/Jacksunwei/agy-companion/compare/v1.1.0...v1.2.1
[1.1.0]: https://github.com/Jacksunwei/agy-companion/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/Jacksunwei/agy-companion/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.7...v1.0.0
[0.5.7]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.6...v0.5.7
[0.5.6]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.5...v0.5.6
[0.5.5]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.4...v0.5.5
[0.5.4]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.3...v0.5.4
[0.5.3]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.2...v0.5.3
[0.5.2]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.6...v0.5.0
[0.4.6]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.5...v0.4.6
[0.4.5]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.2.3...v0.3.0
[0.2.3]: https://github.com/Jacksunwei/agy-companion/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/Jacksunwei/agy-companion/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.0...v0.2.0
[0.1.8]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Jacksunwei/agy-companion/releases/tag/v0.1.0
