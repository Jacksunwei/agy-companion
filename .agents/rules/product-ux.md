---
trigger: model_decision
description: Product, UX, and model-catalog guardrails for agy-companion. Activate when designing or modifying the Aux Panel UI, CLI onboarding/install UX, settings schema, or provider model catalogs.
---

# Product, UX & Model Catalog Guardrails

## Zero-Config, Immediate-Value Defaults

- **Minimal setup to first value:** Ship defaults that work immediately without manual wiring. Auto-enable proxy integration on first start and surface a clear top banner when the user needs to quit and reopen Antigravity.
- **No unnecessary knobs:** Do not expose raw port configuration in the UI — pick the default port at install time and auto-increment (`+1`) on collision.
- **Zero-terminal Aux Panel flows:** Prefer one-click actions inside the Aux Panel (e.g., browser OAuth login, one-click upgrade) over requiring terminal CLI subcommands.

## Model Catalog & Picker Conventions

- **Latest models only:** Include only current-generation models users actively adopt (e.g., Gemini 3.8 Flash+ / 4.x; GPT 6.x; curated Ollama Cloud models). Drop legacy generations rather than padding catalogs. OpenCode Go is the exception: it mirrors the provider's live `/v1/models` chat catalog, so the user chooses from what the subscription actually serves.
- **Capability ordering:** Order models from **most capable → least capable** in pickers and catalogs.
- **Additive, clearly labeled proxy models:** Always preserve original built-in Antigravity models alongside proxy-provided models, and suffix proxy display names in Antigravity's picker with a short backend label in parentheses: `(AI Studio)`, `(Codex)`, `(Ollama)`, `(OpenRouter)`, or `(OpenCode Go)`. In Companion UI (`Settings`, `Monitor`, `Usage`), always render clean, suffix-free model labels (strip trailing picker suffixes; never fall back to raw routing slugs).
- **Rolling-alias models — latest checkpoint only per provider (`DeepSeek V4.1 Flash`):** Models that update checkpoints in place under one version (e.g., `DeepSeek V4.1 Flash`) must expose **only the latest checkpoint per provider** in code catalogs (Ollama `deepseek-v4.1-flash:1214`, OpenRouter `deepseek/deepseek-v4.1-flash-1214`, OpenCode Go `deepseek-v4.1-flash`), while standardizing `config.json`, UI chips, and Antigravity picker keys/`modelUrl`s on the version-less canonical ID `"deepseek-v4.1-flash"`. Resolve canonical `"deepseek-v4.1-flash"` (and any legacy cached snapshot slugs) to each provider's concrete upstream ID at request time, and keep `usage.db` / `openrouter-quota.db` / `ProxyStats` recording the concrete actual upstream version used.
  - **Future DeepSeek checkpoint bump checklist:**
    1. Update the concrete upstream constants/resolution in `companion-core` (`models/mod.rs`, `models/openrouter.rs`), `ui/src/model_prices.ts`, and `ui/src/placeholder_models.ts`.
    2. Add the retired snapshot ID to config migration (`normalize_ollama_config_model_id` / `normalize_openrouter_config_model_id` / `toOpenRouterConfigModelId`) and keep retired entries in fallback display (`EXTRA_MODEL_DISPLAY_NAMES`) and pricing (`MODEL_LIST_PRICES`) tables so historical `usage.db` rows stay readable and priced.
    3. Keep canonical `"deepseek-v4.1-flash"` in `config.json`, `CURATED_*` defaults, picker keys/`modelUrl`s, and `CURATED_SLOT_TABLE` / `OPENROUTER_CURATED_SLOT_TABLE` untouched (only `:tee`/`:free`/`:online` modifier slugs stay independent custom IDs).
- **Canonical routing slugs & prefix-free storage ([ADR 0003](../../docs/decisions/0003-canonical-model-routing-slug.md)):** Every new provider must add a `ProviderId` variant + wire code in `companion-core/src/models/routing/` and emit `<provider_code>--<escaped_upstream>[~e<effort>]` via `encode_routing_slug()` in `cloudcode/catalog.rs` and `companion-cli/src/models.rs` (keeping `groupedModels` keys and `MODEL_PLACEHOLDER_M*` slots untouched). Never add bare-ID family heuristics, ad-hoc prefixes, or cross-provider collision guards outside `parse_legacy_slug()`. Always persist bare `upstream_model` (or canonical rolling alias `"deepseek-v4.1-flash"` in `config.json`) without wire prefixes, record concrete upstream models in `usage.db`, and pass `provider` into `getModelListPrice(modelId, provider)`.

## Zero AI Slop in Aux Panel UI

- **Full-width single-column layout:** Span the full panel width with zero narrow centered max-width boxes, 2-column dashboards, or decorative cards.
- **Modern web platform baseline:** Prefer native Chromium/Baseline primitives (`light-dark()`, `popover` API, `:has()`, `rem` typography, `prefers-contrast`) over custom JS/CSS re-implementations, with zero runtime polyfills or external CDN loads (S5).
- **No redundant metadata:** Never display facts the user already knows (e.g., OS/platform badge).
- **Unambiguous user copy:**
  - Say **"Quit and reopen Antigravity (`⌘Q`)"** — never vague "Restart" that sounds like an OS reboot.
  - Frame opt-out switches negatively with clear consequence (e.g., **"Disable proxy"** with warning rather than ambiguous "Auto-start with Antigravity").
- **Minimal footer:** Show only a compact status dot (`Live` / unhealthy alert), proxy RAM usage, and a health-only popover (never clutter the footer with enabled-model lists).
- **Session-accurate Monitor tab:** Reflect the current session's live traffic and capture built-in Antigravity model requests even before an external provider key is configured.

## UI Architecture & Test Guardrails

- **Provider composition:** Build API-key and model-chip sections from `ui/src/provider_card.ts` (`createApiKeySection`, `createModelChipStrip`) and wire mutations through `ui/src/provider_actions.ts`. Keep `SettingsViewActions` strictly Advanced-only (`AdvancedSettingsActions`) and reuse shared `.ui-switch.is-ok` styles instead of per-provider switch CSS.
- **Concurrency, focus safety & module hygiene:** Route all write-lockout gates through `isWriteInFlight(state, excludeOpenCodeGo)`, wipe secret drafts on `Clear` / `configured → unconfigured` (`C3`), and wrap quota views in `createDeferredQuotaRenderer` (`#quota-popover` and focus-safe deferral). Enforce `erasableSyntaxOnly` + `verbatimModuleSyntax`, zero circular imports, zero `innerHTML` or internal codename tokens, and keep every `ui/src/*.ts` file `< 1,100` prod LOC.
- **Typed UI tests (`ui/tests/`):** Validate both `tsconfig.json` and `tsconfig.tests.json` via `npm --prefix ui run typecheck`, import `mountApp()` from `ui/src/app.ts` directly (no `registerHooks` or `?case=` ESM reloads), and keep focused `ui/tests/*_view.test.ts` suites `< 1,500` LOC using shared `ui/tests/helpers/fixtures.ts`.

## UI PR Before / After Evidence

Every UI PR requires a standalone **Before / After** PR comment with **embedded rendered screenshots** (synthetic data only, hosted in an unlisted GitHub Gist, **never** in commit messages or repo files) that **visually highlight/circle changed regions** across affected views and Light/Dark themes. See [`.agents/skills/local-dev/SKILL.md`](../skills/local-dev/SKILL.md) for `scripts/pr_screenshots.py` capture and upload mechanics.
