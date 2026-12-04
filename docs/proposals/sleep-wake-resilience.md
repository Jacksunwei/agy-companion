---
status: proposed
last_verified: 2026-12-04
---

# Sleep/Wake & Lid-Close Resilience (Proposed)

> **Status:** Proposed (Design Specification & 4-Slice Implementation Plan)
> **Target Crates:** `companion-core`, `companion-providers`, `companion-proxy`, `e2e/`

---

## 1. Executive Summary & Root Cause Analysis

When a macOS laptop closes its lid (`Clamshell Sleep`), Antigravity's `language_server` pauses its Go runtime monotonic timer (`_mach_absolute_time`), rides out offline DarkWakes, and resumes cleanly when the lid reopens and Wi-Fi/DNS recover. Built-in models (`ccpa` / CloudCode) survive multi-hour lid closes without surfacing an agent execution error.

By contrast, `agy-companion` models (`gemini-api://` routed through `genaisdk.Client`) previously terminated immediately on the first offline DarkWake or post-wake DNS/socket failure — even though `language_server` gives `gemini-api://` models the **exact same** outer turn retry loop (`core.generateWithAPIRetry`: **8 retries / 9 attempts**, `4s * 2^n`, ±40% jitter, `240s` cap, ~`732s` awake budget, inherited by Swarm workers via `InheritSubagentCascadeConfig`).

### Built-in Models vs. `agy-companion` Contract Comparison

| Dimension | Built-in Models (`modelapiccpa` / `ccpahttp`) | `agy-companion` (`gemini-api://` -> `genaisdk`) |
|---|---|---|
| **Outer Retry Loop** | `core.generateWithAPIRetry`: **8 retries (9 attempts)**, `4s * 2^n`, ±40% jitter, `240s` cap (~`732s` awake) | **Identical (`max_retries = 8`)**, inherited into Swarm workers |
| **Sleep Timer** | `runtime.nanotime1` -> `_mach_absolute_time` (pauses during Clamshell Sleep) | **Identical** (`_mach_absolute_time` pauses across hours of sleep) |
| **HTTP Client Timeouts** | `ccpahttp`: `20s` header, `600s` stream `idleTimeoutReadCloser` | `httptransport.NewClient`: `Timeout = 0`, `ResponseHeaderTimeout = 0`, `DialContext = 30s`, `TLS = 10s`, `IdleConnTimeout = 90s`, `http2.ReadIdleTimeout = 31s` |
| **Mid-Stream Continuation** | `continuation.NewStream` + `transports.MarkMidStream`: transparent leg resume (`<= 5s` backoff) | None — mid-stream drop restarts the turn via `core.generateWithAPIRetry` **if retryable** |
| **Retryable Error Classification** | Native Go `*net.OpError` matches `neterr.IsNetworkError`; `429`/`502`/`503`/`504` retryable; gRPC `13 (INTERNAL)` promoted on `MarkMidStream` | `genai.newAPIError` parses JSON `"error"` verbatim **without backfilling `Code` from `resp.StatusCode`**:<br>- `Code == 0` -> **non-retryable (`0` retries)**<br>- `500` -> **non-retryable (`0` retries)**<br>- `408`, `429`, `502`, `503`, `504` -> **retryable** (unless `details[].retryDelay > 240s`)<br>- `io.EOF`, `io.ErrUnexpectedEOF`, `neterr.IsNetworkErrno` -> **retryable** |
| **User-Facing Failure Copy** | `neterr.IsNetworkError` -> `"There was a network issue connecting to the server, please try again."` | JSON `APIError` without `neterr` substring -> `"Agent execution terminated due to error."` |

### The 4 Verified Gaps in `agy-companion`

1. **Contract Break (`Error 0` — Primary Root Cause):** During an offline macOS DarkWake, upstream DNS/connect failures cause `routes/gemini.rs` / `routes/cloudcode.rs` to return HTTP `502` with `{"error":{"message":"upstream provider request failed"}}` — omitting `"code"` and `"status"`. `genai.newAPIError` does not copy `resp.StatusCode` when `wrapper.Error != nil`, producing `APIError{Code: 0, Status: ""}` (`Error 0`), which `utils.classifyGenAIAPIErrorWithMode` treats as **non-retryable (`0` retries)**.
2. **Fatal `500`, Dropped `Retry-After`, & Codex EOF Swallowing:** `Ollama` and `Codex` error translators emit HTTP `500` verbatim (`genaisdk` checks numeric `Code == 500` before `Status` and never retries `500`). `ForwardResponse` strips upstream `Retry-After` (and `genaisdk` ignores HTTP `Retry-After` headers anyway, reading only `error.details[].retryDelay`). Additionally, `CodexSseTranslator::finish()` swallows premature EOF without `response.completed`/`response.incomplete`, and `response.failed`/`error` emits `200 OK` + SSE error JSON instead of aborting the stream (`io.ErrUnexpectedEOF`).
3. **Sleep-Blind Connection Pools, HTTP/2 Blast Radius & Wrong Timeouts:** `tokio::time::Instant` (`CLOCK_UPTIME_RAW`) pauses during macOS sleep, so `reqwest`'s default `90s` `pool_idle_timeout` keeps dead sockets "fresh" across hours of sleep. `GeminiProvider`, `OllamaProvider`, and `CodexProvider` negotiate HTTP/2 ALPN without `http2_keep_alive_interval` or `tcp_keepalive` (multiplexing concurrent Swarm workers onto a single dead socket that fails all workers simultaneously), and set total `.timeout(900s)` instead of `.read_timeout(...)`. `CodexAuthManager` and `OllamaQuotaClient` share the same sleep-blind pool gap.
4. **Silent Failure Logs & Unhealed Wake Blips:** Pre-header `502` responses emit zero `tracing` logs in `proxy.log`, and brief `1-2s` post-wake Wi-Fi/DNS races immediately bounce back to `language_server` instead of being healed locally when safe.

---

## 2. Architecture & Detailed Design

```mermaid
sequenceDiagram
    participant LS as language_server<br/>(8 retries, pauses in sleep)
    participant Proxy as agy-companion Proxy<br/>(WakeDetector + RotatingHttpClient)
    participant Up as Upstream Provider<br/>(Ollama / Gemini / Codex)

    Note over LS,Up: Mac enters Clamshell Sleep
    Note over LS,Up: Offline 15s DarkWake (Wi-Fi/DNS offline)
    LS->>Proxy: POST generateContent (Swarm worker / turn)
    Note right of Proxy: Layer 2: WakeDetector sees wall-mono drift > 3s<br/>RotatingHttpClient swaps reqwest::Client (evicts dead pool)
    Proxy->>Up: Attempt 1 (connect_timeout = 10s)
    Up--xProxy: DNS/connect fail in ~140ms
    Note right of Proxy: Layer 3: is_connect() && !is_timeout() && elapsed <= 2s<br/>Wait <= 1.5s wake-grace, retry once
    Proxy->>Up: Attempt 2 (untouched Bytes body, same endpoint)
    Up--xProxy: DNS/connect fail in ~140ms
    Note right of Proxy: Layer 4: tracing::warn! (err.without_url(), S2-safe)
    Proxy-->>LS: Layer 1: HTTP 503 + {"error":{"code":503,"status":"UNAVAILABLE"}}
    Note left of LS: Code=503, Status="UNAVAILABLE" -> retryable<br/>Backoff 4s -> 8s -> Mac returns to sleep<br/>Go _mach_absolute_time timer pauses across sleep
    Note over LS,Up: Lid opens -> Wi-Fi/DNS recover (~44s)
    LS->>Proxy: Retry attempt (after 16s / 32s backoff)
    Proxy->>Up: Fresh TCP socket -> 200 OK stream
    Up-->>LS: Turn succeeds with zero errors
```

### 2.1 Layer 1 — Canonical Retryable Error Contract & Stream-Abort Alignment

1. **Always emit Google `APIError` `"code"` and `"status"` in `json_error_response`:**
   - Update `json_error_response(status, message)` in `crates/companion-proxy/src/routes/mod.rs` (used across `routes/{mod,gemini,cloudcode,middleware,internal}.rs`) to always serialize:
     ```json
     {
       "error": {
         "code": 503,
         "message": "upstream provider temporarily unavailable",
         "status": "UNAVAILABLE"
       }
     }
     ```
   - Canonical status mapping:
     - `400`, `405`, `413` -> `"INVALID_ARGUMENT"`
     - `401` -> `"UNAUTHENTICATED"`
     - `403` -> `"PERMISSION_DENIED"`
     - `404` -> `"NOT_FOUND"`
     - `408`, `504` -> `"DEADLINE_EXCEEDED"`
     - `429` -> `"RESOURCE_EXHAUSTED"`
     - `500` -> `"INTERNAL"`
     - `502`, `503` -> `"UNAVAILABLE"`

2. **Map transient `ProviderError::Upstream`, `CloudCodeError::Upstream`, and transient OAuth refresh errors to `503 UNAVAILABLE`:**
   - Map `ProviderError::AuthExpired` -> `401 UNAUTHENTICATED`.
   - Map `ProviderError::Upstream` and `CloudCodeError::Upstream` -> **HTTP `503 Service Unavailable`** (`code: 503`, `status: "UNAVAILABLE"`).
   - Separate `CloudCodeError::ResponseTooLarge` -> `500 INTERNAL` from `CloudCodeError::Upstream` -> `503 UNAVAILABLE` so oversized catalog payloads are not retried 8 times.
   - Map `ProviderError::OAuth` on inference routes (`routes/gemini.rs`) -> `503 UNAVAILABLE`, and in `CodexAuthManager::refresh_access_token` (`crates/companion-providers/src/codex/auth.rs`) map `read_bounded_body` transport/chunk errors to `ProviderError::Upstream` (retaining `ProviderError::OAuth` for interactive PKCE/login flows).
   - Preserve **S2** redaction: never include URLs, hostnames, API keys, or raw upstream error strings in response JSON.

3. **Normalize upstream `500` -> `503 UNAVAILABLE` in translated providers & bound `RetryInfo`:**
   - **Ollama (`crates/companion-providers/src/ollama/translate.rs`):** Map `500` -> `503` (`"UNAVAILABLE"`), keep `502` -> `502` (`"UNAVAILABLE"`), `503` -> `503` (`"UNAVAILABLE"`), `504` -> `504` (`"DEADLINE_EXCEEDED"`), `501` -> `501` (`"UNIMPLEMENTED"`).
   - **Codex (`crates/companion-providers/src/codex/translate.rs`, `codex/provider.rs`):** Map `500`, `502`, `503`, and fallback `_` -> `503` (`code: 503, status: "UNAVAILABLE"`), `504` -> `504` (`"DEADLINE_EXCEEDED"`), `501` -> `501` (`"UNIMPLEMENTED"`).
   - **Gemini (`crates/companion-providers/src/gemini/mod.rs`):** Leave upstream HTTP `500` untouched per **S4** byte-for-byte pass-through (Gemini natively uses `503 UNAVAILABLE` and `429 RESOURCE_EXHAUSTED` for transient overload).
   - **`Retry-After` & `google.rpc.RetryInfo`:** Add `retry_after: Option<String>` to `ForwardResponse` (`crates/companion-providers/src/lib.rs`).
     - `GeminiProvider`: preserve validated upstream `Retry-After` header (printable ASCII, no CRLF).
     - `OllamaProvider` & `CodexProvider`: reuse `parse_retry_after_ms` (promoted from `ollama/quota.rs` to a shared provider helper) on non-2xx `429`/`503` responses, attach `Retry-After` to `ForwardResponse`, and emit `google.rpc.RetryInfo` in `error.details` **only when `0 < delay <= 120s`** (clamped/omitted above `120s` so `language_server`'s `> 240s` cutoff never disables retries):
       ```json
       "details": [{ "@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "15s" }]
       ```

4. **Fix `CodexSseTranslator` mid-stream premature EOF & `response.failed` propagation:**
   - Update `CodexSseTranslator` (`crates/companion-providers/src/codex/translate.rs`) to mirror `OllamaNdjsonTranslator`: track `saw_terminal_event` (`response.completed`, `response.incomplete`, `response.failed`/`error`) and surface `{ chunks, terminal_error }`.
   - **Streaming (`CodexSseByteStream`):** On `terminal_error` or `!saw_terminal_event` EOF, yield `Err(ProviderError::Upstream(...))` so Hyper aborts the chunked/HTTP stream -> `language_server` receives `io.ErrUnexpectedEOF` and retries via `core.generateWithAPIRetry`.
   - **Unary (`CodexProvider::forward_gemini`):** When `aggregator.has_error_frame()`, `UnaryGeminiAggregator::finish()` preserves the exact mapped HTTP status (`400`, `401`, `404`, `429`, `503`); on premature EOF without an error frame, `translator.finish()` returns `Err(ProviderError::Upstream)` -> HTTP `503 UNAVAILABLE`.
   - Keep `NdjsonToGeminiSseStream` trailing error SSE frame + `Err(...)` and `UsageTeeStream` `errored = true` usage suppression.

### 2.2 Layer 2 — Sleep/Wake Pool Rotation & Outbound Client Hardening

1. **Shared Dual-Clock `WakeDetector` & `RotatingHttpClient` (`N -> N+1` Lifecycle):**
   - Rebuilding `ActiveProvider` or `CloudCodeClient` on wake would wipe `CloudCodeRoutingCache` and miss `ProviderSource::Static` and `CodexAuthManager`. Instead, add:
     - `WakeDetector` in `companion-core` reusing the existing `Clock` / `FakeClock` trait (`crates/companion-core/src/update_policy.rs`), leaving `UpdateScheduler`'s `120s` threshold untouched. Tracks `last_wall_ms`, `last_mono_ms`, `wake_epoch: AtomicU64`, and `last_wake_mono_ms: AtomicU64`. Advances `wake_epoch` whenever `wall_delta_ms - mono_delta_ms > 3_000` (macOS sleep) OR `both_delta_ms > 180_000` (Windows S0ix). Exposes `check_and_advance() -> u64` and `is_recent_wake(window: Duration) -> bool` (gated on `wake_epoch > 0` so cold-start uptime `< window` never returns `true`).
     - Zero-dependency `RotatingHttpClient` wrapping `std::sync::RwLock<(u64, reqwest::Client)>` + `Arc<WakeDetector>` + builder closure inside `CloudCodeClient`, `GeminiProvider`, `OllamaClientCore`, `OllamaQuotaClient`, `CodexProvider`, and `CodexAuthManager`.
     - **Fast path:** `read()` lock verifies `stored_epoch == wake_detector.check_and_advance()`, clones `reqwest::Client` (`Arc` bump), drops lock before `.await`.
     - **Wake rotation path:** `write()` lock re-checks `stored_epoch < target_epoch` (CAS pattern) so `N` concurrent Swarm workers build **at most 1** new `reqwest::Client` per wake epoch, preserving `CloudCodeRoutingCache` and `CodexAuthManager` token caches without extra background tickers or UI wake nudges.

2. **Outbound `reqwest::Client` Timeouts, Keepalive & HTTP/1.1 vs. HTTP/2 Matrix:**

| Setting | Current | Proposed | Rationale |
|---|---|---|---|
| **Client total `.timeout()`** | `900s` on LLM streams (`30s` `CodexAuthManager`) | **Remove `.timeout()` on LLM streaming clients**; keep `.timeout(30s)` on `CodexAuthManager`, `.timeout(timeout.min(10s))` on `OllamaQuotaClient`, and add per-request `.timeout(self.timeout.min(10s))` to `GeminiProvider::health_check()` | Eliminates total-duration aborts on long reasoning turns while preventing untimeouted hangs in `health_check()`, `list_models()`, and `quota()` |
| **Stream idle `.read_timeout()`** | None | **`.read_timeout(timeout)`** (no `.max(600s)` clamp on LLM providers; `DEFAULT_TIMEOUT_SECS = 900s`; `CloudCodeClient` keeps `timeout.max(600s)`) | Detects half-open stalled sockets after wake while respecting user `timeout_secs` and fast unit tests |
| **`.connect_timeout()`** | `30s` (`15s` `CloudCodeClient`) | **`timeout.min(10s)`** | Keeps a blackholed SYN / hung DNS attempt inside a `15s` DarkWake instead of stalling `15-30s` |
| **`.pool_idle_timeout()`** | `90s` (`Instant`) | **`.pool_idle_timeout(Duration::from_secs(30))`** + **`RotatingHttpClient`** | Evicts idle sockets promptly on short blips; `WakeDetector` covers sleep where `CLOCK_UPTIME_RAW` pauses |
| **`.tcp_keepalive()`** | None | **`.tcp_keepalive(Duration::from_secs(15))`** | Probes half-open NAT/sockets promptly after wake |
| **HTTP/1.1 vs HTTP/2** | ALPN (`h2` + `http/1.1`) | **`.http1_only()`** on `CloudCodeClient`, `GeminiProvider`, `OllamaProvider`, `OllamaQuotaClient`;<br>**ALPN + `.http2_keep_alive_interval(15s)` + `.http2_keep_alive_timeout(10s)` + `.http2_keep_alive_while_idle(true)`** on `CodexProvider` & `CodexAuthManager` | Isolates Swarm workers on Google/Ollama onto separate TCP sockets; preserves Cloudflare TLS/ALPN parity on Codex while detecting dead H2 streams in `15-25s` (aligned with `language_server`'s `http2.ReadIdleTimeout = 31s`) |

### 2.3 Layer 3 — Strictly Bounded Pre-Commit Connect Retry

To absorb brief `1-2s` post-wake Wi-Fi/DNS races **without** retry amplification, DarkWake stalls, or duplicate-billing `POST` risk:

1. **Budget:** **At most 1 retry (2 attempts total)** per request.
2. **Strict Eligibility Gate:** Attempt 2 runs **ONLY** if all of the following hold:
   - Failure occurred before HTTP response headers arrived,
   - **`err.is_connect() && !err.is_timeout()`** (TCP/DNS/TLS connect failed before any HTTP request bytes were transmitted — zero duplicate-billing risk),
   - **`attempt1_elapsed <= Duration::from_secs(2)`** (never turns a `10s` timeout into `20s+` inside a `15s` DarkWake),
   - Not `CloudCodeClient::forward_raw` (preserves its single-attempt invariant).
3. **Behavior:** Waits `500ms-1000ms` (capped `< 1.5s` wake-grace delay), reuses the exact untouched `Bytes` body already buffered per **S7** on the same resolved endpoint (**S3** & **S4**), and if Attempt 2 fails, returns **HTTP `503 UNAVAILABLE`** immediately so `language_server`'s `732s`-awake retry loop takes over.

### 2.4 Layer 4 — Redacted Proxy Observability (`proxy.log`)

Emit structured `tracing::warn!` on:
1. Pre-header upstream failures (`provider`, `model`, `error_kind` = `connect`/`dns`/`timeout`/`tls`/`status`, `elapsed_ms`, `retried`, `wake_epoch`), and
2. Mid-stream aborts (`provider`, `model`, `bytes_forwarded`, `error_kind`, `elapsed_ms`).

Enforce **S2**: always format errors via `err.without_url()`; never log URLs, query strings, API keys, `Authorization` headers, or raw upstream bodies.

---

## 3. End-to-End Walkthroughs

1. **Clamshell Sleep + DarkWake + Lid Open:**
   - Mac closes lid; `companion-proxy` stays alive.
   - During a 15s offline DarkWake, `WakeDetector` sees `wall_delta - mono_delta > 3s` and rotates `reqwest::Client`. Attempt 1 fails DNS in ~`140ms`, waits `1s`, Attempt 2 fails DNS in ~`140ms` (total `< 1.5s`). `proxy.log` records redacted `WARN`, proxy returns `503 UNAVAILABLE`. `language_server` parses `Code: 503, Status: "UNAVAILABLE"` (`retryable = true`), backs off `4s` -> `8s`, and Go's `_mach_absolute_time` timer pauses when macOS sleeps again.
   - When the lid opens and Wi-Fi recovers over ~`44s`, `core.generateWithAPIRetry` finishes its backoff and succeeds on a fresh TCP socket with zero crashed Swarm workers or error banners.
2. **Fast Wake (`1s` Wi-Fi blip):**
   - `RotatingHttpClient` prevents stale-socket errors; Attempt 2 heals the `1s` DNS/connect blip transparently inside `agy-companion`.
3. **Mid-Stream Lid Close:**
   - `.tcp_keepalive(15s)` / `.read_timeout(timeout)` / `ECONNRESET` aborts cleanly (`UsageTeeStream` marks `errored = true`); Hyper aborts the chunked stream; `language_server` catches `io.ErrUnexpectedEOF` (`retryable = true`) and restarts the turn cleanly.

---

## 4. Security & Invariant Compliance (`S1`–`S8`)

| Invariant | Compliance Verification |
|---|---|
| **S1** Loopback-only | No new ports or external triggers; `WakeDetector` & `RotatingHttpClient` are 100% in-process. |
| **S2** Secret redaction & `0600` | `tracing::warn!` uses `err.without_url()`; `503` JSON omits URLs, keys, and raw upstream payloads. |
| **S3** Upstream auth & SSRF | Preserves `Policy::none()`, `x-goog-api-key`, HTTPS remote rules; retry hits the exact same endpoint; `CloudCodeClient::forward_raw` remains single-attempt with zero host fallback. |
| **S4** Zero compression & pass-through | `reqwest` features unchanged; pre-response retry reuses untouched `Bytes` body (implicit cache safe); Gemini `500` pass-through preserved; `UsageTeeStream` suppresses partial usage on `errored = true`. |
| **S5–S8** UI / Paths / Launcher | No UI/CSP/disk/launcher changes; zero new `Cargo.toml` dependencies (`std::sync::RwLock` + existing `Clock` trait). |

---

## 5. Detailed Implementation Plan (4 Incremental PR Slices)

### Slice 1 — Canonical Error Contract & Redacted Logging

- **Goal & Branch:** Make all proxy-generated and translated provider transient errors unambiguously retryable in `language_server` (`Code != 0`, `503 UNAVAILABLE`, bounded `RetryInfo`), and log pre-header/mid-stream errors safely. Branch: `fix/canonical-retryable-errors`.
- **Files & Symbols:**
  - `crates/companion-proxy/src/routes/mod.rs`: `json_error_response` (always emit `"code"` + `"status"`).
  - `crates/companion-proxy/src/routes/gemini.rs`, `routes/cloudcode.rs`: map `ProviderError::Upstream`, `CloudCodeError::Upstream`, and inference-route `ProviderError::OAuth` -> `503 UNAVAILABLE`; split `CloudCodeError::ResponseTooLarge` -> `500 INTERNAL`; map `ProviderError::AuthExpired` -> `401 UNAUTHENTICATED`; forward validated `ForwardResponse.retry_after`; emit redacted `tracing::warn!`.
  - `crates/companion-providers/src/lib.rs`: add `retry_after: Option<String>` to `ForwardResponse`; promote `parse_retry_after_ms` to shared provider helper.
  - `crates/companion-providers/src/codex/auth.rs`: `CodexAuthManager::refresh_access_token` maps `read_bounded_body` transport/chunk errors to `ProviderError::Upstream`.
  - `crates/companion-providers/src/ollama/translate.rs`: `sanitize_ollama_error_json` maps `500` -> `503 UNAVAILABLE` (keep `502`, `503`, `504`, `501`); attach bounded `google.rpc.RetryInfo` (`0 < delay <= 120s`).
  - `crates/companion-providers/src/codex/translate.rs`, `codex/provider.rs`: `sanitize_codex_error_json` and `UnaryGeminiAggregator::push_chunk` fallback map `500`/`502`/`503`/fallback -> `503 UNAVAILABLE`, `504` -> `504 DEADLINE_EXCEEDED`, `501` -> `501 UNIMPLEMENTED`; attach bounded `RetryInfo` (`<= 120s`).
  - `crates/companion-providers/src/gemini/mod.rs`: preserve validated upstream `Retry-After` on `ForwardResponse`.
- **Tests to Add / Update:**
  - Add unit/integration tests verifying Google `APIError` JSON schema (`code`, `status`, `details[].retryDelay`), `500 -> 503` normalization on Ollama/Codex, `retryDelay > 120s` clamping/omission, and `ResponseTooLarge` -> `500`.
  - Update `502 -> 503` assertions in `crates/companion-proxy/src/routes/tests.rs` and `e2e/test_cuj_core.py` (`ConnectionResetAction`).
- **Acceptance & Verification:**
  - `./scripts/agent_check.sh` passes all 7 gates; `python3 -B e2e/run_e2e.py --suite core --binary target/debug/agy-companion --repo-root . -v` passes.

### Slice 2 — Mid-Stream EOF & Codex Stream-Abort Fix

- **Goal & Branch:** Ensure mid-stream drops and `response.failed` events on Codex abort the HTTP stream cleanly so `language_server` sees `io.ErrUnexpectedEOF` and retries, while unary requests preserve exact `4xx`/`429` error frames. Branch: `fix/codex-midstream-eof-abort`.
- **Files & Symbols:**
  - `crates/companion-providers/src/codex/translate.rs`: update `CodexSseTranslator` to track `saw_terminal_event` (`response.completed`, `response.incomplete`, `response.failed`/`error`) and surface `{ chunks, terminal_error }` (keeping `push_chunk` compatibility for `UnaryGeminiAggregator`).
  - `crates/companion-providers/src/codex/provider.rs`: update `CodexSseByteStream` to yield `Err(ProviderError::Upstream(...))` on `terminal_error` or `!saw_terminal_event` EOF; update `CodexProvider::forward_gemini` unary path to preserve `aggregator.has_error_frame()` status (`400`, `401`, `404`, `429`, `503`) and map premature EOF without an error frame to `503 UNAVAILABLE`.
- **Tests to Add / Update:**
  - Add Codex unit tests for streaming premature-EOF abort (`Err`), streaming `response.failed` abort (`Err`), and unary `400`/`429` error frame preservation; keep existing `UnaryGeminiAggregator` tests green.
- **Acceptance & Verification:**
  - `cargo test -p companion-providers` and `./scripts/agent_check.sh` pass.

### Slice 3 — `WakeDetector`, `RotatingHttpClient` & Outbound Client Hardening

- **Goal & Branch:** Evict sleep-stale sockets immediately on wake across all 6 outbound clients while preserving stateful caches, and harden timeouts, keepalives, and HTTP/1.1 vs HTTP/2 isolation. Branch: `feat/wake-detector-pool-rotation`.
- **Files & Symbols:**
  - `crates/companion-core/src/`: add `WakeDetector` reusing `Clock` / `FakeClock` (`wall_delta_ms - mono_delta_ms > 3_000` or `both_delta_ms > 180_000`, `is_recent_wake` gated on `wake_epoch > 0`), plus `RotatingHttpClient` (`std::sync::RwLock<(u64, reqwest::Client)>` with CAS epoch check).
  - `crates/companion-proxy/src/cloudcode/client.rs`: wire `RotatingHttpClient` into `CloudCodeClient` (preserving `CloudCodeRoutingCache`), `.http1_only()`, `.connect_timeout(timeout.min(10s))`, `.pool_idle_timeout(30s)`, `.tcp_keepalive(15s)`, `.read_timeout(timeout.max(600s))`.
  - `crates/companion-providers/src/gemini/mod.rs`: wire `RotatingHttpClient`, remove `.timeout()` on streaming client, add `.read_timeout(timeout)`, `.connect_timeout(timeout.min(10s))`, `.pool_idle_timeout(30s)`, `.tcp_keepalive(15s)`, `.http1_only()`, and per-request `.timeout(self.timeout.min(10s))` on `GeminiProvider::health_check()`.
  - `crates/companion-providers/src/ollama/{provider,quota}.rs`: wire `RotatingHttpClient` into `OllamaClientCore` and `OllamaQuotaClient`, `.http1_only()`, `.read_timeout(timeout)` (stream) / `.timeout(timeout.min(10s))` (quota), `.connect_timeout(timeout.min(10s))`, `.pool_idle_timeout(30s)`, `.tcp_keepalive(15s)`.
  - `crates/companion-providers/src/codex/{provider,auth}.rs`: wire `RotatingHttpClient` into `CodexProvider` and `CodexAuthManager`, remove `.timeout()` on `CodexProvider` (keep `30s` on `CodexAuthManager`), add `.read_timeout(timeout)`, `.connect_timeout(timeout.min(10s))`, `.pool_idle_timeout(30s)`, `.tcp_keepalive(15s)`, plus `.http2_keep_alive_interval(15s)`, `.http2_keep_alive_timeout(10s)`, `.http2_keep_alive_while_idle(true)` with ALPN preserved.
- **Tests to Add / Update:**
  - `companion-core` `FakeClock` unit tests for sleep drift (`> 3s`), S0ix (`> 180s`), and cold-start `wake_epoch == 0` gating.
  - `companion-proxy` / `companion-providers` CAS concurrency test proving single client rebuild per wake epoch and `CloudCodeRoutingCache` preservation.
  - `e2e/` stalled-stream `read_timeout` test verifying stalled upstream streams abort cleanly with `503` / stream EOF.
- **Acceptance & Verification:**
  - `./scripts/agent_check.sh` and `python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v` pass.

### Slice 4 — Bounded Pre-Commit Connect Retry

- **Goal & Branch:** Heal brief `1-2s` post-wake DNS/connect races locally with at most 1 retry and zero duplicate-billing risk. Branch: `feat/bounded-precommit-connect-retry`.
- **Files & Symbols:**
  - `crates/companion-proxy/src/routes/` & `crates/companion-providers/src/`: implement `<= 1` retry (2 attempts max) gated strictly on pre-header `err.is_connect() && !err.is_timeout() && attempt1_elapsed <= Duration::from_secs(2)`, excluding `CloudCodeClient::forward_raw`, waiting `500ms-1000ms` (`< 1.5s` wake-grace delay), reusing the untouched `Bytes` body on the same endpoint, and emitting redacted `tracing::warn!` (`retried=true`).
- **Tests to Add / Update:**
  - Mock-upstream tests: fast `is_connect()` heals on Attempt 2; `is_timeout()` / `> 2s` / sustained offline fails fast with `503 UNAVAILABLE`; `CloudCodeClient::forward_raw` remains single-attempt; `e2e/test_cuj_core.py` `ConnectionResetAction` is not retried (zero duplicate `POST`).
- **Acceptance & Verification:**
  - `./scripts/agent_check.sh` and `python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v` pass.

---

## 6. Trade-Offs & Open Decisions

1. **Codex HTTP/2 keepalive vs. `.http1_only()`:** Keeping ALPN + HTTP/2 keepalive probes (`15s` interval / `10s` timeout / while idle) on `CodexProvider` & `CodexAuthManager` avoids altering Cloudflare TLS/ALPN fingerprints while bounding dead H2 stream detection inside `language_server`'s `31s` window. Switching Codex to `.http1_only()` later is a one-line change if live verification confirms parity.
2. **Ollama mid-stream `502` vs. `503` SSE frame:** `NdjsonToGeminiSseStream` currently emits a trailing `502` SSE frame + `Err(...)` on mid-stream error. Keeping `502` (`"UNAVAILABLE"`) avoids unnecessary test churn while remaining retryable (`io.ErrUnexpectedEOF` + `502`), or can be aligned to `503` if preferred.
