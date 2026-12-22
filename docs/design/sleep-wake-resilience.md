---
status: canonical
last_verified: 2026-12-20
---

# Sleep/Wake & Lid-Close Resilience

> **Status:** Canonical (`v0.2.x`)
> **Scope:** `companion-core`, `companion-providers`, `companion-proxy`, `companion-cli`

---

## 1. Overview & Motivation

When a macOS laptop closes its lid (`Clamshell Sleep`), Antigravity's `language_server` pauses its Go monotonic timer (`_mach_absolute_time`), rides out offline DarkWakes, and resumes cleanly when the lid reopens and Wi-Fi/DNS recover. `language_server` gives `gemini-api://` models (`genaisdk.Client`) the same outer turn retry loop as built-in CloudCode models (`core.generateWithAPIRetry`: **8 retries / 9 attempts**, `4s * 2^n`, ±40% jitter, `240s` cap, ~`732s` awake budget, inherited by Swarm sub-agents).

To keep `agy-companion` proxy-routed models (Gemini, OpenAI Codex, Ollama Cloud, OpenRouter, OpenCode Go) and built-in CloudCode passthrough resilient across multi-hour lid closes, offline DarkWakes, and brief post-wake Wi-Fi/DNS blips, `agy-companion` enforces a **4-layer resilience contract**:

| Dimension | Built-in Models (`modelapiccpa` / `ccpahttp`) | `agy-companion` (`gemini-api://` -> `genaisdk`) |
| --- | --- | --- |
| **Outer Retry Loop** | `core.generateWithAPIRetry`: **8 retries (9 attempts)**, `4s * 2^n`, ±40% jitter, `240s` cap (~`732s` awake) | **Identical (`max_retries = 8`)**, inherited into Swarm sub-agents |
| **Sleep Timer** | `runtime.nanotime1` -> `_mach_absolute_time` (pauses during Clamshell Sleep) | **Identical** (`_mach_absolute_time` pauses across hours of sleep) |
| **Retryable Error Contract** | Native Go `*net.OpError`; `429`/`502`/`503`/`504` retryable | `genai.newAPIError` reads JSON `"error.code"` & `"error.status"` directly (omitted `"code"` becomes `Code == 0` and non-retryable); `408`/`429`/`502`/`503`/`504` and `io.ErrUnexpectedEOF` are retryable (unless `details[].retryDelay > 240s`) |

---

## 2. Four-Layer Resilience Architecture

```mermaid
sequenceDiagram
    participant LS as language_server<br/>(8 retries, pauses in sleep)
    participant Proxy as agy-companion Proxy<br/>(WakeDetector + RotatingHttpClient)
    participant Up as Upstream Provider<br/>(Gemini / Codex / Ollama)

    Note over LS,Up: Mac enters Clamshell Sleep
    Note over LS,Up: Offline 15s DarkWake (Wi-Fi/DNS offline)
    LS->>Proxy: POST generateContent (Swarm worker / turn)
    Note right of Proxy: Layer 2: WakeDetector sees wall-mono drift > 3s<br/>RotatingHttpClient swaps reqwest::Client (evicts dead pool)
    Proxy->>Up: Attempt 1 (connect_timeout <= 10s)
    Up--xProxy: DNS/connect fail in ~140ms
    Note right of Proxy: Layer 3: is_connect() && !is_timeout() && elapsed <= 2s<br/>Wait 750ms wake-grace, retry once
    Proxy->>Up: Attempt 2 (untouched Bytes body, same endpoint)
    Up--xProxy: DNS/connect fail in ~140ms
    Note right of Proxy: Layer 4: single-owner tracing::warn! (format_sanitized_reqwest_error, S2-safe)
    Proxy-->>LS: Layer 1: HTTP 503 + {"error":{"code":503,"status":"UNAVAILABLE"}}
    Note left of LS: Code=503, Status="UNAVAILABLE" -> retryable<br/>Backoff 4s -> 8s -> Mac returns to sleep<br/>Go _mach_absolute_time timer pauses across sleep
    Note over LS,Up: Lid opens -> Wi-Fi/DNS recover
    LS->>Proxy: Retry attempt after backoff
    Proxy->>Up: Fresh TCP socket -> 200 OK stream
    Up-->>LS: Turn succeeds with zero errors
```

### 2.1 Layer 1 — Canonical Retryable Error Contract & Stream-Abort Alignment

1. **Google `APIError` JSON schema in `json_error_response` (`crates/companion-proxy/src/routes/mod.rs`):**
   - `google_rpc_status(StatusCode)` and `json_error_response(status, message)` always emit `code`, `message`, and `status` while preserving `Content-Type: application/json`, `X-Content-Type-Options: nosniff`, and `Cache-Control: no-store` (**S7**):
     ```json
     {
       "error": {
         "code": 503,
         "message": "upstream provider temporarily unavailable",
         "status": "UNAVAILABLE"
       }
     }
     ```
   - Status mapping: `401 -> UNAUTHENTICATED`, `403 -> PERMISSION_DENIED`, `404 -> NOT_FOUND`, `408 | 504 -> DEADLINE_EXCEEDED`, `429 -> RESOURCE_EXHAUSTED`, `501 -> UNIMPLEMENTED`, `502 | 503 -> UNAVAILABLE`, other `4xx -> INVALID_ARGUMENT`, other `5xx -> INTERNAL`.

2. **Proxy Error Mapping (`crates/companion-proxy/src/routes/{gemini,cloudcode}.rs`):**
   - `ProviderError::Upstream(_)` and inference-route `ProviderError::OAuth(_)` map to **HTTP `503 UNAVAILABLE`**.
   - `ProviderError::AuthExpired(_)` maps to **HTTP `401 UNAUTHENTICATED`**.
   - `CloudCodeError::Upstream(_)` maps to **HTTP `503 UNAVAILABLE`**, separated from `CloudCodeError::ResponseTooLarge` -> **HTTP `500 INTERNAL`** so oversized catalog responses are not retried 8 times.
   - `CodexAuthManager::refresh_access_token` (`crates/companion-providers/src/codex/auth/mod.rs`) maps `read_bounded_body` transport/chunk failures to `ProviderError::Upstream` (retaining `ProviderError::OAuth` for interactive PKCE login).
   - **S2 redaction:** error JSON never reflects raw URLs, hostnames, API keys, or upstream error bodies.

3. **Translated Provider Normalization, `Retry-After` Forwarding & Bounded `RetryInfo`:**
   - Shared helpers live in `crates/companion-providers/src/http_client/mod.rs`: `parse_retry_after_ms` (delta-seconds and HTTP-date), `validate_retry_after_header` (printable ASCII, `<= 128` bytes, no CRLF/control chars), and `attach_retry_info` (emits `type.googleapis.com/google.rpc.RetryInfo` with `retryDelay: "<N>s"` **only when `0 < delay <= 120s`**, omitting `details` above `120s` so `language_server`'s `> 240s` cutoff never disables retries).
   - `ForwardResponse` (`crates/companion-providers/src/lib.rs`) carries `retry_after: Option<String>`, re-validated at proxy egress by `sanitize_outbound_retry_after` (`crates/companion-proxy/src/routes/middleware.rs`).
   - **Gemini (`crates/companion-providers/src/gemini/mod.rs`):** preserves upstream non-2xx status and error bytes verbatim (**S4**), forwarding validated `Retry-After`.
   - **Ollama (`crates/companion-providers/src/ollama/{translate,provider}.rs`):** normalizes `500` (and `505..600`) -> `503 UNAVAILABLE`, `504` -> `504 DEADLINE_EXCEEDED`, `501` -> `501 UNIMPLEMENTED`, preserves `502`/`_` -> `502 UNAVAILABLE`, and attaches bounded `RetryInfo` + `Retry-After` on `429`/`503`.
   - **Responses / Codex (`crates/companion-providers/src/responses/{response,adapter}.rs`, `codex/provider/mod.rs`):** normalizes `500`/`502`/`503`/`505..600`/`_` -> `503 UNAVAILABLE`, `504` -> `504 DEADLINE_EXCEEDED`, `501` -> `501 UNIMPLEMENTED`, and attaches bounded `RetryInfo` + `Retry-After` on `429`/`503`.
   - **Anthropic Messages (`crates/companion-providers/src/anthropic_messages/{response,adapter}.rs`):** maps Anthropic error slugs (`permission_error` -> `403`, `not_found_error` -> `404`, `request_too_large` -> `413`, `rate_limit_error` -> `429`, `overloaded_error`/`api_error` and HTTP `529` -> `503 UNAVAILABLE`) alongside `504` -> `504 DEADLINE_EXCEEDED` and `501` -> `501 UNIMPLEMENTED`, attaching bounded `RetryInfo` + `Retry-After` on `429`/`503`.

4. **Mid-Stream EOF & Error Frame Stream Abort (`responses/{sse,response,adapter}.rs` & `anthropic_messages/{sse,adapter}.rs`):**
   - `ResponsesSseTranslator` (wrapped by `CodexSseTranslator`) tracks `saw_terminal_event` (`response.completed`, `response.incomplete`, `response.failed`, `error`) and exposes `push_chunk_stream` / `finish_stream` returning `ResponsesStreamTranslation { chunks, terminal_error }`. Bare `data: [DONE]` without a terminal event is treated as premature EOF.
   - `AnthropicSseTranslator` (`AnthropicSseByteStream`) requires `message_stop`; premature EOF or any mid-stream `data.type == "error"` event aborts the stream immediately with `ProviderError::Upstream`.
   - **Streaming (`ResponsesSseByteStream` / `AnthropicSseByteStream`):** yields `Err(ProviderError::Upstream(...))` immediately on `terminal_error` or premature EOF without emitting an error JSON SSE frame, so Hyper aborts the HTTP stream -> `language_server` catches `io.ErrUnexpectedEOF` and retries (and `UsageTeeStream` suppresses partial usage on `errored = true`).
   - **Unary (`ResponsesAdapter::forward_gemini` / `CodexProvider::forward_gemini`):** preserves exact mapped HTTP statuses (`400`, `401`, `404`, `429`, `503`) via `UnaryGeminiAggregator::has_error_frame()`, while premature EOF without an error frame returns `ProviderError::Upstream` -> HTTP `503 UNAVAILABLE`.

### 2.2 Layer 2 — Dual-Clock `WakeDetector`, `RotatingHttpClient` & Outbound Hardening

1. **Pure-Domain `WakeDetector` (`crates/companion-core/src/wake.rs`):**
   - Reuses `Clock` / `SystemClock` / `FakeClock` from `crates/companion-core/src/update_policy/mod.rs` without altering `UpdateScheduler`.
   - `check_and_advance() -> u64` advances `wake_epoch` when either:
     - `wall_delta_ms - mono_delta_ms > 3_000` (macOS/Linux/S4 sleep where monotonic time pauses; backward NTP jumps are naturally ignored), **OR**
     - `wall_delta_ms > 180_000 && mono_delta_ms > 180_000` (Windows S0ix dual jump).
   - **Awake-inactivity semantics:** because `WakeDetector` runs lazily on outbound calls with no background heartbeat ticker, `> 180s` of awake proxy inactivity also advances `wake_epoch`. This is intentionally benign (`pool_idle_timeout` is `30s`, and Layer 3 does not gate on `is_recent_wake`); `is_recent_wake(window)` always returns `false` when `wake_epoch == 0` (cold-start safety).

2. **`RotatingHttpClient` & Shared Process-Wide Wiring (`crates/companion-providers/src/http_client/mod.rs`):**
   - Wraps `std::sync::RwLock<(u64, reqwest::Client)>` + `Arc<WakeDetector>` + builder closure.
   - Fast path takes a `read()` lock and clones `reqwest::Client` (`Arc` refcount bump) before dropping the lock prior to any `.await`.
   - Wake rotation uses a CAS double-check under `write()` so `N` concurrent Swarm workers rebuild **at most 1** `reqwest::Client` per wake epoch while preserving stateful caches (`CloudCodeRoutingCache`, `CodexAuthManager` locks/tokens).
   - `crates/companion-cli/src/serve.rs` allocates **one** shared `Arc<WakeDetector>` and wires it through `CodexAuthOptions` and `ProxyStateOptions` (both `--replace-stale` prebuild and post-bind paths) -> `ProxyState` + `HotReloadProvider` -> `*_with_wake_detector` constructors on all 9 outbound adapter instances (zero throwaway client initialization). Each adapter instance owns its own `RotatingHttpClient` (built from a cloned `Arc<WakeDetector>`), while all adapters share the single `Arc<WakeDetector>` instance.

3. **Outbound Clients Configuration Matrix:**

> The matrix lists **8** client rows covering **9** outbound adapter instances: each adapter instance owns its own `RotatingHttpClient` (constructed via `Arc::clone(&wake_detector)` into its constructor) while sharing the single `Arc<WakeDetector>`. The wiring covers `CloudCodeClient`, `GeminiAdapter<AiStudioDialect>` (`GeminiProvider`), `OllamaClientCore`/`OllamaQuotaClient`, `OpenCodeGoProvider` (`ChatCompletionAdapter`, `ResponsesAdapter`, and `AnthropicMessagesAdapter` — three instances, each with its own `RotatingHttpClient`), `OpenRouterProvider` (`ChatCompletionAdapter`), `CodexProvider` (`ResponsesAdapter<CodexDialect>`), and `CodexAuthManager`.

| Client | Location | `RotatingHttpClient` | Total `.timeout()` | `.read_timeout()` | `.connect_timeout()` | `.pool_idle_timeout()` | `.tcp_keepalive()` | HTTP Version / H2 Keepalive |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `CloudCodeClient` | `companion-proxy/src/cloudcode/client.rs` | Yes (preserves `CloudCodeRoutingCache`) | None (metadata uses `tokio::time::timeout(60s)`) | `timeout.max(600s)` | `timeout.min(10s)` | `30s` | `15s` | `.http1_only()` |
| `GeminiAdapter<AiStudioDialect>` (`GeminiProvider`) | `companion-providers/src/gemini/mod.rs` | Yes | Per-request `.timeout(timeout.min(10s))` on `health_check()` & `list_models()` | `timeout` | `timeout.min(10s)` | `30s` | `15s` | ALPN + H2 keepalive (`15s` interval / `10s` timeout / while idle) |
| `OllamaClientCore` | `companion-providers/src/ollama/provider.rs` | Yes | Per-request `.timeout(timeout.min(10s))` on `list_models()` | `timeout` | `timeout.min(10s)` | `30s` | `15s` | `.http1_only()` |
| `OllamaQuotaClient` | `companion-providers/src/ollama/quota.rs` | Shared with `OllamaClientCore` | Per-request `.timeout(timeout.min(10s))` | `timeout` | `timeout.min(10s)` | `30s` | `15s` | `.http1_only()` |
| `OpenCodeGoProvider` (`ChatCompletionAdapter` + `ResponsesAdapter` + `AnthropicMessagesAdapter`) | `companion-providers/src/opencode_go/provider.rs` & `anthropic_messages/adapter.rs` | Yes — each of the three adapters owns its own `RotatingHttpClient` (sibling clones of the shared `Arc<WakeDetector>`; `Arc::clone(&wake_detector)` passed to chat, responses, and messages constructors) | Per-request `.timeout(timeout.min(15s))` on `fetch_usage()` and `.timeout(timeout.min(10s))` on `fetch_catalog()` | `timeout` | `timeout.min(10s)` | `30s` | `15s` | Default (ALPN) |
| `OpenRouterProvider` (`ChatCompletionAdapter`) | `companion-providers/src/openrouter/provider.rs` & `chat_completions/adapter.rs` | Yes — own instance wired with the shared `Arc<WakeDetector>` | Per-request `.timeout(timeout.min(10s))` on metadata RPCs | `timeout` | `timeout.min(10s)` | `30s` | `15s` | Default (ALPN) |
| `CodexProvider` (`ResponsesAdapter<CodexDialect>`) | `companion-providers/src/codex/provider/mod.rs` & `responses/adapter.rs` | Yes | Per-request `.timeout(timeout.min(15s))` on `health_check()` | `timeout` | `timeout.min(10s)` | `30s` | `15s` | ALPN + H2 keepalive (`15s` interval / `10s` timeout / while idle) |
| `CodexAuthManager` | `companion-providers/src/codex/auth/mod.rs` | Yes (preserves mutexes & login state) | `.timeout(request_timeout)` (`30s` default) | `request_timeout` | `request_timeout.min(10s)` | `30s` | `15s` | ALPN + H2 keepalive (`15s` interval / `10s` timeout / while idle) |

### 2.3 Layer 3 — Strictly Bounded Pre-Commit Connect Retry

Implemented via `send_with_connect_retry` and `is_precommit_connect_retryable` in `crates/companion-providers/src/http_client/mod.rs`:

1. **Budget:** At most **1 retry (2 attempts total)**.
2. **Strict Eligibility Gate:** Attempt 2 fires **only** when:
   - Failure occurs before HTTP response headers arrive,
   - `err.is_connect() && !err.is_timeout()` (TCP/DNS/TLS connect failed before any HTTP request bytes were sent — zero duplicate-billing `POST` risk; post-accept TCP RST has `is_connect() == false` and is never retried),
   - `attempt1_elapsed <= 2s` (`PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED`), and
   - `attempt1_elapsed + retry_delay < effective_timeout` (never sleeps past a short caller timeout).
3. **Wake-Grace Delay:** Emits `tracing::debug!` on Attempt 1 -> Attempt 2 backoff, sleeps `750ms` (`PRECOMMIT_CONNECT_RETRY_DELAY`), re-invokes `build_request()` (fetching `RotatingHttpClient::client()` and reusing the untouched `Bytes` body on the same resolved endpoint), and returns `ProviderError::Upstream` -> HTTP **`503 UNAVAILABLE`** if Attempt 2 fails.
4. **Scope & Explicit Exclusions:**
   - **Enabled on:** `GeminiProvider::forward_gemini`, `OllamaProvider::forward_gemini`, `ChatCompletionAdapter::forward_gemini`, `ResponsesAdapter::send_raw_request` (used by `CodexProvider` and `OpenCodeGoProvider`, strictly when `timeout_override.is_none()`), `AnthropicMessagesAdapter::send_raw_request` (used by `OpenCodeGoProvider` Messages models, same `timeout_override.is_none()` gate), and `CodexAuthManager::refresh_access_token`.
   - **Excluded (single-attempt invariant):** `CloudCodeClient::forward_raw` (preserves strict single-attempt pass-through), `CodexProvider::health_check()` (`timeout_override.is_some()`), `GeminiProvider::health_check()`, `OllamaProvider::health_check()`, `list_models()`, and `OllamaQuotaClient`.

### 2.4 Layer 4 — Single-Owner Redacted `tracing::warn!` Observability

`classify_reqwest_error_kind(&reqwest::Error) -> &'static str` in `crates/companion-providers/src/http_client/mod.rs` classifies errors directly from the `reqwest::Error` and its `source()` chain into `"timeout"`, `"dns"`, `"tls"`, `"connect"`, `"status"`, or `"transport"`.

Each failed request emits **at most one** authoritative redacted `tracing::warn!` (zero duplicate warns across layers; transport errors use `format_sanitized_reqwest_error` — `err.without_url()` plus a bounded, redacted `err.source()` chain with zero URLs, query strings, keys, auth headers, loopback host/port literals, or raw bodies):

| Failure Path | Single Authoritative Logger | Structured Fields |
| --- | --- | --- |
| Pre-header `reqwest::Error` (Gemini, Ollama, Codex, OpenRouter, OpenCode Go inference, Codex OAuth refresh) | `http_client::send_with_connect_retry` on final failure (Attempt 1->2 backoff is `tracing::debug!`) | `provider`, `model` (path-derived or `"oauth-refresh"`), `error_kind`, `elapsed_ms`, `retried`, `wake_epoch`, `error = %format_sanitized_reqwest_error(&sanitized)` |
| Non-`reqwest` transient error in `CodexAuthManager::refresh_access_token` | `CodexAuthManager::refresh_access_token` | `provider = "openai-codex"`, `model = "oauth-refresh"`, `error_kind`, `elapsed_ms`, `retried = false`, `wake_epoch` |
| Pre-header `ProviderError::OAuth` on inference route | `crates/companion-proxy/src/routes/gemini.rs` (does not re-log `ProviderError::Upstream`) | `provider`, `model`, `error_kind = "oauth"`, `elapsed_ms`, `retried = false`, `wake_epoch` |
| Pre-header `reqwest::Error` / timeout in `CloudCodeClient` | `crates/companion-proxy/src/cloudcode/client.rs` (route does not re-log `CloudCodeError::Upstream`) | `provider = "antigravity"`, `model`, `error_kind`, `elapsed_ms`, `retried = false`, `wake_epoch`, `error` |
| `CloudCodeError::ResponseTooLarge` | `crates/companion-proxy/src/routes/cloudcode.rs` | `provider = "antigravity"`, `model`, `error_kind = "response_too_large"`, `elapsed_ms`, `retried = false`, `wake_epoch` |
| Mid-stream abort (`Poll::Ready(Some(Err(err)))`) | `crates/companion-proxy/src/routes/tee.rs` (`UsageTeeStream`, suppressing partial usage on `errored = true`) | `provider`, `model`, `bytes_forwarded`, `error_kind`, `elapsed_ms` |

---

## 3. Security & Invariant Compliance (`S1`–`S8`)

| Invariant | Compliance |
| --- | --- |
| **S1** Loopback-only | Zero new sockets, ports, or external OS wake listeners; `WakeDetector` and `RotatingHttpClient` are strictly in-process. |
| **S2** Secret redaction & `0600` | Every `tracing::warn!` uses `format_sanitized_reqwest_error` (`err.without_url()` + bounded, redacted `err.source()`) and safe fixed/canonicalized labels; error JSON omits URLs, keys, and raw upstream payloads. |
| **S3** Upstream auth & SSRF | Every `RotatingHttpClient` builder preserves `Policy::none()`, loopback `.no_proxy()`, HTTPS remote guards, and header-only auth; Layer 3 retries the exact same endpoint; `CloudCodeClient::forward_raw` remains single-attempt. |
| **S4** Canonical Gemini dialect & zero compression | Workspace `reqwest` features remain uncompressed; Gemini non-2xx pass-through is preserved; Layer 3 reuses untouched normalized `Bytes`; `UsageTeeStream` suppresses partial usage on `errored = true`. |
| **S5–S8** UI / Paths / Launcher | Zero UI/CSP, `fs_safe`, launcher, or new `Cargo.toml` dependencies (`std::sync::RwLock` + existing `Clock` trait). |
