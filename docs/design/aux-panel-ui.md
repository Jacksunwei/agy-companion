---
status: canonical
last_verified: 2026-12-29
---

# Antigravity Companion — Aux Panel UI Design Spec

> **Status:** Canonical (`v0.4.x`)  
> **Scope:** Embedded Sidecar Web UI (`ui/` compiled into `companion-ui` and served at `sidecar://agy-companion/proxy/` via `crates/companion-cli/src/sidecar_ui/`), `X-Sidecar-Token`-authenticated `/_api/*` handlers, and open-source copy hygiene.

---

## 1. Core Product Principles

1. **Zero-friction defaults:** Ship defaults that let a user paste a key or sign in and start using models immediately without understanding proxy internals, ports, dotfiles, or upstream endpoints.
2. **Every control earns its pixels:** No internal codenames, no raw backend URLs, no read-only/unusable fields, no fake "Coming Soon" placeholders, and no manual Refresh button for state the panel syncs automatically.
3. **Calm single-column instrument:** One full-width single-column layout across narrow (`360px`–`460px`) and wide (`760px+`) Antigravity aux panes, with 3 compact icon tabs (**Monitor** | **Usage & Costs** | **Settings**), a version/update header pill, and a minimal pinned status footer.
4. **Open-source clean:** Zero Google-internal codenames or raw `*-pa.googleapis.com` endpoints anywhere in user-facing UI strings.

---

## 2. Primary User CUJs

| CUJ | User Goal | Flow in Sidecar Web UI |
| --- | --- | --- |
| **CUJ 1 — Day-0 First Run** | Install plugin, configure a provider, and start using models with minimal steps | Plugin auto-enables the local proxy launch hook once on first start (respecting symlinked dotfiles and explicit opt-outs). UI opens on **Settings** with a top platform-aware banner (`Quit (⌘Q) and reopen Antigravity` on macOS). On Google AI Studio, **`4 Neon`** and **`Helium`** are enabled by default. |
| **CUJ 2 — Model Selection** | Control which proxy models appear in Antigravity's model picker and know which to pick | Inside each configured provider card (**Google AI Studio**, **OpenAI Codex**, **Ollama Cloud**, **OpenRouter**, **OpenCode Go**, **Custom Endpoints**), multi-select **`Enabled models`** chips toggle individual models ON/OFF with instant persistence and clamped hover/focus tooltips; **OpenRouter** adds an inline **Option A+** search tray, and **Custom Endpoints** adds `Filter models…` search plus manual model fallback. |
| **CUJ 3 — Live Session Monitoring** | Verify cache hits, prompt size, call health, and session cost while coding | Once Hybrid Mode or any provider is active, UI defaults to **Monitor**: live active-model card with latest prompt context/cache bar (`ls_collector` gauges), call health dot strip (`Last N calls · no breaks`), 3 recessed `.tile` cells (`Session cache`, `Input`, `Output`), two-scope SQLite totals (**`Main session`** in the top card foot and **`Overall usage`** / whole tree in **Usage by model**). |
| **CUJ 4 — Multi-Day Usage & Cost Tracking** | Inspect spend and token trends across days, models, providers, and projects | **Usage & Costs** tab (backed by local SQLite `usage.db`) provides `Today` \| `7 days` \| `30 days` filters, `$` \| `Tokens` toggle, hero total + cache savings, stacked daily bar chart, and **`Provider`** \| **`Project`** \| **`Model`** ranked breakdowns. |
| **CUJ 5 — Multi-Backend & Quota Visibility** | Configure Google AI Studio, OpenAI Codex, Ollama Cloud, OpenRouter, OpenCode Go, Ollama Local, and Custom Endpoints alongside live quotas & spend | **Settings** stacks symmetric `.prov-card` panels inside `.provider-stack`, plus an **Antigravity** subscription quota card when signed in, Codex 5h/weekly quota bars, Ollama Cloud allowance/balance, OpenRouter's Spend & ZDR switch, OpenCode Go's usage tiles, Ollama Local discovery, and **Custom Endpoints** multi-endpoint cards with presets (**DeepSeek**) and `/models` discovery. |
| **CUJ 6 — Updates, Opt-Out & Recovery** | Check/apply updates in-panel, toggle proxy auto-start, or override plan detection | Header version pill opens `#version-popover` (**Check for updates**, **`What's New`**) and surfaces one-click **`Update`** when available; collapsed **Advanced** holds **Antigravity plan**, **Auto-check for updates**, and Unix **Local proxy** (`Disable proxy` / `Re-enable proxy`). |

---

## 3. Single-Column 3-Tab Architecture

Every viewport renders the exact same full-width single-column DOM structure — no 2-column breakpoint:

```text
+---------------------------------------------------------------+
| [mark] Antigravity Companion [v0.2.x][Update] [pulse][bars][gear] | <- Pinned Header
+---------------------------------------------------------------+
|                       width: 100%                             |
|  +---------------------------------------------------------+  |
|  | [!] Quit (⌘Q) and reopen Antigravity                    |  | <- Conditional Top Banner
|  +---------------------------------------------------------+  |    (at most 1 active)
|                                                               |
|  [Monitor tab]  Live session card (latest prompt bar, call    |
|                 health strip, 3 .tile cells, Main session     |
|                 foot) + Overall usage (whole-tree by model)   |
|                                                               |
|  [Usage tab]    Today|7d|30d + $|Tokens, hero total, stacked  |
|                 daily chart, Provider|Project|Model breakdown |
|                                                               |
|  [Settings tab] Antigravity quota card (when signed in)       |
|                 MODEL PROVIDERS (.provider-stack)             |
|                 - Google AI Studio (key + Enabled models)     |
|                 - OpenAI Codex (OAuth + Enabled models +      |
|                   Context window + 5h/weekly quotas)          |
|                 - Ollama Cloud (key + allowance/balance +     |
|                   Enabled models)                             |
|                 - OpenRouter (key + spend/limit strip + ZDR   |
|                   switch + curated/custom chips + Option A+)  |
|                 - OpenCode Go (key + Enabled models +         |
|                   5h/weekly/monthly usage limits)             |
|                 - Ollama Local (enable switch + URL + discovery) |
|                 - Custom Endpoints (DeepSeek / custom relays,    |
|                   multi-endpoint cards, /models & manual entry) |
|                 ▸ Advanced (Plan · Updates · Local proxy)     |
|                                                               |
+---------------------------------------------------------------+
|  ● Live                                            18 MB RAM  | <- Pinned Footer (36px)
+---------------------------------------------------------------+
```

### Header, Update Pill & Tab Landing Rules
- **Header (`44px`):** Brand mark + title (`Antigravity Companion`), clickable version pill opening `#version-popover` (current channel, check freshness, **Check for updates** button, and **`What's New`** highlights from `ui/src/whats_new.json`), contextual morphing **`Update`** pill / `#upgrade-popover` (one-click upgrade on `npx`/`uvx`, copyable fallback command on `direct`/`local`, automatic panel reload on Unix `execve`), and **3 icon tabs (`role="tablist"`):**
  1. **Monitor** (pulse icon) — live current-session view.
  2. **Usage & Costs** (bar-chart icon) — historical SQLite `usage.db` view.
  3. **Settings** (gear icon) — quota cards, `.provider-stack`, and collapsed **Advanced** (shows a subtle amber attention dot when inactive and user action is needed).
- **CUJ-adaptive landing:** Opens on **Monitor** whenever `hybrid_active` is true, `ls_telemetry_active` is true, or any provider is configured; opens on **Settings** on Day-0 before Hybrid Mode/telemetry is active and no provider is configured.

### Responsive Padding (Full-Width Single Column)
- **Narrow aux pane (`320px–400px`):** `padding: 10px 10px 14px`; chips wrap naturally (`gap: 5px`); tooltips clamp within `[10px, width - tipWidth - 10px]`.
- **Standard aux pane (`401px–600px`):** `padding: 10px 14px 14px`.
- **Wide aux pane (`> 600px`):** `width: 100%; padding: 14px 14px 18px` (aligned with `14px` header insets).

---

## 4. Tab-by-Tab Detailed Specification

### 4.1 Top Priority Banner Queue (At Most 1 Visible)

Rendered above the active tab's content whenever attention is needed, in strict priority order:

| Priority | Condition | Banner Title | Banner Body & Action |
| --- | --- | --- | --- |
| 0 | `standalone` / `session_expired` / `sidecarStatus === "disconnected"` / initial `loadError` | **Preview mode** / **Session expired** / **Sidecar disconnected** / **Error** | Preview notice (when opened outside Antigravity), **Reload panel** button (on `401` token mismatch after `execve` restart), or retry notice. |
| 1 | `manual_required === true` (symlinked/read-only shell profile, S8) | **One manual step needed** | Copyable `env.sh` source snippet + **Copy** & **Re-check** buttons. *(Rare; only for symlinked/read-only profiles.)* |
| 2 | `!proxy.reachable` | **Local proxy offline** | Background retry notice (platform-aware quit/reopen hint). |
| 3 | `!suppressProxySetupNags && !launcher.enabled` (Unix explicit opt-out) | **Local proxy is disabled** | Re-enable warning + inline **`Re-enable proxy`** button (transitions to Priority 4). |
| 4 | `!suppressProxySetupNags && !hybrid_active` | **macOS:** `Quit (⌘Q) and reopen Antigravity` / **Linux:** `Quit and reopen Antigravity` / **Windows:** `Your enabled models aren't loaded yet` (idle) or `Waiting for Antigravity to quit…` (pending `reopen_pending`) | **Unix:** explains how to reopen with the local proxy active. **Windows:** explains that the taskbar/regular shortcut skips Companion, offers **Reopen with Companion** (spawns detached helper; pending state shows spinner + **Cancel**), and tucks manual quit / Start Menu / taskbar-pin steps under collapsed `<details>` (`Prefer to do it yourself?`). |
| 5 | `hybrid_active && catalogRefreshReminder` | **Model list updated** *(dismissible `.banner.info`, `role="status"`)* | **macOS/Linux with LS cache force-warmed (`ls_catalog_refreshed: true`):** prompts `Reload Antigravity (⌘R or View → Reload) to update the model list.` (macOS) or `Reload Antigravity (Ctrl+R or View → Reload) to update the model list.` (Linux) and stays visible across `last_catalog_refresh_at_ms` advances until the user reloads, clicks `Dismiss`, or a higher-priority banner preempts it. **Fallback (macOS/Linux without LS warm, or Windows):** platform-aware quit & reopen hint or live wait hint (`~Xm`, `<1m`, `up to ~5m`) based on `last_catalog_refresh_at_ms`, auto-dismissing when a newer catalog poll arrives or via `Dismiss`. |

*(When `ls_telemetry_active` is true and no BYOM provider is configured, setup nags Priorities 3–4 are suppressed so built-in monitoring works cleanly without pestering the user.)*

### 4.2 Tab 1 — Monitor (Live Session)

See [`usage-accounting.md`](usage-accounting.md) for the authoritative `usage_events` two-scope invariant (`Main session` vs `Overall usage` whole-tree totals).

- **Idle / error states:**
  - `session_usage === null` (unscoped): **`Waiting for Antigravity to connect`** (`!hybrid_active` & `!ls_telemetry_active`) or **`No calls yet · waiting for your first response`** (or **`Usage log unavailable · partial`** when unreadable — never `$0.00` or `0%`).
  - `totals.requests === 0`: **`No calls yet · waiting for your first response`** (never asks to configure an API key).
- **Active state (`totals.requests > 0`):** Tracks built-in Antigravity models (`provider = "antigravity"`, `source = "builtin"`), Google AI Studio (`"gemini"`), OpenAI Codex (`"openai-codex"`), Ollama Cloud (`"ollama"`), Ollama Local (`"ollama-local"` at `$0.00`), OpenRouter (`"openrouter"`), OpenCode Go (`"opencode-go"`), and Custom OpenAI-compatible endpoints (`"custom:<endpoint_id>"`):
  1. **Live Session Card:**
     - Header: Scope title (`Main` or `Sub-agent` when focused on a child conversation) + latest call time (`HH:MM`) on the left, paired with provider badge (`Antigravity`, `AI Studio`, `OpenAI Codex`, `Ollama`, `Ollama Local`, `OpenRouter`, `OpenCode Go`, or the custom endpoint's `name`) + latest active model on the right.
     - **Latest prompt bar (`ls_collector` gauges):** Hero input token count (`148K of 1M · 15%`) + proportional stacked bar (**from cache** green · **new input** amber · **output** blue) + info icon explaining compaction windows when `max_context_tokens` is below the model's full context window.
     - **Call health strip:** `Last N calls` + compact pill strip (green = cache hit, amber = cold prompt / cache break, with optional `cache write` token count in tooltip) + summary (`no breaks` or `N breaks`).
     - **3 borderless recessed `.tile` cells (`tabular-nums`):** `Session cache`, `Input`, and `Output` derived strictly from `SessionUsage`.
     - **Main-thread cost foot:** **`Est. cost`** with an inline `ⓘ` info tooltip explaining public API list-rate estimation (or `Sub-agent of <root> · est. cost` on sub-agent focus) → `≈ $X.XX` (or `≥ $X.XX` when partially priced) + proportional cost bar + inline breakdown legend below it (`$X.XX cache · $X.XX new · $X.XX output`, folding `newInputUsd + cacheWriteUsd` into `new`, falling back to compact token shares for unpriced-only sessions and omitted when the main scope has zero calls).
  2. **Overall Usage Card (Whole Tree):**
     - Header: **`Overall usage`** + whole-tree total (`main + sub-agents` from `SessionUsage.by_model`).
     - Ranked list of models sorted by estimated USD cost descending (priced rows — including `$0.00` — before unpriced rows; ties break deterministically by `input + output` → `requests` → label/key), showing optional sub-agent cost splits when descendants exist.

### 4.3 Tab 2 — Usage & Costs (Historical Analytics via SQLite `usage.db`)

Backed by `crates/companion-core/src/usage/query.rs` (`get_usage` over `usage_events` + `agy_projects.rs` project name resolution):

1. **Filter row:** Range segmented control (**`Today`** | **`7 days`** | **`30 days`**) + unit toggle (**`$` | `Tokens`**).
2. **Summary & Daily Chart Card:** Hero total (`≈ $X.XX est. list price` or `XM total tokens`) + date anchor + summary line (`in · out · calls · % cached (≈ $saved)`) + proportional breakdown bar + interactive **stacked daily/hourly bar chart** (`role="group"`, keyboard roving `tabindex` with `ArrowLeft`/`ArrowRight`/`Home`/`End`/`Escape`, sibling dimming, and a viewport-clamped floating popover with caret showing the bucket total, optional `Peak` badge, color-coded `Cache read` / `New input` / `Output` breakdown, and calls / cache % / cache savings footer; background poll rebuilds defer while a bar popover is open).
3. **Breakdown Card:** Segmented switcher (**`Provider`** | **`Project`** | **`Model`**) with proportional horizontal bars (scaled to top row; unpriced rows render `0%` bars when any priced row exists) and per-row calls, cache %, and average latency.
4. **OpenRouter Live Pricing Overlay & Suffix-Free Model Labels (`ui/src/pricing.ts`, `ui/src/model_prices.ts`, `ui/src/placeholder_models.ts`):** Formats `"openrouter"` as `OpenRouter` (badge & full name) and `"custom:<endpoint_id>"` to each endpoint's configured `name` via `setLiveCustomEndpointsMeta()`, unwraps `custom--<endpoint_id>--<escaped>[~e<effort>]` in `unwrapRoutingSlug()`, resolves curated and historical IDs (including canonical `deepseek-v4.1-flash` and retired DeepSeek V4.1 Flash snapshots) to clean display names via `EXTRA_MODEL_DISPLAY_NAMES` and custom `manual_models` labels, and runs `stripPickerProviderSuffix()` across every `formatModelLabel()` return path so **Monitor** (`Main session`, `Overall usage`) and **Usage & Costs** never show duplicate `(OpenRouter)` / `(Ollama)` / `(AI Studio)` / `(Codex)` / `(OpenCode Go)` / `(<Endpoint Name>)` suffixes or raw slugs (preserving model variants like `(TEE)`). Overlays live `/api/v1/models` rates (`setLiveOpenRouterModelPrices`, converting per-token USD × `1_000_000`) ahead of static curated fallbacks, propagating `providerFromSlug` in `resolveModelContext()` and resolving canonical `"deepseek-v4.1-flash"` per provider (`"ollama"` → `deepseek-v4.1-flash:1214`, `"openrouter"` → `deepseek/deepseek-v4.1-flash-1214`). Dynamic/unpriced routers (`prompt == null || completion == null`) remain unpriced (`—`), `$0/$0` `:free` models resolve to `$0.00`, and missing `input_cache_read` falls back to `prompt` rate (never `$0`). A monotonic `getLiveOpenRouterPriceRevision()` feeds `computeMonitorSignature` and `computeUsageSignature` so both **Monitor** and **Usage & Costs** repaint when the catalog fetch resolves.

### 4.4 Tab 3 — Settings (Master → Detail)

Settings uses a 2-level **Master → Detail** layout (`ui/src/settings.ts`, `ui/src/settings_master.ts`, `ui/src/provider_logos.ts`):

- **Level 1 — Master List (`[data-settings-view="master"]`):** Zero-scroll 5-section grouped list with real inline brand SVG marks (`createProviderLogoSvg`, pure `document.createElementNS`, zero `innerHTML`, zero external URLs) and quiet `4px` inline quota micro-bars where quota exists:
  - **Antigravity (dedicated static read-only top section — no Level-2 Detail):** Logo, subscription status (`Google AI Pro · email`, `Loading…`, or `Unavailable`), and 2-group inline quota micro-bars (`Gemini` 5h/Wk + `Claude & GPT` 5h/Wk) with `title` hover tooltips showing reset times when present. Non-interactive (`<div>`, no `›` chevron, no drill-down; hidden when no subscription/state).
  - **Subscriptions:** **OpenAI Codex** (5h/Wk micro-bars), **OpenCode Go** (`5h`/`Wk`/`Mo` micro-bars), and **Ollama** (unified `N models (cloud)` / `N models (local)` / `N models (cloud & local)` / `Not set` status + Cloud `Inc`/`Extra`/`Ses`/`Wk` micro-bars).
  - **Pay-as-you-go:** **Google AI Studio** (single-line, no placeholder bars), **OpenRouter** (`Cap` spend/credit micro-bar or `1d`/`30d` spend with hover tooltips + `ZDR` indicator), and promoted **DeepSeek** (`data-settings-row="deepseek"`, real brand logo, backed by the existing DeepSeek `custom_endpoints` entry matched strictly by official `deepseek.com` / `*.deepseek.com` `base_url` with `id === "deepseek"` / `preset === "deepseek"` as tie-breakers — `<N> model(s)` / `Disabled` / `Not set`, live right-aligned `Balance` currency telemetry from `GET /user/balance` with `Topped up`/`Granted` hover tooltips and `.is-danger` when unavailable/empty — no fake progress bar; both Add and Edit render a streamlined **`DeepSeek API key`**-only form hiding presets, Display name, Base URL, and Advanced capabilities while preserving them on save/test; Level-2 Detail renders a compact **`Balance`** strip).
  - **Custom Endpoints:** One row per remaining configured custom endpoint (excluding the single promoted DeepSeek entry so it is never duplicated; vendor logo matched via `DOMAIN_LOGO_REGISTRY` + `customHint`, clean `<N> model(s)` / `Disabled` status without `· Loopback`, `›`) plus `+ Add OpenAI-compatible endpoint` (sticky header **`Add custom endpoint`**, promoted presets hidden from the preset bar; hidden when total configured endpoints reach `MAX_CUSTOM_ENDPOINTS = 16`). No placeholder quota bars.
  - **General & Advanced (2 non-overlapping rows):** `Auto-check for updates` (inline `.ui-switch.is-ok` toggle on Level 1 ONLY) and `Advanced` (concise summary e.g. `Auto · Proxy active` on Unix or `Auto` on Windows, `›` → Detail).
- **Level-1 Quota Micro-Bar Rules:** Neutral muted fill when healthy (`> 20%`), amber (`.is-warn`, `<= 20%`), red (`.is-danger`, `<= 5%` / `0%`). Reset countdowns live in Level-2 Detail for configurable providers and in `title` hover tooltips on the static Antigravity Level-1 card. AI Studio and Custom Endpoints render zero placeholder bars.
- **Level 2 — Sticky Detail Header & Persistent Provider Views:** Clicking any configurable row slides into a sticky `← Settings | [Logo] <Title>` Detail header wrapping persistent provider controllers (preserving input focus, drafts, confirm states, OpenRouter search tray, and deferred quota renderers). Single-provider Detail views (`gemini`, `codex`, `openrouter`, `opencode-go`, single `custom` endpoint) apply `.is-single-provider-detail` to suppress redundant card `<h3>` titles right below the sticky header, while unified `ollama` keeps `Ollama Cloud` and `Ollama Local` sub-headers. `← Settings`, `Escape`, `Alt+ArrowLeft`, or clicking the already-active `Settings` tab pops back to Master (with `Escape` closing higher overlays/trays first). `focusKeyInput()`, `focusOllamaKeyInput()`, and `focusOpenRouterKeyInput()` auto-drill into their target provider. Deleting an active custom endpoint auto-pops back to Master.

#### Antigravity Subscription Summary Card (Level 1 in `ui/src/settings_master.ts`, helpers in `ui/src/antigravity_quota.ts`)
- Rendered as a static, read-only card at the top of the Settings Master list (no Level-2 Detail view) from `antigravity_subscription` and `antigravity_subscription_state` (`"loading" | "ready" | "unavailable"`):
  - **`ready` (`antigravity_subscription` populated):** Shows `tier_name` (and optional redacted/scoped email badge) plus model-group `5-hour limit` / `Weekly limit` tiles. When a group's `weekly` bucket is exhausted (`<= 0%`), the `5h` bucket is capped at `0%` (`disabled: true`) while preserving `resets_at_ms`.
  - **`loading` (initial sidecar LS fetch in flight):** Renders a calm placeholder (`Loading…` pill + `Loading usage limits…` note) so the card does not pop in above **Google AI Studio** once the LS responds (coerced to hidden if the sidecar becomes `session_expired` or `disconnected` before data arrives).
  - **`unavailable` (cold LS failure or `Unauthenticated`):** Renders `Unavailable` pill + `Usage limits unavailable` note while the cache retries after its `15s` error TTL (transient errors after a `ready` fetch preserve the last loaded tiles).
  - **Hidden (`None` / standalone / `Ok(None)`):** Omitted on standalone runs and when the LS authoritatively reports no consumer quota (organization/pay-as-you-go/signed out).

#### Section A — `Model providers` (`.provider-stack`)
All provider cards share the symmetric compact `.prov-card` anatomy (`.prov-hdr`, right-aligned `.prov-actions`, `Enabled models` hidden until configured/enabled, clamped tooltips, inline 2-click `Clear` / `Sign out` confirmation with `.confirm-row` on credentialed cards):

1. **`Google AI Studio` (`auth/gemini.json`):**
   - Write-only `#gemini-api-key` input + **`Get API key ↗`** + **`Save`** / **`Test`** / **`Replace`** / **`Clear`**.
   - **Curated `Enabled models`:** **`4 Carbon`** (OFF), **`4 Neon`** (ON), **`Helium`** (ON), **`4 Hydrogen`** (OFF), **`4 Argon`** (OFF), **`3.8 Flash`** (OFF).
2. **`OpenAI Codex` (`auth/codex.json`, `ui/src/codex_settings.ts`):**
   - One-click **`Sign in with ChatGPT ↗`** (loopback PKCE `127.0.0.1:1455` + inline copy/paste callback fallback), **`Test`**, **`Sign out`**, **Curated `Enabled models`:** **`6.3 Astra`** (ON), **`6.2 Sol`** (ON), **`6.1 Terra`** (OFF), **`6 Luna`** (OFF), a **`Context window`** selector (`258k` Recommended / `500k` Medium / `784k` Max with an `(i)` tooltip explaining the `>272k` long-context tier, `"Compacts at ..."` / `"Saved · ..."` status, and the Priority 5 catalog refresh reminder banner via `ls_catalog_refreshed` on save), and live **5-hour / Weekly** quota tiles (`codex-quota.db`).
3. **`Ollama` (unified Cloud + Local Detail view — `auth/ollama.json` + `providers.ollama_local`):**
   - Groups **Ollama Cloud** and **Ollama Local** inside a single `"ollama"` Detail view (with one unified row on Level-1 Master showing `N models (cloud)` / `N models (local)` / `N models (cloud & local)` / `Not set` status and Cloud `Inc`/`Extra`/`Ses`/`Wk` micro-bars).
   - **Ollama Cloud:** Write-only API key input + **`Get API key ↗`** + **`Save`** / **`Test`** / **`Replace`** / **`Clear`**, live **Included credits / Purchased balance** quota card (`ollama-quota.db`), and **12 Curated `Enabled models`:** **`DeepSeek V4.1 Flash`** (ON), **`Gemma 4 31B`** (ON), **`GLM-5.3`** (ON), **`Kimi K3.1 Pro`** (ON), plus optional `DeepSeek V4 Pro`, `GLM-5.3 Flash`, `GPT-OSS 120B`, `Hy4`, `MiMo V2.6 Pro`, `MiniMax M3.1 Flash`, `Mistral Large 4`, and `Muse Spark`.
4. **`OpenRouter` (`auth/openrouter.json`, `ui/src/openrouter_settings.ts`, `ui/src/openrouter_limits.ts`):**
   - **Header & write-only key flow:** Symmetric `.prov-card[data-provider="openrouter"]` with `Not set` / masked hint (`sk-o...abcd`) + optional `Free tier` tag (`is_free_tier`), write-only `#openrouter-api-key` input, **`Get API key ↗`** (`openrouter.ai/keys`), **`Save`** / **`Test`** / **`Replace`** / **`Clear`** (inline 2-click confirm). Lazy-fetches `/_api/get_openrouter_models` (`{ scope: "all" }`) and `/_api/get_openrouter_key` on transition to configured, Save, Test, manual Refresh, or outage Retry (never on every 10s `get_settings` poll).
   - **6-state responsive `/api/v1/key` Spend & Credit Limit strip (`ui/src/openrouter_limits.ts`):** Omitted when unconfigured. Uses `.quota-grid.cols-3` (`3-col` at `> 400px`; `2+1` wrap at `<= 400px` via `@container companion` so the 3rd tile spans full width without truncation):
     - *Limited key (`limit_usd != null`):* `Today` · `This Month` · `Key Limit` (`$R.RR left of $L`, `% left`, remaining `.quota-fill` bar with threshold tones, plus `limit_usd <= 0` and null-remaining guards preventing `NaN`). Hover/focus popover explains reset cadence and `include_byok_in_limit`.
     - *Unlimited key (`limit_usd == null`):* `Today` · `7 Days` · `30 Days` with **zero fill bar**.
     - *BYOK & stale states:* Surfaces `+$Y.YY BYOK` captions when non-zero; stale errors preserve last-known tiles in `.is-disabled` tone alongside a muted error note (or error note alone when uncached).
   - **Tier 3 `Zero Data Retention (ZDR)` switch & `(i)` popover:** Placed between the Spend strip and `Enabled models` (`role="switch"`, persisted via `save_settings` `providers.openrouter.zdr_only`). Subtitle displays **`"Enforces ZDR on requests · blocks non-ZDR models"`** when ON and **`"Standard & ZDR endpoints"`** when OFF. Hover/focus `(i)` button reuses the shared `#quota-popover` to explain outbound `provider: { zdr: true, data_collection: "deny" }`, HTTP `404` fail-closed routing, `ZDR` vs `ZDR*` (Safety Retention on Self-Serve vs Enterprise), and BYOK `declared_zdr`. Cold-start `/endpoints/zdr` outages display `.or-zdr-banner` (`"⚠ ZDR endpoint list unavailable — outbound requests still enforce ZDR"` + `Retry`); warm-stale caches show a muted stale note.
   - **Curated + custom chips & non-destructive ZDR warnings:** Displays the 8 curated frontier models (**`Claude Opus 5.5`**, **`Claude Sonnet 5.5`**, **`GPT-6.3 Astra`**, **`Gemini 4 Neon`**, **`Kimi K3.1 Pro`**, **`DeepSeek V4.1 Flash`** ON; **`GLM-5.4`**, **`Qwen4 Max`** optional) followed by custom pinned chips (`.m-chip.is-custom`) and a manual catalog refresh button (`↻`). **`DeepSeek V4.1 Flash`** uses canonical config ID `"deepseek-v4.1-flash"` across Ollama Cloud, OpenRouter, and OpenCode Go; `toOpenRouterCatalogUpstreamId` maps it to OpenRouter's latest concrete upstream (`deepseek/deepseek-v4.1-flash-1214`) for live ZDR, pricing (`getModelListPrice(id, "openrouter")`), and `1M` context tooltips, while `toOpenRouterConfigModelId` deduplicates tray/custom toggles onto canonical `"deepseek-v4.1-flash"` (leaving `:tee`/`:free` modifiers as independent custom chips). When `zdr_only && zdr_fetched`, non-ZDR enabled chips show amber `⚠ No ZDR` (or `⚠ ZDR unverified` for uncached custom slugs; `ZDR*` for safety-retention-only models) without deleting user chips; cold-start outages suppress false chip warnings.
   - **Option A+ inline search & auto flip-above flex-column tray:** `<input id="or-inline-search" role="combobox">` reveals `.or-tray` as a strict flex-column container (`.or-tray-bar` `flex: none` + `.or-results` `flex: 1 1 auto; min-height: 0; overflow-y: auto` + optional `.or-hint-banner` `flex: none`), guaranteeing `firstRow.top >= trayBar.bottom` in both `.is-below` and `.is-above`. Auto-flips above when `spaceBelow < 240 && spaceAbove > spaceBelow` (with hysteresis) and drives `ArrowDown`/`ArrowUp` scrolling via `list.scrollTop` (never `scrollIntoView()`). Tray header pairs `[Coding-ready N | All M]` with 3 nowrap pills: `[Vision]`, `[ZDR]` (locked `[🔒 ZDR]` when Tier 3 ON; filter-only tip + `Enable ZDR` when OFF; disabled without zeroing rows on cold-start outage), and `[:free]` (auto-disabled and cleared whenever ZDR is active). Rows show `<ctx> · <$/1M>`, `[+ Add]`/`[✓ Added]`, and compact badges (`ZDR`, `ZDR*`, `TEE`, `Vision`/`Text-only`, `Think`, `Free`, and amber `⚠ <reason>` in `All` scope), plus a hidden-match `[Show all]` footer and exact `<org>/<model>` custom-slug add fallback.
5. **`OpenCode Go` (`auth/opencode-go.json`):**
   - Write-only API key input + **`Get API key ↗`** + **`Save`** / **`Test`** / **`Replace`** / **`Clear`**, **`Enabled models`** chips from the live OpenCode Go catalog (defaults **`Kimi K3.1 Pro`** and **`DeepSeek V4.1 Flash`**; catalogs over 10 models collapse to the selected + primary subset with an inline **`Show all N models`** / **`Show fewer`** toggle), and **Usage limits** tiles (**5h** / **Weekly** / **Monthly**, same widget and thresholds as Codex) refreshed quietly on load, after **Test**, and when Settings opens (at most once a minute). See [`opencode-go-provider.md`](opencode-go-provider.md).
6. **`Ollama Local` (`providers.ollama_local`, `ui/src/ollama_local_settings.ts`):**
   - Keyless card with header status pill (`Off` / `Connected · N models` / `Offline`), **`Test`** button, and shared `.ui-switch.is-ok` enable switch (zero discovery polling while Off). When enabled, reveals a compact form for the Ollama server URL (default `http://127.0.0.1:11434`; loopback `http://` or remote `https://` only) + optional `Context override` (`num_ctx`) input, followed by **`Enabled models`** chips populated via `/_api/get_ollama_local_models` + manual **`↻`** refresh. Chips show `$0.00` rate tooltips with quantization/context metadata, non-blocking `No tools` / `Missing` badges, and collapse lists over 10 models behind **`Show all N models`** / **`Show fewer`**. See [`ollama-local-provider.md`](ollama-local-provider.md).
7. **`Custom Endpoints` (`providers.custom_endpoints[]`, `auth/custom-<id>.json`, `ui/src/custom_endpoints*.ts`):**
   - Multi-endpoint Settings card supporting up to `16` OpenAI-compatible `/chat/completions` endpoints (`M1200..=M1299` picker slots) across 4 states: (1) **Add / Edit Endpoint Form** with quick presets (`Custom`, `DeepSeek`), Display Name + auto-derived read-only Endpoint ID badge (locked on Edit), Base URL with empty-path-`/v1` & custom-prefix preservation hint, optional/replaceable API key (`C3` immediate draft clearing on Save/Cancel/Remove) + preset key portal link, **`Test Connection`**, **`Save & Fetch Models`**, and **`Cancel`**; (2) **Configured Endpoint Cards** with URL badge, enable switch, status, **`Refresh /models`**, **`Test`**, **`Edit`**, **`Remove`**, and suffix-free model checklist; (3) **Large Catalog Search** (`Filter models…` preserving hidden selections); and (4) **No-`/models` Manual Fallback** with non-blocking banner, Manual Model ID + optional Display Name entry, and subtle Advanced Capabilities toggle (`reasoning_content` echo, `reasoning_effort`). Triggers `createCatalogRefreshReminder` on save/delete. See [`custom-openai-endpoints.md`](custom-openai-endpoints.md).
- **0-models pause:** Unchecking all models on any provider shows a non-destructive notice with a one-click **`Restore defaults`** button.

#### Quota Threshold Colors (`ui/src/codex_limits.ts`, `ui/src/style.css`)
- Quota tiles and bars apply semantic threshold classes based on remaining percentage:
  - **Healthy (`> 20%`):** Default accent tone.
  - **Warning (`<= 20%` and `> 5%`):** `.is-warn` amber tone.
  - **Danger (`<= 5%` or `<= 0%`):** `.is-danger` red tone.
  - **Disabled / capped:** `.is-disabled` muted tone.

#### Section B — `Advanced` Detail (`Plan · Local proxy`)
In Master view, **`Auto-check for updates`** toggles inline directly on Level 1 (hidden inside Level-2 `Advanced` when `setForceOpen(true)`), and the single **`Advanced`** row navigates into the expanded **`Advanced`** Detail view (`.adv-details.is-detail-flat`) containing:
1. **`Antigravity plan`:** `Auto` (with resolved `Organization`/`Personal` badge) / `Personal` / `Organization`.
2. **`Auto-check for updates`:** Live toggle persisting `config.check_for_updates` (disabled with explanation when `AGY_COMPANION_NO_UPDATE_CHECK` or `CI` is set).
3. **`Local proxy`** *(Unix only; hidden on Windows)*: Status badge (`Active` / `Reopen Antigravity` / `Disabled` / `Manual`), **`Re-check`** (when manual), or **`Disable proxy`** / **`Re-enable proxy`**.

### 4.5 Pinned Footer (`36px`) & Automatic Sync
- **Left status trigger (`<button aria-expanded aria-controls="status-popover">`):** Healthy green dot + **`Live`**, or amber dot (**`Proxy offline · Retrying…`**, **`Proxy disabled`**, **`Reopen needed`**). Opens the anchored **Proxy health** popover (`Address`, `Plan`, `Version`, `Memory`, and `Issue` when unhealthy).
- **Right-side memory indicator:** Quiet `XX MB RAM` when `proxy_rss_bytes` is available (hidden offline).
- **Automatic polling:** Visibility-aware background polling (`1_000ms` quick poll while `antigravity_subscription == null && antigravity_subscription_state === "loading"`, `2s` while Codex OAuth login is pending, `10s` healthy while visible, paused while hidden, throttled re-check on focus/visibility, `3s → 5s → 10s` unhealthy backoff) with `snapshotEpoch` stale-drop and write lockout.

---

## 5. Sidecar Web UI API & Security Invariants (`S1–S8`)

- **Transport (`ui/src/transport.ts` → `crates/companion-cli/src/sidecar_ui/`):** Same-origin `POST /_api/*` with `X-Sidecar-Token` (`401` on mismatch) and `Content-Type: application/json` (`415` otherwise): `get_settings`, `get_usage`, `save_settings`, `test_connection`, `set_launcher_integration`, `reopen_with_companion`, `cancel_reopen_with_companion`, `start_codex_login`, `cancel_codex_login`, `complete_codex_login`, `disconnect_codex`, `get_openrouter_models`, `get_openrouter_key`, `get_ollama_local_models`, `get_opencode_go`, `save_opencode_go`, `test_opencode_go`, `save_custom_endpoint`, `delete_custom_endpoint`, `discover_custom_models`, `test_custom_endpoint`, `get_update_status`, `check_update`, and `start_upgrade`.
- **S5 Pure DOM & Strict CSP:** Zero `innerHTML`, `outerHTML`, `document.write`, `eval`, `localStorage`, `window.confirm`, or external CDN tags; bundle (`ui/dist/index.html`) stays `< 512,000` bytes; UI tests live outside `ui/src/` in `ui/tests/`.
- **S1–S4, S6–S8:** Loopback `127.0.0.1` binding only, redacted `SettingsSnapshot` (zero plaintext secrets), `#[serde(deny_unknown_fields)]` on mutations, `AuthStore` `0600` atomic writes, `fs_safe` symlink/FIFO guards, and zero-compression canonical Gemini proxy streaming.

---

## 6. UI Module Architecture & Provider Composition

### 6.1 Module Layout (`ui/src/` & `crates/companion-cli/src/sidecar_ui/`)
- **Entry & Shell (`main.ts`, `app.ts`):** `main.ts` imports `./style.css` and invokes `mountApp()` exported from `app.ts` (so tests import and mount `mountApp({ root })` directly without side effects or CSS hooks). `app.ts` wires shell mounting, tab selection, `applySnapshot`, `refreshSettings`, banners/header/footer updates, `LifecycleController`, and `UpgradePoller`.
- **Contracts, Catalogs & Decoders (`types.ts`, `catalogs.ts`, `decoder_primitives.ts`, `decoders.ts`, `usage_decoders.ts`):** Pure TS interfaces in `types.ts` (with zero internal codename tokens), curated catalogs and defaults in `catalogs.ts`, acyclic runtime guard primitives in `decoder_primitives.ts`, snapshot/provider/update decoders in `decoders.ts`, and `UsageSummary` / `SessionUsage` decoders in `usage_decoders.ts`.
- **Provider Composition (`provider_card.ts`, `provider_actions.ts`):** `provider_card.ts` exports `createApiKeySection` (`getKeyVisibility: "when-editing" | "when-unconfigured"`, `feedbackTarget: "split-inline-and-line" | "status-line"`) and `createModelChipStrip` (`feedbackPlacement: "count" | "status-line"`, focus-safe in-place updates). `provider_actions.ts` exports `createProviderActions` unifying Gemini, Ollama, OpenRouter, and Codex mutations, test-connection handlers, OAuth flows, and feedback timers.
- **Settings & Tab Controllers (`settings.ts`, `codex_settings.ts`, `openrouter_{catalog,search_tray,settings}.ts`, `opencode_go.ts`, `ollama_local_settings.ts`, `custom_endpoints*.ts`, `advanced_settings.ts`, `usage_loader.ts`, `upgrade_poller.ts`, `update_header.ts`):** `SettingsViewActions` contains **Advanced-only** callbacks (`AdvancedSettingsActions`), while `createSettingsView` composes `advanced`, `providers` (`ProviderActionSet`), `openCodeGo`, `ollamaLocal`, and `customEndpoints` (`custom_endpoints.ts`, `custom_endpoints_form.ts`, `custom_endpoints_actions.ts`, `custom_endpoints_decoders.ts`). `usage_loader.ts` isolates two-tier Usage tab SWR caching (soft stale-marking on sibling-range deltas vs hard eviction on `companion-refresh` and `session_expired`, bounded by TTL, local-date rollover, and `1d <= 7d <= 30d` monotonicity) and `try/catch` / `destroy()` settlement guards; `upgrade_poller.ts` isolates `/_api/get_update_status` upgrade polling.
- **Rust Sidecar Host (`crates/companion-ui/src/custom_endpoints.rs`, `crates/companion-cli/src/sidecar_ui/{mod,caches}.rs`):** `companion-ui/src/custom_endpoints.rs` handles atomic rollback on `save_custom_endpoint` / config-before-auth `delete_custom_endpoint`, `/models` discovery, and connection tests; `caches.rs` owns `SessionUsageCache`, `OllamaBalanceCache`, `RefreshResetGuard`, and `AntigravitySubscriptionCache`; `CompanionUiServer::ls_refresh_readiness` drives lightweight macOS LS catalog readiness checks without full snapshot assembly.

### 6.2 Adding Provider #N Recipe
1. Define the redacted config/status fields in Rust (`RedactedConfig` / sidecar endpoints) and sync pure TS interfaces in `ui/src/types.ts`, static catalog/defaults in `ui/src/catalogs.ts`, and strict runtime decoders in `ui/src/decoders.ts`.
2. Add any provider busy flags to `isWriteInFlight(state, excludeOpenCodeGo)` in `ui/src/state.ts` and update `hasConfiguredByomProvider` / `chooseInitialTab` / `needsSettingsAttention` when adding a BYOM provider.
3. Compose UI controls via `createApiKeySection` + `createModelChipStrip` from `ui/src/provider_card.ts` (reusing shared `.ui-switch.is-ok` rather than per-provider switch CSS) and wire mutations through `createProviderActions` in `ui/src/provider_actions.ts` (bumping `snapshotEpoch` before and on completion of writes, keeping `SettingsViewActions` Advanced-only).
4. Add Rust↔TS golden wire fixtures in `ui/tests/fixtures/*.json` with matching round-trip tests in `crates/companion-ui/src/tests/` and `ui/tests/protocol.test.ts`.

### 6.3 Concurrency, Draft-Clearing & Focus-Safety Contracts
- **Unified write lockout:** All banners, header updates, background `get_settings` polls, and provider controls gate through `isWriteInFlight(state, excludeOpenCodeGo)` (excluding `opencodeGoBusy` only for OpenCode Go's own external-busy check so mid-flight mutations cannot self-latch).
- **Epoch & race guards:** `snapshotEpoch` drops stale background polls; `UpgradePoller` and `applyUpdateStatus` bump `snapshotEpoch` and retain `optimisticUpdate` when `state === "failed"` meets a stale `"available"` snapshot; `pendingHostRefresh` queues at most one follow-up `get_settings` when `companion-refresh` arrives during an active refresh; `test_connection` handlers check `pendingFeedback` identity and post-`await` `isDestroyed()` before updating feedback or quota; `UsageLoader` wraps `callGetUsage` in `try/catch` and sets an internal `destroyed` flag in `destroy()`.
- **Draft clearing (`C3`):** Opening `Clear` or succeeding on clear/disconnect wipes `*ApiKeyDraft` and DOM input values; `applySnapshot` wipes drafts **only** on `configured → unconfigured` transitions so Day-0 typing survives background 10s polls.
- **Focus- & popover-safe polls:** All five quota views share `createDeferredQuotaRenderer` (deferring DOM rebuilds while `isQuotaPopoverOpenInside(body)` or focus sits inside `body`, committing on `onQuotaPopoverHide` / `focusout` only once focus leaves `body`), `createModelChipStrip` updates `aria-checked`/`disabled` in place, and OpenRouter's search tray syncs `lastTraySig` across open/filter changes.
