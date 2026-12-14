# Project Charter

This charter is the foundational contract of **Antigravity Companion (`agy-companion`)**. Design choices, architecture specs, ADRs, and proposals derive from these rules; the rules below do not bend for convenience, debugging, or feature requests.

## 1. Mission & Trust Model

`agy-companion` is a strictly local companion for Google Antigravity (`agy`). It connects user-supplied model providers and tracks token usage, prompt-cache efficiency, and spend locally — one process on loopback, zero companion cloud in the middle.

## 2. Hard Rules

Rules carry stable IDs (`C1`, `C2`, …). Never renumber a rule; append new rules at the next ID and mark retired rules `[Retired]`.

### `C1` — Zero Prompt, Response, or Conversation Content Retention

- **Rule:** Never persist, trace, cache, or log user prompts, model responses, tool payloads, or conversation text during normal operation. Ephemeral, opt-in inspection is permitted **only** when explicitly enabled for local debugging (off by default, never persisted to databases/config/normal logs).
- **Boundaries:**

  | Surface | Forbidden | Allowed |
  | --- | --- | --- |
  | **Disk** (databases, config, normal logs, caches) | Prompts, system instructions, completions, thinking/reasoning text, tool arguments or outputs, attachments, conversation summaries or titles | Metadata only: numeric token counts (input, cached, output, thinking), model/provider IDs, HTTP status/error codes, latency, timestamps, cost/quota figures, opaque correlation IDs |
  | **Memory** (caches, rolling stats, IPC DTOs) | Retaining request/response bodies or summary text beyond active request/stream flight | Strict field-allowlisted metadata DTOs and numeric counters |
  | **Diagnostics** (default logs, errors, traces, panics) | Request/response payloads, prompt excerpts, or tool contents in default/production diagnostics | Redacted status codes, byte/token counts, latency, sanitized error codes; ephemeral opt-in local debug output only when explicitly enabled |

### `C2` — Loopback-Only Binding

- **Rule:** Bind all local listeners exclusively to loopback (`127.0.0.1` / `localhost`) — never expose the proxy or sidecar on `0.0.0.0`, `::`, or any non-loopback network interface.

### `C3` — Strict Secret Isolation

- **Rule:** Store plaintext API keys and OAuth tokens exclusively in owner-only credential files, never in main config, URLs/query strings, UI state, or logs.
- **Boundaries:** Remote provider endpoints require HTTPS (`http://` allowed only for loopback) with automatic HTTP redirects disabled.

### `C4` — No Unsolicited Host-Config Mutation

- **Rule:** Never silently edit host Antigravity configuration (`~/.gemini/config/config.json`) or user shell profiles without explicit user invocation or consent.

### `C5` — Fail-Closed, Minimal Attack Surface

- **Rule:** Enforce memory-safe code (zero `unsafe`), strict UI CSP with safe DOM construction only, fail-closed filesystem validation (rejecting symlinks, FIFOs, and path traversal), bounded HTTP payloads, minimal HTTP methods, and checksum-verified binary downloads.
- **Boundaries:** `~/.gemini` itself may be a symlink or Windows directory junction when its target resolves to an existing real directory (failing closed on dangling links, symlink loops, or non-directories); all intermediate and leaf paths beneath `~/.gemini` (e.g., `config/plugins`, `antigravity/sidecar_data`, `agy-companion`) and all companion-owned config/auth/data directories remain strictly non-symlink.

## 3. Amending This Charter

1. **Human sign-off required:** Adding, relaxing, or retiring a rule requires explicit human maintainer approval (never auto-merged by an agent).
2. **Append, don't renumber:** Add new rules as `### C<N> — <Title>` with **Rule** + **Boundaries** bullets; mark retired rules `[Retired]` rather than deleting or renumbering.
3. **Log the change:** Append a row to the Amendment Log below and sync any downstream contracts affected by the amendment.

### Amendment Log

| Date | Rule | Change | Rationale |
| --- | --- | --- | --- |
| 2026-12-09 | `C1`–`C5` | Initial charter adopted | Codify non-negotiable privacy, loopback-only, secret-isolation, and fail-closed security foundations (including `C1` zero prompt retention) in one amendable root document |
| 2026-12-14 | `C5` | Allow `~/.gemini` root symlink/junction to existing real directory | Support users who relocate `~/.gemini` to another drive (#273) while keeping fail-closed non-symlink enforcement on dangling/non-dir links, all paths beneath `~/.gemini`, and all companion-owned config/auth/data directories |
