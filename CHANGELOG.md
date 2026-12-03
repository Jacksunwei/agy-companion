# Changelog

All notable changes to Antigravity Companion are documented in this file.

## [Unreleased]

## [0.2.0] - 2026-12-03

### Added
- **Session totals from the local usage log** — Monitor now reports what a conversation actually spent, read from the local usage log: every call in the conversation and in the sub-agents it spawned, over its whole history, with no cap on sub-agents or models.
- **Latest cache figure beside the session average** — the session card shows the most recent cache-hit percentage next to the average for the whole conversation, so a cache that has only just warmed up is visible immediately.
- **What's new in the version popover** — the panel now lists the highlights of each minor release, curated at build time, with a link to the full changelog.
- **Missing platform binaries repair themselves** — when an npm install skips the platform package (a partial install, or a registry mirror that did not have it yet), the launcher fetches it once into a temporary directory and carries on. If that also fails, the error now names the version and platform and gives copy-pasteable `npm install` commands.

### Changed
- **Two totals, each labelled with its scope** — the top card's foot reads "Main session · est. list price" (or "Sub-agent of …" when you are looking at a sub-agent), and the by-model card carries the whole session's total in its header next to "Overall usage", so the overall figure is visible without scrolling to the bottom of a long model list.

### Fixed
- **Session totals no longer shrink** — the numbers used to reset when the sidecar restarted, drop as folds were evicted, and stop counting after 32 sub-agents. They now survive restarts, include every sub-agent, and cannot fall while you are looking at them.
- **Conversations record their true session** — each call's session root is now stored as the real root, or as unknown, and is corrected when a parent summary arrives late, so work started inside a sub-agent is no longer attributed to the wrong session.
- **Fresh installs start on onboarding** — a new install shows the setup flow instead of "usage log unavailable".
- **Quieter Monitor polling** — the panel no longer rebuilds when only timestamps change, so an idle panel stops re-rendering on every poll.
- **npm releases are never published half-ready** — the release pipeline waits until every platform package can actually be fetched before moving the `latest` tag, so `npx agy-companion@latest` cannot land on a version whose binaries are still uploading.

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

[Unreleased]: https://github.com/Jacksunwei/agy-companion/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.8...v0.2.0
[0.1.8]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/Jacksunwei/agy-companion/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Jacksunwei/agy-companion/releases/tag/v0.1.0
