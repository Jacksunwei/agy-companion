# Documentation Index

Keep the project charter, canonical design specs, architecture decisions, and active proposals close to the code:

## Project Charter

- [Project Charter](CHARTER.md) — Non-negotiable, amendable hard rules (`C1`–`C5`), including `C1`/`S9` zero prompt, response, or conversation content retention.

## Canonical Specs (`docs/design/`)

- [Architecture Specification](design/architecture.md) — Canonical `v0.2.x` architecture (Antigravity plugin, loopback proxy sidecar, Sidecar Web UI, Rust workspace, XDG/Windows paths, and npm/PyPI distribution).
- [Aux Panel UI Design Spec](design/aux-panel-ui.md) — Single-column 3-tab Sidecar Web UI (**Monitor** | **Usage & Costs** | **Settings**), 6-provider `.provider-stack` (Google AI Studio, OpenAI Codex, Ollama Cloud, OpenRouter with Spend & Credit Limit strip, Tier 3 ZDR switch, and Option A+ search tray, OpenCode Go, and Ollama Local), live pricing overlay, subscription quotas, header update/What's New popovers, and `● Live` footer.
- [Dock/Launcher Integration, Install & Upgrade Lifecycle](design/dock-launcher-and-install.md) — CloudCode Pro/PayGo/Enterprise transparency, Managed On-Demand Daemon, zero-`eval` login-shell integration, 9-file plugin install/uninstall, native Windows reopen waits, and sleep-resilient `UpdateScheduler` / `upgrade.lock` / `execve` lifecycle.
- [OpenAI Codex Provider & Unified `auth/` Storage](design/openai-codex-provider.md) — Secret-free `config.json` + sibling `0700`/`0600` `auth/{gemini,codex,ollama,openrouter,opencode-go}.json` `AuthStore`, OpenAI Codex OAuth 2.0 PKCE + Settings card, canonical `codex--<escaped>[~e<effort>]` routing slugs, direct 1-hop Gemini ↔ Codex Responses API streaming translation, `codex-quota.db`, and `M351..=M364` slots within `M334..=M399`.
- [OpenRouter Provider & Reusable `ChatCompletionAdapter`](design/openrouter-provider.md) — Reusable `ChatCompletionAdapter` + `ChatCompletionDialect` (`Gemini ↔ /api/v1/chat/completions`), `auth/openrouter.json`, Policy 3 coding-fitness tagging (`G1–G8` + `:online`), parallel `/api/v1/endpoints/zdr` join, Tier 3 `zdr_only` enforcement, `/api/v1/key` spend/limit polling, `openrouter-quota.db` (`v1`, `usage.db` stays `v4`), dynamic metadata hydration, unified bijective `or--` routing slugs, and disjoint `M700..=M799` slots.
- [OpenCode Go Provider](design/opencode-go-provider.md) — `auth/opencode-go.json` key storage, live `GET /v1/models` catalog (built-in fallback, per-`base_url` bootstrap + 6 h background refresh), canonical `ocgo--<escaped>[~e<effort>]` routing slugs with legacy `ocgo-*` fallback, chat-completions models via `OpenCodeGoDialect` on `ChatCompletionAdapter`, Responses-only models via `OpenCodeGoResponsesDialect` on `ResponsesAdapter`, and Anthropic Messages models via `OpenCodeGoMessagesDialect` on the reusable `AnthropicMessagesAdapter` (`POST /anthropic/v1/messages`, `ThinkingIntent` matrix, object-based `clamp_anthropic_tool_choice`, prompt-caching breakpoints, `ExtraUsageSlot` `cache_write_tokens` sideband), schema-guided repair of stringified tool arguments, picker effort variants in the disjoint `M800..=M899` band, and the Settings card with 5h/weekly/monthly usage tiles.
- [Local Ollama Provider (`ollama-local`)](design/ollama-local-provider.md) — Keyless Native Local Ollama provider (`http://127.0.0.1:11434`, `C3` remote HTTPS-only) coexisting with Ollama Cloud via `ProviderId::OllamaLocal` (`olocal--`), live `/api/tags` + `/api/show` discovery (`LocalOllamaCatalogCache`), optional `num_ctx` override, local structured `format` support, disjoint `M900..=M999` slots, `$0.00` Monitor/Usage pricing, and the Aux Panel **Ollama Local** Settings card.
- [Generic OpenAI-Compatible Custom Endpoints (`custom_endpoints`)](design/custom-openai-endpoints.md) — Two-layer generic OpenAI-compatible `/chat/completions` engine (`ChatCompletionCapabilities` + declarative `BUILTIN_CUSTOM_ENDPOINT_PRESETS` starting with `deepseek`), `custom_endpoints[]` in `config.json` + `0600` `auth/custom-<endpoint_id>.json`, smart base URL path preservation, tolerant `/models` discovery with manual fallback, bijective `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]` routing slugs, `"custom:<endpoint_id>"` `usage.db` attribution, disjoint `M1200..=M1299` slots, CLI/Sidecar integration, modular Aux Panel UI, and Phase 2 Anthropic Messages scope boundary.
- [Usage Accounting](design/usage-accounting.md) — Single-source `usage_events` (`usage.db` `v4`) invariant, recursive `parent_conversation_id` tree walk (`Main session` vs `Overall usage`), canonical `model_url` attribution + zero-migration read-side `ocgo-` normalization, `agy_projects.rs` workspace attribution, and sibling quota/pricing caches (`codex-quota.db`, `ollama-quota.db`, `openrouter-quota.db`).
- [Testing Strategy & CUJ Verification Guide](design/testing-strategy.md) — CUJ-first Testing Trophy, 5 Iron Rules, Single-Owner Layer Matrix, Symlink-Ancestor Wiring & SVG red lines, CUJ 0–6, 6 public boundary interfaces, 5 static guards, and latency SLOs.
- [Release Pipeline (GitHub Releases, npm & PyPI)](design/release-pipeline.md) — Hermetic 5-target build-once release automation, `X.Y.Z-dev.N` vs final `X.Y.Z` SemVer lifecycle, SHA-pinned GitHub Actions, SLSA Build Provenance (`actions/attest`), npm publish gate & runtime self-healing, OIDC Trusted Publishing, and `.agents/skills/release/SKILL.md`.
- [Sleep/Wake & Lid-Close Resilience](design/sleep-wake-resilience.md) — 4-layer sleep/wake resilience (`503 UNAVAILABLE` Google `APIError` contract, bounded `RetryInfo`, `CodexSseTranslator` EOF abort, dual-clock `WakeDetector` + `RotatingHttpClient` pool eviction, bounded pre-commit connect retry, and single-owner redacted `tracing::warn!` logging).
- [Opt-In Local LLM Debug Cache (`dev-debug`)](design/dev-debug-mode.md) — Build-time–isolated (`dev-debug` Cargo feature + Vite `--mode dev-debug`) local LLM request/response cache (`debug.json` + `0700`/`0600` `debug/<conversation_id>/` per-session JSON captures), secret redaction, 24h TTL auto-cleanup, bottom-bar UI toggle, and strict release exclusion.
- [Antigravity CLI & `agy --hub` Support](design/agy-cli-and-hub-support.md) — Non-invasive `agyc` launcher (`launch --cli` + `argv[0]` dispatch, zero `.bashrc`/`.zshrc` edits), single shared `:24141` multi-PID `WatchRegistry` (`POST /_internal/watch-pid`), dual-mode UI (`hub_sidecar` + standalone `agy-companion ui`), and `~/.gemini/antigravity-cli/` data/diagnostics parity.

## Architecture Decisions (`docs/decisions/`)

Record significant trade-offs and why chosen approaches beat alternatives as the codebase evolves.

- [ADR 0001: Ollama Native Adapter, Cloud-Only v1 & Pinned `M365+` Slots](decisions/0001-ollama-native-adapter.md) — Why `OllamaProvider` uses Ollama Native (`/api/chat`, `/api/tags`, `/api/show`, `/api/balance`, `/api/usage`) separately from a future `OpenAiCompatProvider`, Cloud-only v1 (`https://ollama.com` + `0600` `auth/ollama.json`), verified `M365..=M399` slot headroom below `M400`, Tier 2 mid-chat sentinel injection, colon / `gpt-oss` safeguards, and per-family `iconDetails` addendum.
- [ADR 0002: Reusable `ChatCompletionAdapter` & OpenRouter Backend Integration](decisions/0002-chat-completions-adapter-and-openrouter.md) — Why OpenRouter uses `/api/v1/chat/completions` via a reusable SQLite-free `ChatCompletionAdapter` + `ChatCompletionDialect`, base64 `agyc:chat:v1:` `reasoning_details[]` round-tripping, disjoint `M700..=M799` slots, bijective `or--` proxy slugs, sibling `openrouter-quota.db` preserving `usage.db` `v4`, and dark/dormant backend-first rollout.
- [ADR 0003: Unified Canonical Model ID & Bijective Wire Routing Slug](decisions/0003-canonical-model-routing-slug.md) — Why all 5 providers unify on `<provider_code>--<escaped_upstream>[~e<effort>]` (`~0`/`~s`/`~c` escapes, `or--` unchanged), `ProviderId`/`CanonicalModelRef`/`RoutedModel` single-boundary dispatch, `GeminiProvider` upstream path rewrite, indefinite `parse_legacy_slug()` compatibility, and zero stored-data migration.

## Active Proposals (`docs/proposals/`)

- [Custom Anthropic Messages Endpoints](proposals/custom-anthropic-endpoints.md) — Add an explicit Anthropic Messages protocol for custom endpoints, reuse the existing translator, preserve legacy OpenAI endpoint behavior, and define safe manual model setup.

## Visual Assets (`docs/assets/`)

Screenshots referenced by user-facing documentation (new/updated showcase images and animated demos are hosted in commit-pinned GitHub Gist [`5e0ef92a5aebfdec922aaa49573536eb`](https://gist.github.com/Jacksunwei/5e0ef92a5aebfdec922aaa49573536eb) with backlinks to where each asset is used, rather than committed to `docs/assets/`):

- [`docs/assets/demo.mp4`](assets/demo.mp4) — Legacy H.264 MP4 walkthrough video kept for reference; live English and `zh-CN` animated demos (`demo.webp`, `demo-zh.webp`) are served from the Gist.
- [`docs/assets/demo-poster.webp`](assets/demo-poster.webp) — Legacy static first-frame poster image.
- [`docs/assets/og-image.png`](assets/og-image.png) — Legacy 1200×630 Open Graph preview image kept for reference; live 2400×1260 (2× Retina) `og-image.png` is served from the Gist.
- [`docs/assets/open-panel.png`](assets/open-panel.png) — Opening the Antigravity Companion side panel.
- [`docs/assets/model-picker.png`](assets/model-picker.png) — Antigravity native model picker across built-in and proxy-connected providers.
- [`docs/assets/monitor.png`](assets/monitor.png) — Monitor tab live session view.
- [`docs/assets/usage.png`](assets/usage.png) — Usage & Costs historical analytics tab.
- [`docs/assets/settings.png`](assets/settings.png) — Settings tab with provider cards and quotas.
