---
status: canonical
last_verified: 2026-12-20
---

# Opt-In Local LLM Debug Cache (`dev-debug` Build-Only)

> **Status:** Canonical  
> **Scope:** Build-time–isolated (`dev-debug`) local LLM request/response cache with 24-hour TTL auto-cleanup, separate `debug.json` config, bottom-bar UI toggle, `dev-install` enablement, and strict compile-time exclusion from shipped releases.

---

## 1. Charter & Security Compliance

This subsystem adheres to [`docs/CHARTER.md`](../CHARTER.md) (`C1`, `C3`, `C5`) and the workspace security invariants (`S2`–`S9`):

| Rule | Enforcement |
| --- | --- |
| **`C1 / S9` (Zero prompt/response retention in releases & defaults)** | 1. **Compile-time excluded from releases:** All Rust debug capture, `debug.json` handling, `/_api/{get,set}_debug_config` endpoints, and frontend debug toggle code sit behind Cargo feature `dev-debug` (off in `default = []`, release CI, and `--release`) and Vite `--mode dev-debug` module aliasing.<br>2. **Off by default in `dev-debug` builds:** Missing `debug.json` evaluates to `enabled: false` without creating files on disk; when disabled, no inference or CloudCode metadata captures are created.<br>3. **Isolated from durable stores:** Captured payloads never enter `usage.db`, quota DBs, `config.json`, or `proxy.log`; they write solely to `<runtime_data_dir>/debug/<conversation_id>/<YYYY-MM-DD_HH-MM-SS.mmm>_p<pid>_<provider>_<model>.json` (inference) or `<runtime_data_dir>/debug/_metadata/<YYYY-MM-DD_HH>.jsonl` (compact hourly metadata/control-plane requests, bodies omitted; retention at most `ttl_secs + 1h`) and expire automatically. |
| **`C3 / S2 / S3` (Secret isolation & redaction)** | `redact.rs` strips/masks sensitive headers (`authorization`, `proxy-authorization`, `x-goog-api-key`, `x-api-key`, `api-key`, `x-sidecar-token`, `x-codeium-csrf-token`, `x-antigravity-csrf-token`, `cookie`, `set-cookie`, `x-goog-authuser`, `x-goog-user-project`), sensitive URL query parameters (`key`, `api_key`, `apikey`, `token`, `access_token`, `refresh_token`, `auth`, `secret`, `code`, `client_secret`), and literal `AIza...` / `Bearer ...` tokens in text, JSON strings, SSE/NDJSON frames, and error details. |
| **`S4` (Canonical Gemini dialect, zero compression & zero buffering delay)** | `DebugCaptureStream` and `tee_upstream_stream` tee bytes directly on `Poll::Ready(Some(Ok(bytes)))` without altering or delaying forwarded chunks. |
| **`C5 / S5` (Safe UI & `#![forbid(unsafe_code)]`)** | All 5 Rust crates enforce `#![forbid(unsafe_code)]`. Frontend debug code uses safe DOM helpers (`el()`, `textContent`), routes `/_api/*` exclusively through `ui/src/transport.ts`, and compiles cleanly within the single-file bundle limit. |
| **`S6` (Fail-closed local I/O)** | `debug.json` and `debug/` cache files use `companion_core::fs_safe` (`0700` directory, `0600` atomic temp+rename files, symlink/FIFO/traversal rejection). |

---

## 2. Compile-Time Exclusion Architecture

Release binaries and `ui/dist/index.html` must contain zero debug capture logic, API routes, or UI strings:

1. **Cargo Feature Gate (`dev-debug`):**
   - Declared across all 5 crates (`companion-core`, `companion-providers`, `companion-proxy`, `companion-ui`, `companion-cli`), omitted from `default = []`.
   - When `not(feature = "dev-debug")`, `serve` ignores any `debug.json` on disk and `sidecar_ui` returns `404 Not Found` for `/_api/get_debug_config` and `/_api/set_debug_config`.
2. **Vite Build Aliasing (`ui/vite.config.ts` + `crates/companion-ui/build.rs`):**
   - **Release (`vite build`):** An `enforce: "pre"` Vite `resolveId` plugin swaps `ui/src/dev_debug/bridge.ts` → `bridge.release.ts` and `ui/src/dev_debug/style_entry.ts` → `style_entry.release.ts` with `__AGY_DEV_DEBUG__ = false`, outputting the committed `ui/dist/index.html` with zero `get_debug_config`, `set_debug_config`, or `dev-debug-toggle` tokens.
   - **Dev-Debug (`vite build -- --mode dev-debug`):** Bundles `ui/src/dev_debug/` with `__AGY_DEV_DEBUG__ = true` into gitignored `ui/dist-dev/index.html`.
   - `crates/companion-ui/build.rs` embeds `ui/dist-dev/index.html` into `$OUT_DIR/embedded_ui.html` only when `CARGO_FEATURE_DEV_DEBUG` is enabled (falling back to `ui/dist/index.html` with a `cargo:warning=` if `dist-dev` has not been built yet).
3. **Local Dev Installer (`scripts/dev_install.py`):**
   - Default invocations run `npm --prefix ui run build -- --mode dev-debug` and `cargo build --features dev-debug -p companion-cli`.
   - `--release` builds the clean release UI and `--release` binary without `dev-debug`.

---

## 3. Data Flow & Capture Pipeline

```mermaid
flowchart LR
    subgraph SidecarUI["Sidecar Web UI (--adopt-running or standalone)"]
        Footer["ui/src/dev_debug/footer_control.ts"] -->|POST /_api/set_debug_config| Handler["sidecar_ui/dev_debug.rs"]
        Handler -->|0600 atomic write + TTL sweep| DebugJson["debug.json"]
    end

    subgraph Proxy["Proxy Process"]
        DebugJson -->|FileStamp hot-reload| Ctl["DebugController"]
        Routes["gemini.rs / cloudcode.rs"] -->|ACTIVE_DEBUG_RECORDER task_local| Adapters["Provider Adapters"]
        Routes -->|non-blocking tee| Stream["DebugCaptureStream"]
        Stream -->|bounded mpsc channel| Writer["Background Writer + 15m TTL Sweeper"]
        Writer -->|0700 dir / 0600 JSON| Cache["&lt;runtime_data_dir&gt;/debug/llm-debug-*.json"]
    end
```

- **Zero-Breakage Provider Hooks (`tokio::task_local!`):** `companion-providers::dev_debug::ACTIVE_DEBUG_RECORDER` scopes an `Arc<UpstreamDebugRecorder>` around `forward_gemini` / `forward_raw` / CloudCode metadata (`forward_fetch_available_models`, `loadCodeAssist`, `listExperiments`) when `debug_config.enabled == true`. `routes/gemini.rs` and `routes/cloudcode.rs` capture raw inbound requests prior to normalization or `agyc:*` sanitization, while adapters (`GeminiProvider` / `GeminiAdapter<AiStudioDialect>`, `ResponsesAdapter`, `ChatCompletionAdapter`, `AnthropicMessagesAdapter`, `OllamaProvider`) and `CloudCodeClient` record normalized/translated outbound upstream requests (including post-policy outbound headers) and raw upstream responses (streaming, unary, and non-2xx) across retries without modifying `ForwardRequest`.
- **Drop-Order Finalization:** `DebugCaptureStream<S>` drops `inner` (upstream translators and tees) before snapshotting `UpstreamDebugRecorder` and queueing `DebugCaptureRecord` onto a bounded `mpsc::channel(64)` via `try_send`.

---

## 4. `debug.json` Schema, Cache Layout & TTL Cleanup

### 4.1 Config File (`debug.json`)

Resolved as a sibling of `config.json` (`debug_config_path_for_config(&config_path)`), written atomically with `0600` permissions:

```json
{
  "schema_version": 1,
  "enabled": false,
  "ttl_secs": 86400
}
```

- Strict `#[serde(deny_unknown_fields)]`; `schema_version` must equal `1`; `ttl_secs` must be in `1..=31_536_000` (default `86400` = 24 hours).
- `DebugController` hot-reloads `debug.json` via `FileStamp`. Symlinked, non-regular, oversized (`> 64 KiB`), or malformed files fail safe to `enabled: false` with a rate-limited `tracing::warn!`.

### 4.2 Cache Directory & File Format

Resolved under `<runtime_data_dir>/debug` (respecting `config.usage_dir` overrides for isolated testing; otherwise `$XDG_DATA_HOME/agy-companion/debug` or `%LOCALAPPDATA%\agy-companion\debug`):

- **Path layout:** `<conversation_id>/<YYYY-MM-DD_HH-MM-SS.mmm>_p<pid>_<provider>_<model>.json` (`0700` dir, `0600` file; unattributed requests fall back to `_unattributed/`, unset models to `unknown`, and same-millisecond collisions append `_2`, `_3`, ...). CloudCode metadata/control-plane RPCs (`loadCodeAssist`, `listExperiments`, `fetchAvailableModels`) are recorded compactly as one JSON line per proxy request in hourly `_metadata/<YYYY-MM-DD_HH>.jsonl` files (`0700` dir, `0600` file) with bodies replaced by omitted markers and actual post-policy upstream attempts preserved. Hourly buckets stop receiving appends once the hour rolls over, and mtime-based TTL cleanup then expires each bucket, bounding retention to at most `ttl_secs + 1h`.
- **Schema:** `schema_version` (`1`), `captured_at` (local RFC 3339 with ms + offset), `conversation_id` (omitted when `None`), `provider`, `model`, `duration_ms`, `server` (`version`, `pid`, `started_at`, `listen_addr`, `os`, `arch`, `debug_ttl_secs`), `inbound_request`, `upstream_attempts`, `client_response`, and `error`.
- **Body capture:** Stores full request and response bodies without an artificial truncation cap (inbound requests remain bounded by S7's `64 MiB` HTTP body limit; files auto-expire via mtime TTL), recording `format` (`"json"`, `"sse"`, `"ndjson"`, `"text"`, `"binary_base64"`, or `"omitted"` for compressed CloudCode payloads), `total_bytes`, and parsed/redacted body fields (`truncated` is omitted when `false`).

### 4.3 Automatic TTL Cleanup & Uninstall

- **Startup sweep:** `serve` runs `cleanup_expired_now` on `spawn_blocking` at startup (non-fatal warning on error), including in `--adopt-running` mode.
- **Toggle sweep:** `POST /_api/set_debug_config` runs `cleanup_expired_now` on `spawn_blocking` after saving `debug.json`.
- **Periodic & write-throttled sweeps:** `DebugController` sweeps every `900s` (15 minutes) even after `debug.json` is disabled or deleted, plus a throttled sweep (at most once per `60s`) on writes.
- **Safety:** `cleanup_expired` deletes only regular `llm-debug-*.json` files with `age >= ttl_secs` (and stale `.llm-debug-*.tmp.*` files with `age >= max(ttl_secs, 3600)`), skipping symlinks, non-regular files, and clock-skewed mtimes (`modified > now`).
- **Uninstall (`--purge`):** Standard `uninstall` preserves `debug.json` and `debug/` (listing both in `preserved_paths`); `uninstall --purge` deletes `debug.json` and non-symlink `debug/` directories via `fs_safe`.

---

## 5. Sidecar Web UI Toggle & Endpoints

When compiled with `dev-debug`:

- **Endpoints (`sidecar_ui/dev_debug.rs`):** `POST /_api/get_debug_config` (empty or `{}` body) and `POST /_api/set_debug_config` (`{ "enabled": bool, "ttl_secs"?: number }`, `deny_unknown_fields`), both guarded by `X-Sidecar-Token` (`401`) and `Content-Type: application/json` (`415`).
- **Bottom-Bar Switch (`ui/src/dev_debug/footer_control.ts`):** Mounts a `Debug` switch pill (`role="switch"`, `.dev-debug-toggle`) in the footer in both standalone and `--adopt-running` modes, displaying live status and a concise hover/focus tooltip (`LLM Debug Cache`, `ON`/`OFF` badge, auto-delete TTL) while enforcing busy lockout during requests.
