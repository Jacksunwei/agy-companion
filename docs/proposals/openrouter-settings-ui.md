---
status: proposed
last_verified: 2026-12-08
---

# OpenRouter Settings UI Design Options

> **Status:** Proposed (Awaiting Human Decision — Zero `ui/` Changes Landed Yet)
> **Scope:** Aux Panel **Settings** tab UX for the OpenRouter `.prov-card` inside the single-column `.provider-stack` — specifically (1) the shared 3-tile Spend & Credit Limit strip backed by `GET /api/v1/key`, and (2) four concrete design options for discovering and toggling models across OpenRouter's 300+ model catalog.
> **Backend Prerequisite:** Specified in [`docs/design/openrouter-provider.md`](../design/openrouter-provider.md) and [ADR 0002](../decisions/0002-chat-completions-adapter-and-openrouter.md). All backend contracts (`save_settings`, `test_connection(OpenRouter)`, `POST /_api/get_openrouter_models`, `POST /_api/get_openrouter_key`, and `SettingsSnapshot::openrouter_key_status`) support every option below without backend rework.

---

## 1. Design Constraints & Guardrails

Any OpenRouter Settings card must satisfy [`.agents/rules/product-ux.md`](../../.agents/rules/product-ux.md), [`docs/design/aux-panel-ui.md`](../design/aux-panel-ui.md), and Security Invariant **S5**:

1. **Narrow single-column `.provider-stack` ergonomics:** Must read cleanly from `360px` (docked side panel) to `760px+` (full-page sidebar) with zero horizontal overflow, zero narrow centered boxes, and zero multi-column dashboard sprawl.
2. **Zero AI slop & no speculative modals:** Prefer direct inline controls and native Baseline web platform primitives (`popover`, `<details>`, `:has()`, `light-dark()`) over custom modal overlays, pagination wizards, or redundant metadata.
3. **S5 pure-DOM & bundle budget:** Zero `innerHTML`, zero external `<script>`/`<link>` tags, zero third-party UI libraries, `fetch(` restricted strictly to same-origin `/_api/*` in `ui/src/transport.ts`, and `ui/dist/index.html` kept well below the single-file bundle cap.
4. **Day-0 zero-friction defaults:** Pasting an OpenRouter API key should immediately enable a capability-ordered curated starter set (`(OpenRouter)` suffix + per-family SVG icons) with zero mandatory browsing step, while still unlocking any of OpenRouter's 300+ models on demand.
5. **Spend/limit semantics (not rolling subscription windows):** Unlike OpenAI Codex and Ollama Cloud (which report rolling 5h/weekly quota percentages), OpenRouter is credit- and spend-based via `GET /api/v1/key` (`limit`, `limit_remaining`, `limit_reset`, `usage_daily`, `usage_weekly`, `usage_monthly`, `byok_usage*`, `is_free_tier`, `free_model_daily_requests`).

---

## 2. Shared Component: 3-Tile Spend & Credit Limit Strip (`GET /api/v1/key`)

Across all four catalog options below, the top of the OpenRouter `.prov-card` reuses the compact tile grid aesthetic of `.codex-limits` (`ui/src/codex_limits.ts`) adapted to OpenRouter's spend and credit-limit fields:

```text
┌────────────────────────────────────────────────────────────────────────┐
│ [OR] OpenRouter                       ● Connected · Key active  [Test] │
├────────────────────────────────────────────────────────────────────────┤
│ API Key: [ ●●●●●●●●●●●●●●●●●●●● ]  [Save] [Clear]                      │
├────────────────────────────────────────────────────────────────────────┤
│  Today          This Month        Key Limit (Monthly)                  │
│  $1.42          $18.60            $31.40 left of $50.00  [████░░░ 37%] │
│  (+ $0.85 BYOK)                   Free tier: 1,000 req/day             │
└────────────────────────────────────────────────────────────────────────┘
```

### Spend / Limit Strip State Matrix (Zero Empty Placeholder Boxes)

| Key State (`GET /api/v1/key`) | Rendered Strip | Visual & Copy Rules |
| --- | --- | --- |
| **Unconfigured (no key)** | *(Strip omitted)* | Card shows API key input + `[Save]` only — no empty quota tiles. |
| **Limited key (`limit != null`)** | 3 tiles: `Today` (`usage_daily`), `This Month` (`usage_monthly`), `Key Limit` (`$remaining left of $limit` + progress bar) | Progress bar reuses `.codex-limit-bar` threshold palette (amber `>= 80%` used, red `>= 95%` used) and labels `limit_reset` (`Daily` / `Weekly` / `Monthly`) when present. |
| **Unlimited key (`limit == null`)** | 3 spend tiles: `Today` (`usage_daily`), `7 Days` (`usage_weekly`), `30 Days` (`usage_monthly`) | Never renders a fake 0% / 100% progress bar when no credit limit exists on the key. |
| **BYOK active (`byok_usage_monthly > 0`)** | Compact muted sub-caption `+$X.XX BYOK` under the matching spend tile | Tooltip notes whether `include_byok_in_limit` counts BYOK inference against `Key Limit`. |
| **Free tier (`is_free_tier == true`)** | Compact badge `Free tier · 50 req/day` (or `1,000 req/day` when funded) beside connection status | Keeps free-model daily request headroom visible without adding a 4th tile. |
| **Stale / transient `/api/v1/key` error** | Retains last-known tiles with subtle muted timestamp/stale hint | Matches `codex-quota.db` & `ollama-quota.db` non-blocking stale-while-revalidate UX. |

---

## 3. Four Concrete Model-Catalog UX Options (300+ Models in `.prov-card`)

### Option A (Recommended): Curated Starter Chips + Inline Search-to-Add Combobox

Keep the resting card height identical to **Google AI Studio**, **OpenAI Codex**, and **Ollama Cloud** by rendering the curated starter models (plus any user-pinned custom models) as toggle chips, with a single compact inline search input (`Search 300+ OpenRouter models…`) underneath. Typing filters the cached `/api/v1/models` list in-place (top 8 matches showing context length, live prompt/completion pricing per 1M tokens, and capability badges) with a one-click `[+ Add]` button to pin any model into the chip row. Toggling off a custom non-curated chip removes it; `"Restore defaults"` resets to the curated starter set (matching existing provider cards).

```text
┌────────────────────────────────────────────────────────────────────────┐
│ Models in Antigravity picker (6 enabled)          [↻ Refresh catalog]  │
│  [✓ Claude Opus 4.6]  [✓ Claude Sonnet 4.6]  [✓ GPT-5.4]               │
│  [✓ Gemini 3.1 Pro]   [✓ DeepSeek R1]        [✓ Qwen3 Coder]           │
│                                                                        │
│  [ 🔍 Search 300+ OpenRouter models (e.g. llama, deepseek, :free)... ] │
│  ┌──────────────────────────────────────────────────────────────────┐  │
│  │ deepseek/deepseek-v3.2      164k · $0.28/$0.42 · tools   [+ Add] │  │
│  │ meta-llama/llama-4-maverick 1M   · $0.18/$0.60 · vision  [+ Add] │  │
│  │ qwen/qwen3-235b:free        131k · Free        · think   [+ Add] │  │
│  └──────────────────────────────────────────────────────────────────┘  │
└────────────────────────────────────────────────────────────────────────┘
```

- **Pros:**
  - Pure vertical flow — zero modals, zero popover viewport-clipping hazards at `360px`, zero extra routes.
  - Immediate Day-0 value (curated frontier models active as soon as the key is saved).
  - High discovery across all 300+ models by vendor, capability, or `:free`, with live `/api/v1/models` pricing visible *before* adding a model.
  - Lean vanilla DOM footprint (~150 LOC TypeScript, small bundle delta, zero `innerHTML`, full `↑`/`↓`/`Enter`/`Esc` keyboard navigation).
- **Cons:**
  - Optimized for search-first selection rather than scrolling all 300+ models visually without typing.

---

### Option B: Pinned Model Chips + Native HTML `popover="auto"` Filterable Browser

Show only pinned/enabled chips inside `.prov-card`, paired with a `Browse catalog (300+)…` trigger button that opens a light-dismiss native HTML `popover="auto"` anchored to the card containing a search box, quick filter pills (`All`, `Free`, `Reasoning`, `Vision`, `Tools`), and top-30 sliced rows.

```text
┌────────────────────────────────────────────────────────────────────────┐
│ Models in Antigravity picker (6 enabled)    [Browse catalog (312)...]  │
│  [✓ Claude Opus 4.6]  [✓ Claude Sonnet 4.6]  [✓ GPT-5.4]               │
│  [✓ Gemini 3.1 Pro]   [✓ DeepSeek R1]        [✓ Qwen3 Coder]           │
└────────────────────────────────────────────────────────────────────────┘
           ┌──────────────────────────────────────────────────────────┐
           │ [ 🔍 Filter models... ]   [All] [Free] [Think] [Vision]  │
           │ ☐ deepseek/deepseek-v3.2      164k · $0.28/$0.42 · tools │
           │ ☐ meta-llama/llama-4-maverick 1M   · $0.18/$0.60 · vision│
           │ ☐ qwen/qwen3-235b:free        131k · Free        · think │
           └──────────────────────────────────────────────────────────┘
```

- **Pros:**
  - Ultra-compact `.prov-card` height when not actively browsing.
  - Quick filter pills (`Free`, `Reasoning`, `Vision`, `Tools`) help users explore unfamiliar models without memorizing keywords.
  - Uses native Baseline `popover="auto"` light-dismiss semantics.
- **Cons:**
  - `popover` anchoring inside narrow `360px` Antigravity side-panel Webviews can clip near scroll/viewport edges and requires extra positioning & scroll-containment care.
  - Roughly double the DOM & CSS complexity of Option A.

---

### Option C: Curated Chips + Collapsible `<details>` / `<datalist>` Quick-Add (Minimalist)

Render the curated starter chips identically to Ollama Cloud, plus a collapsed `<details>` disclosure (`Add custom OpenRouter model ID`) containing a plain text input bound to a native `<datalist>` populated from `/api/v1/models` and an `[Add]` button.

```text
┌────────────────────────────────────────────────────────────────────────┐
│ Models in Antigravity picker (6 enabled)          [↻ Refresh catalog]  │
│  [✓ Claude Opus 4.6]  [✓ Claude Sonnet 4.6]  [✓ GPT-5.4]               │
│  [✓ Gemini 3.1 Pro]   [✓ DeepSeek R1]        [✓ Qwen3 Coder]           │
│                                                                        │
│  ▸ Add custom OpenRouter model ID                                      │
└────────────────────────────────────────────────────────────────────────┘
```

- **Pros:**
  - Smallest possible code & bundle footprint (~80 LOC TypeScript).
  - Zero custom combobox keyboard/focus management (delegated entirely to native `<datalist>`).
- **Cons:**
  - Chromium `<datalist>` popups cannot cleanly render rich multi-column price, context window, and capability previews (`$0.28/$0.42 · 164k · tools`).
  - Weak discovery for users who want to compare OpenRouter model costs or hunt for `:free` models without opening `openrouter.ai` in another tab.

---

### Option D: Full Collapsible Provider-Grouped Catalog Drawer / Accordion

Expand an accordion inside `.prov-card` (or temporarily replace the Settings view with a sub-view) grouping all 300+ models by upstream provider (`Anthropic`, `OpenAI`, `Google`, `DeepSeek`, `Meta`, `Qwen`, `Mistral`, `xAI`, ...) with per-row checkboxes and pricing columns.

```text
┌────────────────────────────────────────────────────────────────────────┐
│ Models in Antigravity picker (6 enabled)          [↻ Refresh catalog]  │
│  ▾ Anthropic (14)                                                      │
│    [✓] claude-opus-4.6           200k · $15/$75  · think · vision      │
│    [✓] claude-sonnet-4.6         200k · $3/$15   · think · vision      │
│  ▸ OpenAI (28)                                                         │
│  ▸ Google (19)                                                         │
│  ▸ DeepSeek (11)                                                       │
│  ▸ Meta (24)  ... (20+ vendor groups)                                  │
└────────────────────────────────────────────────────────────────────────┘
```

- **Pros:**
  - Full zero-typing browseability across every vendor group.
- **Cons:**
  - Poor fit for a `360px` single-column `.provider-stack` — introduces heavy vertical scroll bloat and hundreds of DOM nodes (or requires custom virtualization).
  - Highest implementation, bundle, and maintenance cost for marginal gain over search-to-add, conflicting with `.agents/rules/product-ux.md` anti-bloat principles.

---

## 4. Comparison Matrix & Principal-Engineer Recommendation

| Criterion | Option A (Recommended) | Option B (Native Popover) | Option C (`<details>` + `<datalist>`) | Option D (Grouped Drawer) |
| --- | --- | --- | --- | --- |
| **Narrow `360px` Webview Ergonomics** | **Excellent** (pure vertical flow) | Fair (popover edge-clipping risk) | Excellent | Poor (scroll/height explosion) |
| **300+ Model Discovery & Live Price Preview** | **High** (live price + context + badges) | High (adds filter pills) | Low (no rich price preview) | Medium (noisy to scan) |
| **`.agents/rules/product-ux.md` Fit** | **Best** (zero modals, single-column) | Good (native popover) | Good | Poor (speculative UX bloat) |
| **S5 Compliance & Footprint** | Zero `innerHTML`, lean (~150 LOC TS) | Zero `innerHTML`, moderate (~250 LOC TS) | Zero `innerHTML`, minimal (~80 LOC TS) | Zero `innerHTML`, heavy (~400+ LOC TS) |
| **Implementation & Test Complexity** | Low–Medium | Medium | Very Low | High |

### Recommendation

Adopt **Option A (Curated Starter Chips + Inline Search-to-Add Combobox)** paired with the **3-tile Spend & Credit Limit strip** (§2):

- It matches the resting visual weight of **Google AI Studio**, **OpenAI Codex**, and **Ollama Cloud** so the Settings tab stays cohesive.
- It surfaces OpenRouter's biggest differentiator — **live per-model pricing, context length, and `:free` discovery** across 300+ models — right inline without modals, popovers, or Webview edge-clipping bugs.
- It keeps the implementation small, keyboard-accessible, and strictly S5-compliant.

### Decisions Needed Before Starting the UI PR

1. **Catalog UX option:** Confirm **Option A** (or select Option B / C / D, or a hybrid such as Option A + a `Free only` quick toggle beside the search input).
2. **Spend strip scope:** Confirm the 3-tile `Today` / `This Month` / `Key Limit` layout (with `Today` / `7 Days` / `30 Days` fallback for unlimited keys and compact `+$X.XX BYOK` caption).
3. **Model count cap / curated defaults:** Confirm whether the 8 curated frontier defaults in [`docs/design/openrouter-provider.md`](../design/openrouter-provider.md) match the desired Day-0 chip row (or specify a smaller initial checked subset such as top 4–6).
